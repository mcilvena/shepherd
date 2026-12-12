//! `shepherd diff`: show local modifications for an installed package against its lockfile state.

use crate::style;
use anstream::println;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::commands::repo::short_sha;
use crate::config;
use crate::drift::{self, DriftKind};
use crate::error::Result;
use crate::error::ShepherdError;
use crate::lockfile;
use crate::model::PackageKind;
use crate::paths::AppPaths;

/// Per-file diff entry for `shepherd diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffFileEntry {
    pub relative_path: PathBuf,
    pub kind: DriftKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_sha256: Option<String>,
    pub is_binary: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unified_diff: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Output of `shepherd diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiffReport {
    pub name: String,
    pub installed_as: String,
    pub kind: PackageKind,
    pub repo_alias: String,
    pub commit_sha: String,
    pub clean: bool,
    pub baseline_available: bool,
    pub files: Vec<DiffFileEntry>,
}

/// Execute `shepherd diff <package>`.
pub fn run(paths: &AppPaths, package: &str, json_output: bool) -> Result<()> {
    let report = diff_package(paths, package)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }
    Ok(())
}

/// Compute local diffs for `package` against its reconstructed baseline (with hash fallback).
pub fn diff_package(paths: &AppPaths, package: &str) -> Result<DiffReport> {
    if !paths.herdr_home.is_dir() {
        return Err(ShepherdError::HerdrHomeNotFound(paths.herdr_home.clone()));
    }

    let cfg = config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;
    let lock = lockfile::load(&paths.lock_file())?;
    let record = drift::resolve_installed_record(&lock, package)?;
    let pkg_drift = drift::detect_drift(&paths.herdr_home, record)?;

    if pkg_drift.is_clean() {
        return Ok(DiffReport {
            name: record.name.clone(),
            installed_as: record.installed_as.clone(),
            kind: record.kind,
            repo_alias: record.repo_alias.clone(),
            commit_sha: record.commit_sha.clone(),
            clean: true,
            baseline_available: true,
            files: Vec::new(),
        });
    }

    let baseline = drift::reconstruct_baseline_files(paths, &cfg, record)?;
    let baseline_available = baseline.is_some();

    let mut entries = Vec::with_capacity(pkg_drift.files.len());
    for file_drift in pkg_drift.files {
        let rel = &file_drift.relative_path;
        let rel_display = rel.to_string_lossy().replace('\\', "/");
        let old_label = format!("a/{rel_display}");
        let new_label = format!("b/{rel_display}");
        let full_path = paths.herdr_home.join(rel);

        let entry = match file_drift.kind {
            DriftKind::Modified => {
                if is_symlink(&full_path)? {
                    DiffFileEntry {
                        relative_path: rel.clone(),
                        kind: DriftKind::Modified,
                        expected_sha256: file_drift.expected_sha256,
                        actual_sha256: file_drift.actual_sha256,
                        is_binary: false,
                        unified_diff: None,
                        note: Some("tracked file was replaced with a symlink".to_string()),
                    }
                } else if let Some(old_bytes) = baseline.as_ref().and_then(|map| map.get(rel)) {
                    let new_bytes = fs::read(&full_path)?;
                    let diff = drift::unified_diff(&old_label, &new_label, old_bytes, &new_bytes);
                    DiffFileEntry {
                        relative_path: rel.clone(),
                        kind: DriftKind::Modified,
                        expected_sha256: file_drift.expected_sha256,
                        actual_sha256: file_drift.actual_sha256,
                        is_binary: diff.is_binary,
                        unified_diff: (!diff.text.is_empty()).then_some(diff.text),
                        note: None,
                    }
                } else {
                    DiffFileEntry {
                        relative_path: rel.clone(),
                        kind: DriftKind::Modified,
                        expected_sha256: file_drift.expected_sha256,
                        actual_sha256: file_drift.actual_sha256,
                        is_binary: false,
                        unified_diff: None,
                        note: Some(
                            "baseline commit is not cached locally; showing checksum comparison"
                                .to_string(),
                        ),
                    }
                }
            }
            DriftKind::Missing => {
                if let Some(old_bytes) = baseline.as_ref().and_then(|map| map.get(rel)) {
                    let diff = drift::unified_diff(&old_label, "/dev/null", old_bytes, &[]);
                    DiffFileEntry {
                        relative_path: rel.clone(),
                        kind: DriftKind::Missing,
                        expected_sha256: file_drift.expected_sha256,
                        actual_sha256: file_drift.actual_sha256,
                        is_binary: diff.is_binary,
                        unified_diff: (!diff.text.is_empty()).then_some(diff.text),
                        note: None,
                    }
                } else {
                    DiffFileEntry {
                        relative_path: rel.clone(),
                        kind: DriftKind::Missing,
                        expected_sha256: file_drift.expected_sha256,
                        actual_sha256: file_drift.actual_sha256,
                        is_binary: false,
                        unified_diff: None,
                        note: Some(
                            "file is missing locally and baseline commit is not cached".to_string(),
                        ),
                    }
                }
            }
            DriftKind::Untracked => {
                if is_symlink(&full_path)? {
                    DiffFileEntry {
                        relative_path: rel.clone(),
                        kind: DriftKind::Untracked,
                        expected_sha256: None,
                        actual_sha256: None,
                        is_binary: false,
                        unified_diff: None,
                        note: Some("untracked symlink".to_string()),
                    }
                } else {
                    let new_bytes = fs::read(&full_path)?;
                    let diff = drift::unified_diff("/dev/null", &new_label, &[], &new_bytes);
                    DiffFileEntry {
                        relative_path: rel.clone(),
                        kind: DriftKind::Untracked,
                        expected_sha256: None,
                        actual_sha256: file_drift.actual_sha256,
                        is_binary: diff.is_binary,
                        unified_diff: (!diff.text.is_empty()).then_some(diff.text),
                        note: None,
                    }
                }
            }
        };

        entries.push(entry);
    }

    Ok(DiffReport {
        name: record.name.clone(),
        installed_as: record.installed_as.clone(),
        kind: record.kind,
        repo_alias: record.repo_alias.clone(),
        commit_sha: record.commit_sha.clone(),
        clean: false,
        baseline_available,
        files: entries,
    })
}

fn is_symlink(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_symlink()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

fn print_human(report: &DiffReport) {
    let title = if report.installed_as != report.name {
        format!("{} (from {})", report.installed_as, report.name)
    } else {
        report.installed_as.clone()
    };

    println!(
        "{} {}",
        style::name(&title),
        style::dim(format!(
            "[{}, {}@{}]",
            report.kind,
            report.repo_alias,
            short_sha(&report.commit_sha)
        ))
    );

    if report.clean {
        println!("{}", style::green("No local modifications."));
        return;
    }

    for entry in &report.files {
        if let Some(diff) = &entry.unified_diff {
            for line in diff.lines() {
                println!("{}", color_diff_line(line));
            }
        } else {
            let expected = entry.expected_sha256.as_deref().unwrap_or("-");
            let actual = entry.actual_sha256.as_deref().unwrap_or("-");
            let note = entry.note.as_deref().unwrap_or("no diff available");
            println!(
                "{}: {} ({note}; expected={}, actual={})",
                style::yellow(entry.kind.to_string()),
                entry.relative_path.display(),
                short_sha(expected),
                short_sha(actual),
            );
        }
    }
}

/// Color one line of a unified diff: additions green, removals red, hunk headers cyan.
fn color_diff_line(line: &str) -> String {
    if line.starts_with("+++") || line.starts_with("---") {
        style::bold(line)
    } else if line.starts_with("@@") {
        style::cyan(line)
    } else if line.starts_with('+') {
        style::green(line)
    } else if line.starts_with('-') {
        style::red(line)
    } else {
        line.to_string()
    }
}
