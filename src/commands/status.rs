//! `shepherd status`: inspect installed packages for local drift and upstream updates.

use anstream::println;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::commands::repo::short_sha;
use crate::config;
use crate::drift::{self, DriftKind, FileDrift};
use crate::error::{Result, ShepherdError};
use crate::git::GitClient;
use crate::lockfile;
use crate::model::{Config, InstalledRecord, PackageKind};
use crate::paths::AppPaths;
use crate::style;

/// Read-only upstream comparison status against the local repository cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamStatus {
    /// Installed commit matches the cached upstream ref/HEAD.
    UpToDate,
    /// Cached upstream ref/HEAD points to a different commit than installed.
    UpdateAvailable,
    /// Installed from an explicit commit SHA pin.
    Pinned,
    /// Installed from an ad-hoc source not configured in `config.toml`.
    AdHoc,
    /// Configured repository is not cached locally or the tracked ref cannot be resolved.
    Unknown,
}

impl std::fmt::Display for UpstreamStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UpToDate => write!(f, "up-to-date"),
            Self::UpdateAvailable => write!(f, "update-available"),
            Self::Pinned => write!(f, "pinned"),
            Self::AdHoc => write!(f, "ad-hoc"),
            Self::Unknown => write!(f, "unknown"),
        }
    }
}

/// Status summary for a single Shepherd-managed package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageStatus {
    pub name: String,
    pub installed_as: String,
    pub kind: PackageKind,
    pub repo_alias: String,
    pub commit_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracked_ref: Option<String>,
    pub explicit: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependents: Vec<String>,
    pub upstream_status: UpstreamStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_sha: Option<String>,
    pub clean: bool,
    pub modified_count: usize,
    pub missing_count: usize,
    pub untracked_count: usize,
    pub drifted_files: Vec<FileDrift>,
}

/// Top-level output of `shepherd status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusReport {
    pub herdr_home: PathBuf,
    pub total_packages: usize,
    pub clean_packages: usize,
    pub drifted_packages: usize,
    pub updates_available: usize,
    pub packages: Vec<PackageStatus>,
}

/// Execute `shepherd status`.
pub fn run(paths: &AppPaths, json_output: bool) -> Result<()> {
    let report = collect_status(paths)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }
    Ok(())
}

/// Collect status and local drift for all installed packages in `lock.toml`.
pub fn collect_status(paths: &AppPaths) -> Result<StatusReport> {
    if !paths.herdr_home.is_dir() {
        return Err(ShepherdError::HerdrHomeNotFound(paths.herdr_home.clone()));
    }

    let cfg = config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;
    let lock = lockfile::load(&paths.lock_file())?;

    let mut packages = Vec::with_capacity(lock.installed.len());
    let mut clean_packages = 0usize;
    let mut drifted_packages = 0usize;
    let mut updates_available = 0usize;

    for record in &lock.installed {
        let pkg_drift = drift::detect_drift(&paths.herdr_home, record)?;
        let clean = pkg_drift.is_clean();
        if clean {
            clean_packages += 1;
        } else {
            drifted_packages += 1;
        }

        let mut modified_count = 0usize;
        let mut missing_count = 0usize;
        let mut untracked_count = 0usize;
        for file in &pkg_drift.files {
            match file.kind {
                DriftKind::Modified => modified_count += 1,
                DriftKind::Missing => missing_count += 1,
                DriftKind::Untracked => untracked_count += 1,
            }
        }

        let (upstream_status, upstream_sha) = check_upstream_status(paths, &cfg, record);
        if upstream_status == UpstreamStatus::UpdateAvailable {
            updates_available += 1;
        }

        let dependents = lock
            .dependents_of(&record.installed_as)
            .into_iter()
            .map(|dep| dep.installed_as.clone())
            .collect();

        packages.push(PackageStatus {
            name: record.name.clone(),
            installed_as: record.installed_as.clone(),
            kind: record.kind,
            repo_alias: record.repo_alias.clone(),
            commit_sha: record.commit_sha.clone(),
            tracked_ref: record.tracked_ref.clone(),
            explicit: record.explicit,
            dependents,
            upstream_status,
            upstream_sha,
            clean,
            modified_count,
            missing_count,
            untracked_count,
            drifted_files: pkg_drift.files,
        });
    }

    Ok(StatusReport {
        herdr_home: paths.herdr_home.clone(),
        total_packages: packages.len(),
        clean_packages,
        drifted_packages,
        updates_available,
        packages,
    })
}

fn check_upstream_status(
    paths: &AppPaths,
    cfg: &Config,
    record: &InstalledRecord,
) -> (UpstreamStatus, Option<String>) {
    if is_pinned_commit(record) {
        return (UpstreamStatus::Pinned, Some(record.commit_sha.clone()));
    }

    if !cfg.repos.iter().any(|r| r.alias == record.repo_alias) {
        return (UpstreamStatus::AdHoc, None);
    }

    let Ok(cache_dir) = GitClient::repo_dir(paths.repos_cache_dir(), &record.repo_alias) else {
        return (UpstreamStatus::Unknown, None);
    };
    if !cache_dir.join(".git").exists() {
        return (UpstreamStatus::Unknown, None);
    }

    let resolved_sha = match record.tracked_ref.as_deref() {
        Some(tracked) => resolve_cached_ref_sha(&cache_dir, tracked),
        None => GitClient::head_sha(&cache_dir).ok(),
    };

    match resolved_sha {
        Some(sha) if sha == record.commit_sha => (UpstreamStatus::UpToDate, Some(sha)),
        Some(sha) => (UpstreamStatus::UpdateAvailable, Some(sha)),
        None => (UpstreamStatus::Unknown, None),
    }
}

fn is_pinned_commit(record: &InstalledRecord) -> bool {
    let Some(tracked) = record.tracked_ref.as_deref() else {
        return false;
    };
    tracked.len() >= 7
        && tracked.bytes().all(|b| b.is_ascii_hexdigit())
        && record
            .commit_sha
            .to_ascii_lowercase()
            .starts_with(&tracked.to_ascii_lowercase())
}

/// Resolve a branch, tag, or ref in the local cache repo without touching the network.
fn resolve_cached_ref_sha(cache_dir: &Path, target_ref: &str) -> Option<String> {
    let remote_ref = format!("refs/remotes/origin/{target_ref}");
    if let Some(sha) = rev_parse_commit(cache_dir, &remote_ref) {
        return Some(sha);
    }
    let commit_ref = format!("{target_ref}^{{commit}}");
    rev_parse_commit(cache_dir, &commit_ref)
}

fn rev_parse_commit(repo_dir: &Path, rev: &str) -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", rev])
        .current_dir(repo_dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

fn print_human(report: &StatusReport) {
    if report.packages.is_empty() {
        println!("No Shepherd-managed packages installed.");
        return;
    }

    let drifted = format!("{} drifted", report.drifted_packages);
    let updates = format!("{} update(s) available", report.updates_available);
    println!(
        "{} {} ({}, {}, {})",
        style::bold("Installed packages:"),
        report.total_packages,
        style::green(format!("{} clean", report.clean_packages)),
        if report.drifted_packages > 0 {
            style::red(drifted)
        } else {
            style::dim(drifted)
        },
        if report.updates_available > 0 {
            style::yellow(updates)
        } else {
            style::dim(updates)
        },
    );

    for pkg in &report.packages {
        let display_name = if pkg.installed_as != pkg.name {
            format!("{} (from {})", pkg.installed_as, pkg.name)
        } else {
            pkg.installed_as.clone()
        };

        let ref_suffix = pkg
            .tracked_ref
            .as_deref()
            .map(|r| format!(" ({r})"))
            .unwrap_or_default();

        let role = if pkg.explicit {
            "explicit".to_string()
        } else if pkg.dependents.is_empty() {
            "dependency".to_string()
        } else {
            format!("dependency, required by: {}", pkg.dependents.join(", "))
        };

        let upstream = match pkg.upstream_status {
            UpstreamStatus::UpdateAvailable => {
                let target = pkg
                    .upstream_sha
                    .as_deref()
                    .map(short_sha)
                    .unwrap_or("unknown");
                style::yellow(format!("update available -> {target}"))
            }
            UpstreamStatus::UpToDate => style::green(UpstreamStatus::UpToDate.to_string()),
            other => style::dim(other.to_string()),
        };

        let drift_summary = if pkg.clean {
            style::green("clean")
        } else {
            style::red(format!(
                "drifted ({} modified, {} missing, {} untracked)",
                pkg.modified_count, pkg.missing_count, pkg.untracked_count
            ))
        };

        println!(
            "  {} {} {} | {} | {upstream} | {drift_summary}",
            style::name(&display_name),
            style::magenta(format!("[{}]", pkg.kind)),
            style::dim(format!(
                "{}@{}{}",
                pkg.repo_alias,
                short_sha(&pkg.commit_sha),
                ref_suffix
            )),
            style::dim(&role),
        );

        for file in &pkg.drifted_files {
            let kind = file.kind.to_string();
            let kind = match file.kind {
                DriftKind::Modified => style::yellow(kind),
                DriftKind::Missing => style::red(kind),
                _ => style::dim(kind),
            };
            println!("    {kind}: {}", file.relative_path.display());
        }
    }
}
