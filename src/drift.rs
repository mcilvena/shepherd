//! Phase 3 local drift detection, installed-record resolution, unified diffing,
//! and baseline reconstruction from cached Git commits.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::commands::repo_init::validate_package_name;
use crate::commands::scratch::ScratchDir;
use crate::discovery;
use crate::error::{Result, ShepherdError};
use crate::git::GitClient;
use crate::herdr::{self, ShippedInventory};
use crate::lockfile;
use crate::model::{Config, InstalledRecord, Lockfile, PackageKind};
use crate::paths::AppPaths;
use crate::rewrite;
use crate::staging;

const DIFF_CONTEXT_LINES: usize = 3;

/// Classification of a single file's local drift relative to `lock.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftKind {
    /// Tracked file exists on disk but its contents differ or it was replaced with a symlink.
    Modified,
    /// Tracked file is missing from disk or is not a regular file (e.g. replaced with a directory).
    Missing,
    /// Untracked file or symlink exists inside an owned mod directory.
    Untracked,
}

impl fmt::Display for DriftKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Modified => write!(f, "modified"),
            Self::Missing => write!(f, "missing"),
            Self::Untracked => write!(f, "untracked"),
        }
    }
}

/// Drift entry for a single file within a Shepherd-managed package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDrift {
    pub relative_path: PathBuf,
    pub kind: DriftKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_sha256: Option<String>,
}

/// Aggregated drift report for a single installed package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageDrift {
    pub installed_as: String,
    pub kind: PackageKind,
    pub files: Vec<FileDrift>,
}

impl PackageDrift {
    /// Returns `true` if no local modifications, missing files, or untracked files were found.
    pub fn is_clean(&self) -> bool {
        self.files.is_empty()
    }

    /// Returns the relative paths of all drifted files in deterministic order.
    pub fn drifted_paths(&self) -> Vec<PathBuf> {
        self.files.iter().map(|f| f.relative_path.clone()).collect()
    }
}

/// Output of computing a unified diff between two byte slices.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiffOutput {
    /// `true` if either input contains NUL bytes or invalid UTF-8.
    pub is_binary: bool,
    /// `true` if `old` and `new` differ.
    pub has_changes: bool,
    /// Formatted unified diff text (empty when `has_changes` is `false`).
    pub text: String,
}

/// Resolve an installed package record from `lock` by query.
///
/// Supports bare `<name>`, `layout:<name>`, and `mod:<name>`.
/// Returns [`ShepherdError::AmbiguousInstalledPackage`] if a bare `<name>` matches
/// both an installed layout and an installed mod.
pub fn resolve_installed_record<'a>(
    lock: &'a Lockfile,
    query: &str,
) -> Result<&'a InstalledRecord> {
    let trimmed = query.trim();
    if let Some(name) = trimmed.strip_prefix("layout:") {
        return lock.find(name, PackageKind::Layout).ok_or_else(|| {
            ShepherdError::PackageNotInstalled {
                package: trimmed.to_string(),
            }
        });
    }
    if let Some(name) = trimmed.strip_prefix("mod:") {
        return lock.find(name, PackageKind::Mod).ok_or_else(|| {
            ShepherdError::PackageNotInstalled {
                package: trimmed.to_string(),
            }
        });
    }

    let matches: Vec<&InstalledRecord> = lock
        .installed
        .iter()
        .filter(|record| record.installed_as == trimmed)
        .collect();

    match matches.len() {
        0 => Err(ShepherdError::PackageNotInstalled {
            package: trimmed.to_string(),
        }),
        1 => Ok(matches[0]),
        _ => Err(ShepherdError::AmbiguousInstalledPackage {
            package: trimmed.to_string(),
            candidates: format!("layout:{trimmed}, mod:{trimmed}"),
        }),
    }
}

/// Detect local drift (modified, missing, and untracked files) for `record` under `herdr_home`.
pub fn detect_drift(herdr_home: &Path, record: &InstalledRecord) -> Result<PackageDrift> {
    if !herdr_home.is_dir() {
        return Err(ShepherdError::HerdrHomeNotFound(herdr_home.to_path_buf()));
    }
    let canonical_home = fs::canonicalize(herdr_home)?;

    let mut tracked_paths = BTreeSet::new();
    let mut owned_mod_dirs = BTreeSet::new();
    let mut drifts = Vec::new();

    for managed in &record.files {
        let rel_path = normalize_rel_path(&managed.relative_path)?;
        tracked_paths.insert(rel_path.clone());
        if let Some(mod_dir) = owned_mod_dir_from_rel(&rel_path) {
            owned_mod_dirs.insert(mod_dir);
        }

        ensure_no_escaping_ancestors(herdr_home, &canonical_home, &rel_path)?;
        let full_path = herdr_home.join(&rel_path);

        match fs::symlink_metadata(&full_path) {
            Err(err) if err.kind() == ErrorKind::NotFound => {
                drifts.push(FileDrift {
                    relative_path: rel_path,
                    kind: DriftKind::Missing,
                    expected_sha256: Some(managed.sha256.clone()),
                    actual_sha256: None,
                });
            }
            Err(err) => return Err(err.into()),
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    ensure_symlink_not_escaping(&full_path, &canonical_home, &rel_path)?;
                    drifts.push(FileDrift {
                        relative_path: rel_path,
                        kind: DriftKind::Modified,
                        expected_sha256: Some(managed.sha256.clone()),
                        actual_sha256: None,
                    });
                } else if !meta.is_file() {
                    drifts.push(FileDrift {
                        relative_path: rel_path,
                        kind: DriftKind::Missing,
                        expected_sha256: Some(managed.sha256.clone()),
                        actual_sha256: None,
                    });
                } else {
                    let actual = lockfile::sha256_file(&full_path)?;
                    if actual != managed.sha256 {
                        drifts.push(FileDrift {
                            relative_path: rel_path,
                            kind: DriftKind::Modified,
                            expected_sha256: Some(managed.sha256.clone()),
                            actual_sha256: Some(actual),
                        });
                    }
                }
            }
        }
    }

    for mod_rel_dir in &owned_mod_dirs {
        scan_untracked_mod_dir(
            herdr_home,
            &canonical_home,
            mod_rel_dir,
            &tracked_paths,
            &mut drifts,
        )?;
    }

    drifts.sort_by(|a, b| {
        a.relative_path
            .cmp(&b.relative_path)
            .then_with(|| a.kind.cmp(&b.kind))
    });

    Ok(PackageDrift {
        installed_as: record.installed_as.clone(),
        kind: record.kind,
        files: drifts,
    })
}

fn scan_untracked_mod_dir(
    herdr_home: &Path,
    canonical_home: &Path,
    mod_rel_dir: &Path,
    tracked_paths: &BTreeSet<PathBuf>,
    drifts: &mut Vec<FileDrift>,
) -> Result<()> {
    let mod_abs_dir = herdr_home.join(mod_rel_dir);
    match fs::symlink_metadata(&mod_abs_dir) {
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                ensure_symlink_not_escaping(&mod_abs_dir, canonical_home, mod_rel_dir)?;
                return Ok(());
            }
            if !meta.is_dir() {
                return Ok(());
            }
        }
    }

    let mut stack = vec![(mod_abs_dir, mod_rel_dir.to_path_buf())];
    while let Some((abs_dir, rel_dir)) = stack.pop() {
        let mut entries: Vec<_> = fs::read_dir(&abs_dir)?.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            let file_name = entry.file_name();
            let file_type = entry.file_type()?;
            let entry_rel = rel_dir.join(&file_name);
            let entry_abs = entry.path();

            if file_type.is_symlink() {
                ensure_symlink_not_escaping(&entry_abs, canonical_home, &entry_rel)?;
                let is_generated = file_name
                    .to_str()
                    .is_some_and(herdr::is_herdr_generated_file);
                if !is_generated && !tracked_paths.contains(&entry_rel) {
                    drifts.push(FileDrift {
                        relative_path: entry_rel,
                        kind: DriftKind::Untracked,
                        expected_sha256: None,
                        actual_sha256: None,
                    });
                }
            } else if file_type.is_dir() {
                stack.push((entry_abs, entry_rel));
            } else if file_type.is_file() {
                let is_generated = file_name
                    .to_str()
                    .is_some_and(herdr::is_herdr_generated_file);
                if !is_generated && !tracked_paths.contains(&entry_rel) {
                    let actual = lockfile::sha256_file(&entry_abs)?;
                    drifts.push(FileDrift {
                        relative_path: entry_rel,
                        kind: DriftKind::Untracked,
                        expected_sha256: None,
                        actual_sha256: Some(actual),
                    });
                }
            }
        }
    }

    Ok(())
}

fn normalize_rel_path(path: &Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Err(ShepherdError::ValidationFailed {
            target: path.display().to_string(),
            details: "managed file path must be relative, not absolute".to_string(),
        });
    }

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(seg) => normalized.push(seg),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(ShepherdError::ValidationFailed {
                    target: path.display().to_string(),
                    details: "managed file path must not contain '..' parent traversal".to_string(),
                });
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(ShepherdError::ValidationFailed {
                    target: path.display().to_string(),
                    details: "managed file path must be relative, not absolute".to_string(),
                });
            }
        }
    }

    if normalized.as_os_str().is_empty() {
        return Err(ShepherdError::ValidationFailed {
            target: path.display().to_string(),
            details: "managed file path cannot be empty".to_string(),
        });
    }

    Ok(normalized)
}

fn owned_mod_dir_from_rel(rel_path: &Path) -> Option<PathBuf> {
    let mut components = rel_path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(root)), Some(Component::Normal(mod_name))) if root == "mods" => {
            Some(PathBuf::from("mods").join(mod_name))
        }
        _ => None,
    }
}

fn ensure_no_escaping_ancestors(
    herdr_home: &Path,
    canonical_home: &Path,
    rel_path: &Path,
) -> Result<()> {
    let mut current = herdr_home.to_path_buf();
    let components: Vec<_> = rel_path.components().collect();
    for comp in components.iter().take(components.len().saturating_sub(1)) {
        if let Component::Normal(seg) = comp {
            current.push(seg);
            match fs::symlink_metadata(&current) {
                Ok(_) => {
                    if let Ok(canonical) = fs::canonicalize(&current)
                        && !canonical.starts_with(canonical_home)
                    {
                        return Err(ShepherdError::ValidationFailed {
                            target: rel_path.display().to_string(),
                            details: "managed file resolves outside herdr home".to_string(),
                        });
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => break,
                Err(err) => return Err(err.into()),
            }
        }
    }
    Ok(())
}

fn ensure_symlink_not_escaping(
    full_path: &Path,
    canonical_home: &Path,
    rel_path: &Path,
) -> Result<()> {
    if let Ok(canonical) = fs::canonicalize(full_path)
        && !canonical.starts_with(canonical_home)
    {
        return Err(ShepherdError::ValidationFailed {
            target: rel_path.display().to_string(),
            details: "managed file resolves outside herdr home".to_string(),
        });
    }
    Ok(())
}

/// Compute a pure-Rust unified diff between `old` and `new` with 3 lines of context.
///
/// Inputs containing NUL bytes or invalid UTF-8 are treated as binary.
pub fn unified_diff(old_label: &str, new_label: &str, old: &[u8], new: &[u8]) -> FileDiffOutput {
    if is_binary_bytes(old) || is_binary_bytes(new) {
        let has_changes = old != new;
        let text = if has_changes {
            format!(
                "--- {old_label}\n+++ {new_label}\nBinary files {old_label} and {new_label} differ\n"
            )
        } else {
            String::new()
        };
        return FileDiffOutput {
            is_binary: true,
            has_changes,
            text,
        };
    }

    if old == new {
        return FileDiffOutput {
            is_binary: false,
            has_changes: false,
            text: String::new(),
        };
    }

    // Safe: `is_binary_bytes` already verified valid UTF-8 for both slices.
    let old_str = std::str::from_utf8(old).unwrap_or("");
    let new_str = std::str::from_utf8(new).unwrap_or("");
    let old_lines = split_lines(old_str);
    let new_lines = split_lines(new_str);
    let old_no_eol = !old_str.is_empty() && !old_str.ends_with('\n');
    let new_no_eol = !new_str.is_empty() && !new_str.ends_with('\n');

    let ops = myers_diff(&old_lines, &new_lines);
    let text = format_unified_hunks(
        old_label,
        new_label,
        &ops,
        old_lines.len(),
        new_lines.len(),
        old_no_eol,
        new_no_eol,
    );

    FileDiffOutput {
        is_binary: false,
        has_changes: true,
        text,
    }
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}

fn split_lines(s: &str) -> Vec<&str> {
    if s.is_empty() {
        Vec::new()
    } else {
        let mut lines: Vec<&str> = s.split('\n').collect();
        if s.ends_with('\n') {
            lines.pop();
        }
        lines
    }
}

#[derive(Debug, Clone, Copy)]
enum Edit<'a> {
    Keep {
        old_idx: usize,
        new_idx: usize,
        line: &'a str,
    },
    Delete {
        old_idx: usize,
        line: &'a str,
    },
    Insert {
        new_idx: usize,
        line: &'a str,
    },
}

fn myers_diff<'a>(old_lines: &[&'a str], new_lines: &[&'a str]) -> Vec<Edit<'a>> {
    let mut prefix = 0;
    let min_len = old_lines.len().min(new_lines.len());
    while prefix < min_len && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }

    let mut suffix = 0;
    while suffix < (min_len - prefix)
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a = &old_lines[prefix..old_lines.len() - suffix];
    let b = &new_lines[prefix..new_lines.len() - suffix];
    let middle_ops = myers_diff_middle(a, b, prefix, prefix);

    let mut ops = Vec::with_capacity(prefix + middle_ops.len() + suffix);
    for (idx, line) in old_lines.iter().take(prefix).enumerate() {
        ops.push(Edit::Keep {
            old_idx: idx,
            new_idx: idx,
            line,
        });
    }
    ops.extend(middle_ops);
    let old_tail_start = old_lines.len() - suffix;
    let new_tail_start = new_lines.len() - suffix;
    for i in 0..suffix {
        ops.push(Edit::Keep {
            old_idx: old_tail_start + i,
            new_idx: new_tail_start + i,
            line: old_lines[old_tail_start + i],
        });
    }
    ops
}

fn myers_diff_middle<'a>(
    a: &[&'a str],
    b: &[&'a str],
    old_offset: usize,
    new_offset: usize,
) -> Vec<Edit<'a>> {
    let n = a.len();
    let m = b.len();
    if n == 0 && m == 0 {
        return Vec::new();
    }
    if n == 0 {
        return b
            .iter()
            .enumerate()
            .map(|(j, line)| Edit::Insert {
                new_idx: new_offset + j,
                line,
            })
            .collect();
    }
    if m == 0 {
        return a
            .iter()
            .enumerate()
            .map(|(i, line)| Edit::Delete {
                old_idx: old_offset + i,
                line,
            })
            .collect();
    }

    let max = n + m;
    let offset = max as isize;
    let mut v = vec![0isize; 2 * max + 1];
    let mut trace = Vec::new();
    let mut end_x = n as isize;
    let mut end_y = m as isize;

    'outer: for d in 0..=max {
        trace.push(v.clone());
        let d_isize = d as isize;
        let mut k = -d_isize;
        while k <= d_isize {
            let k_idx = (k + offset) as usize;
            let mut x = if k == -d_isize || (k != d_isize && v[k_idx - 1] < v[k_idx + 1]) {
                v[k_idx + 1]
            } else {
                v[k_idx - 1] + 1
            };
            let mut y = x - k;

            while x < n as isize && y < m as isize && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[k_idx] = x;

            if x >= n as isize && y >= m as isize {
                end_x = x;
                end_y = y;
                break 'outer;
            }
            k += 2;
        }
    }

    let mut rev_ops = Vec::new();
    let mut x = end_x;
    let mut y = end_y;

    for d in (1..trace.len()).rev() {
        let v_prev = &trace[d];
        let d_isize = d as isize;
        let k = x - y;
        let prev_k = if k == -d_isize
            || (k != d_isize
                && v_prev[(k - 1 + offset) as usize] < v_prev[(k + 1 + offset) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = v_prev[(prev_k + offset) as usize];
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            rev_ops.push(Edit::Keep {
                old_idx: old_offset + x as usize,
                new_idx: new_offset + y as usize,
                line: a[x as usize],
            });
        }

        if x > prev_x {
            x -= 1;
            rev_ops.push(Edit::Delete {
                old_idx: old_offset + x as usize,
                line: a[x as usize],
            });
        } else if y > prev_y {
            y -= 1;
            rev_ops.push(Edit::Insert {
                new_idx: new_offset + y as usize,
                line: b[y as usize],
            });
        }
    }

    while x > 0 && y > 0 {
        x -= 1;
        y -= 1;
        rev_ops.push(Edit::Keep {
            old_idx: old_offset + x as usize,
            new_idx: new_offset + y as usize,
            line: a[x as usize],
        });
    }

    rev_ops.reverse();
    rev_ops
}

fn format_range(start: usize, count: usize) -> String {
    if count == 1 {
        format!("{start}")
    } else {
        format!("{start},{count}")
    }
}

fn format_unified_hunks(
    old_label: &str,
    new_label: &str,
    ops: &[Edit<'_>],
    old_len: usize,
    new_len: usize,
    old_no_eol: bool,
    new_no_eol: bool,
) -> String {
    let change_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(idx, op)| match op {
            Edit::Keep { .. } => None,
            Edit::Delete { .. } | Edit::Insert { .. } => Some(idx),
        })
        .collect();

    let mut out = String::new();
    let _ = writeln!(out, "--- {old_label}");
    let _ = writeln!(out, "+++ {new_label}");

    if change_indices.is_empty() {
        // Only trailing newline differs.
        if old_len > 0 && (old_no_eol || new_no_eol) {
            let start = old_len.saturating_sub(DIFF_CONTEXT_LINES);
            let ctx_count = old_len - start - 1;
            let _ = writeln!(
                out,
                "@@ -{} +{} @@",
                format_range(start + 1, old_len - start),
                format_range(start + 1, new_len - start)
            );
            for op in &ops[start..ops.len() - 1] {
                if let Edit::Keep { line, .. } = op {
                    let _ = writeln!(out, " {line}");
                }
            }
            if let Some(Edit::Keep { line, .. }) = ops.last() {
                let _ = writeln!(out, "-{line}");
                if old_no_eol {
                    let _ = writeln!(out, "\\ No newline at end of file");
                }
                let _ = writeln!(out, "+{line}");
                if new_no_eol {
                    let _ = writeln!(out, "\\ No newline at end of file");
                }
            }
            let _ = ctx_count;
        }
        return out;
    }

    let mut hunks: Vec<(usize, usize)> = Vec::new();
    let mut group_start = change_indices[0];
    let mut group_end = change_indices[0];

    for &idx in &change_indices[1..] {
        if idx <= group_end + 2 * DIFF_CONTEXT_LINES + 1 {
            group_end = idx;
        } else {
            hunks.push((
                group_start.saturating_sub(DIFF_CONTEXT_LINES),
                (group_end + DIFF_CONTEXT_LINES + 1).min(ops.len()),
            ));
            group_start = idx;
            group_end = idx;
        }
    }
    hunks.push((
        group_start.saturating_sub(DIFF_CONTEXT_LINES),
        (group_end + DIFF_CONTEXT_LINES + 1).min(ops.len()),
    ));

    for (hunk_start, hunk_end) in hunks {
        let slice = &ops[hunk_start..hunk_end];
        let old_count = slice
            .iter()
            .filter(|op| matches!(op, Edit::Keep { .. } | Edit::Delete { .. }))
            .count();
        let new_count = slice
            .iter()
            .filter(|op| matches!(op, Edit::Keep { .. } | Edit::Insert { .. }))
            .count();

        let old_start = compute_hunk_start(ops, hunk_start, old_count, true);
        let new_start = compute_hunk_start(ops, hunk_start, new_count, false);

        let _ = writeln!(
            out,
            "@@ -{} +{} @@",
            format_range(old_start, old_count),
            format_range(new_start, new_count)
        );

        for op in slice {
            match op {
                Edit::Keep {
                    old_idx,
                    new_idx,
                    line,
                } => {
                    let _ = writeln!(out, " {line}");
                    if (*old_idx + 1 == old_len && old_no_eol)
                        || (*new_idx + 1 == new_len && new_no_eol)
                    {
                        let _ = writeln!(out, "\\ No newline at end of file");
                    }
                }
                Edit::Delete { old_idx, line } => {
                    let _ = writeln!(out, "-{line}");
                    if *old_idx + 1 == old_len && old_no_eol {
                        let _ = writeln!(out, "\\ No newline at end of file");
                    }
                }
                Edit::Insert { new_idx, line } => {
                    let _ = writeln!(out, "+{line}");
                    if *new_idx + 1 == new_len && new_no_eol {
                        let _ = writeln!(out, "\\ No newline at end of file");
                    }
                }
            }
        }
    }

    out
}

fn compute_hunk_start(ops: &[Edit<'_>], hunk_start: usize, count: usize, is_old: bool) -> usize {
    let mut seen = 0usize;
    for op in &ops[..hunk_start] {
        let counts_for_side = match op {
            Edit::Keep { .. } => true,
            Edit::Delete { .. } => is_old,
            Edit::Insert { .. } => !is_old,
        };
        if counts_for_side {
            seen += 1;
        }
    }
    if count == 0 { seen } else { seen + 1 }
}

/// Reconstruct the staged baseline bytes for `record` from its locally cached repository
/// at `record.commit_sha`.
///
/// Returns `Ok(None)` cleanly if `record.repo_alias` is ad-hoc/not in `cfg.repos`,
/// if the repository is not cached locally, or if `record.commit_sha` is unavailable locally.
pub fn reconstruct_baseline_files(
    paths: &AppPaths,
    cfg: &Config,
    record: &InstalledRecord,
) -> Result<Option<BTreeMap<PathBuf, Vec<u8>>>> {
    if !cfg.repos.iter().any(|r| r.alias == record.repo_alias) {
        return Ok(None);
    }

    let Ok(cache_repo_dir) = GitClient::repo_dir(paths.repos_cache_dir(), &record.repo_alias)
    else {
        return Ok(None);
    };
    if !cache_repo_dir.join(".git").exists() {
        return Ok(None);
    }

    if !GitClient::commit_exists(&cache_repo_dir, &record.commit_sha)? {
        return Ok(None);
    }

    let scratch = ScratchDir::new("baseline")?;
    let checkout_dir = scratch.path().join("repo");
    let cache_remote = cache_repo_dir.to_string_lossy();
    GitClient::clone_repo(
        cache_remote.as_ref(),
        &checkout_dir,
        Some(&record.commit_sha),
    )?;

    let discovered = discovery::discover_repo(&checkout_dir)?;
    let Some(pkg) = discovered
        .packages
        .iter()
        .find(|p| p.name == record.name && p.kind == record.kind)
    else {
        return Ok(None);
    };

    let install_as = (record.installed_as != record.name).then_some(record.installed_as.as_str());
    let empty_shipped = ShippedInventory::default();
    let empty_set = BTreeSet::new();
    let mut rename_plan =
        rewrite::plan_renames(pkg, install_as, &empty_shipped, &empty_set, &empty_set)?;

    // Preserve any bundled-mod collision renames (`<as>-<mod>`) recorded in `record.files`.
    if let Some(as_name) = install_as {
        let installed_mod_dirs: BTreeSet<String> = record
            .files
            .iter()
            .filter_map(|f| {
                let mut comps = f.relative_path.components();
                match (comps.next(), comps.next()) {
                    (Some(Component::Normal(root)), Some(Component::Normal(name)))
                        if root == "mods" =>
                    {
                        name.to_str().map(ToString::to_string)
                    }
                    _ => None,
                }
            })
            .collect();

        for mod_dir in &pkg.mod_dirs {
            if let Some(orig_mod) = mod_dir.file_name().and_then(|s| s.to_str()) {
                validate_package_name(orig_mod)?;
                let prefixed = format!("{as_name}-{orig_mod}");
                if !installed_mod_dirs.contains(orig_mod) && installed_mod_dirs.contains(&prefixed)
                {
                    rename_plan
                        .mod_renames
                        .insert(orig_mod.to_string(), prefixed);
                }
            }
        }
    }

    let empty_external = BTreeMap::new();
    let staged = staging::stage_package(&checkout_dir, pkg, &rename_plan, &empty_external)?;

    let mut files = BTreeMap::new();
    for rel_path in &staged.staged_files {
        let bytes = fs::read(staged.root().join(rel_path))?;
        files.insert(rel_path.clone(), bytes);
    }

    Ok(Some(files))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;
    use crate::model::{ManagedFile, RepoSource};

    fn make_record(
        name: &str,
        installed_as: &str,
        kind: PackageKind,
        files: Vec<ManagedFile>,
    ) -> InstalledRecord {
        InstalledRecord {
            name: name.to_string(),
            installed_as: installed_as.to_string(),
            kind,
            repo_alias: "acme".to_string(),
            repo_rel_path: PathBuf::from(format!("mods/{name}")),
            commit_sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
            tracked_ref: Some("main".to_string()),
            explicit: true,
            dependencies: Vec::new(),
            audited_capabilities: Vec::new(),
            files,
            key_bindings: Vec::new(),
        }
    }

    fn git_run(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn resolve_installed_record_handles_unique_missing_and_disambiguation() {
        let mut lock = Lockfile::default();
        lock.upsert(make_record("alpha", "alpha", PackageKind::Mod, vec![]));
        lock.upsert(make_record("shared", "shared", PackageKind::Layout, vec![]));
        lock.upsert(make_record("shared", "shared", PackageKind::Mod, vec![]));

        let resolved = resolve_installed_record(&lock, "alpha").expect("unique bare mod");
        assert_eq!(resolved.kind, PackageKind::Mod);
        assert_eq!(resolved.installed_as, "alpha");

        let err = resolve_installed_record(&lock, "missing").expect_err("not installed");
        assert!(matches!(err, ShepherdError::PackageNotInstalled { .. }));

        let err = resolve_installed_record(&lock, "shared").expect_err("ambiguous bare name");
        match err {
            ShepherdError::AmbiguousInstalledPackage {
                package,
                candidates,
            } => {
                assert_eq!(package, "shared");
                assert_eq!(candidates, "layout:shared, mod:shared");
            }
            other => panic!("unexpected error: {other:?}"),
        }

        let layout = resolve_installed_record(&lock, "layout:shared").expect("layout prefix");
        assert_eq!(layout.kind, PackageKind::Layout);

        let mod_rec = resolve_installed_record(&lock, "mod:shared").expect("mod prefix");
        assert_eq!(mod_rec.kind, PackageKind::Mod);

        let err = resolve_installed_record(&lock, "layout:alpha").expect_err("wrong kind");
        assert!(matches!(err, ShepherdError::PackageNotInstalled { .. }));
    }

    #[test]
    fn detect_drift_clean_modified_missing_untracked_and_ignores_herdr_generated() {
        let tmp = TempDir::new().expect("tempdir");
        let herdr_home = tmp.path();
        let mod_dir = herdr_home.join("mods").join("pr-panel");
        fs::create_dir_all(mod_dir.join("lib")).expect("mkdir");

        let main_bytes = b"export default { name: 'pr-panel' };\n";
        let helper_bytes = b"export const x = 1;\n";
        let mod_json_bytes = br#"{"name":"pr-panel"}"#;

        fs::write(mod_dir.join("main.js"), main_bytes).expect("write main.js");
        fs::write(mod_dir.join("lib").join("helper.js"), helper_bytes).expect("write helper");
        fs::write(mod_dir.join("mod.json"), mod_json_bytes).expect("write mod.json");

        // Herdr-generated files should always be ignored.
        fs::write(mod_dir.join("jsconfig.json"), "{}").expect("write jsconfig");
        fs::write(mod_dir.join("gpui-kit.d.ts"), "// types").expect("write gpui-kit.d.ts");
        fs::write(mod_dir.join("herdr.d.ts"), "// types").expect("write herdr.d.ts");
        fs::write(mod_dir.join("custom.d.ts"), "// types").expect("write custom.d.ts");

        let record = make_record(
            "pr-panel",
            "pr-panel",
            PackageKind::Mod,
            vec![
                ManagedFile {
                    relative_path: PathBuf::from("mods/pr-panel/lib/helper.js"),
                    sha256: lockfile::sha256_bytes(helper_bytes),
                },
                ManagedFile {
                    relative_path: PathBuf::from("mods/pr-panel/main.js"),
                    sha256: lockfile::sha256_bytes(main_bytes),
                },
                ManagedFile {
                    relative_path: PathBuf::from("mods/pr-panel/mod.json"),
                    sha256: lockfile::sha256_bytes(mod_json_bytes),
                },
            ],
        );

        let clean = detect_drift(herdr_home, &record).expect("clean drift");
        assert!(clean.is_clean());
        assert!(clean.drifted_paths().is_empty());

        // Introduce modified, missing, and untracked files.
        fs::write(mod_dir.join("main.js"), b"// modified\n").expect("modify main.js");
        fs::remove_file(mod_dir.join("lib").join("helper.js")).expect("remove helper.js");
        fs::write(mod_dir.join("extra.js"), b"// untracked\n").expect("write extra.js");

        let drifted = detect_drift(herdr_home, &record).expect("drifted");
        assert!(!drifted.is_clean());
        assert_eq!(
            drifted.drifted_paths(),
            vec![
                PathBuf::from("mods/pr-panel/extra.js"),
                PathBuf::from("mods/pr-panel/lib/helper.js"),
                PathBuf::from("mods/pr-panel/main.js"),
            ]
        );

        assert_eq!(drifted.files[0].kind, DriftKind::Untracked);
        assert_eq!(drifted.files[0].expected_sha256, None);
        assert!(drifted.files[0].actual_sha256.is_some());

        assert_eq!(drifted.files[1].kind, DriftKind::Missing);
        assert_eq!(
            drifted.files[1].expected_sha256,
            Some(lockfile::sha256_bytes(helper_bytes))
        );
        assert_eq!(drifted.files[1].actual_sha256, None);

        assert_eq!(drifted.files[2].kind, DriftKind::Modified);
        assert_eq!(
            drifted.files[2].expected_sha256,
            Some(lockfile::sha256_bytes(main_bytes))
        );
        assert_eq!(
            drifted.files[2].actual_sha256,
            Some(lockfile::sha256_bytes(b"// modified\n"))
        );
    }

    #[test]
    fn detect_drift_layout_with_bundled_mod_and_ignores_unrelated_assets() {
        let tmp = TempDir::new().expect("tempdir");
        let herdr_home = tmp.path();
        fs::create_dir_all(herdr_home.join("layouts")).expect("mkdir layouts");
        fs::create_dir_all(herdr_home.join("mods").join("bundled-mod")).expect("mkdir bundled");
        fs::create_dir_all(herdr_home.join("mods").join("other-mod")).expect("mkdir other");

        let layout_bytes = br#"{"mods":["bundled-mod"]}"#;
        let mod_bytes = b"export default {};\n";

        fs::write(herdr_home.join("layouts/cockpit.json"), layout_bytes).expect("write layout");
        fs::write(herdr_home.join("layouts/unrelated.json"), b"{}").expect("write unrelated");
        fs::write(herdr_home.join("mods/bundled-mod/main.js"), mod_bytes).expect("write mod");
        fs::write(herdr_home.join("mods/other-mod/main.js"), b"x").expect("write other");

        let record = make_record(
            "cockpit",
            "cockpit",
            PackageKind::Layout,
            vec![
                ManagedFile {
                    relative_path: PathBuf::from("layouts/cockpit.json"),
                    sha256: lockfile::sha256_bytes(layout_bytes),
                },
                ManagedFile {
                    relative_path: PathBuf::from("mods/bundled-mod/main.js"),
                    sha256: lockfile::sha256_bytes(mod_bytes),
                },
            ],
        );

        let clean = detect_drift(herdr_home, &record).expect("clean layout");
        assert!(clean.is_clean());

        // Add untracked file in bundled mod & modify layout.
        fs::write(herdr_home.join("layouts/cockpit.json"), b"{}\n").expect("modify layout");
        fs::write(herdr_home.join("mods/bundled-mod/notes.txt"), b"hi").expect("untracked");

        let drifted = detect_drift(herdr_home, &record).expect("drifted layout");
        assert_eq!(
            drifted.drifted_paths(),
            vec![
                PathBuf::from("layouts/cockpit.json"),
                PathBuf::from("mods/bundled-mod/notes.txt"),
            ]
        );
        assert_eq!(drifted.files[0].kind, DriftKind::Modified);
        assert_eq!(drifted.files[1].kind, DriftKind::Untracked);
    }

    #[cfg(unix)]
    #[test]
    fn detect_drift_handles_symlink_replacement_and_rejects_escaping_paths() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().expect("tempdir");
        let herdr_home = tmp.path().join("herdr");
        let outside = tmp.path().join("outside.txt");
        fs::create_dir_all(herdr_home.join("mods/sym")).expect("mkdir");
        fs::create_dir_all(herdr_home.join("mods/other")).expect("mkdir other");
        fs::write(&outside, b"secret").expect("write outside");
        fs::write(herdr_home.join("mods/other/other.js"), b"other").expect("write other");

        let inside_link = herdr_home.join("mods/sym/main.js");
        symlink(herdr_home.join("mods/other/other.js"), &inside_link).expect("symlink inside");

        let record = make_record(
            "sym",
            "sym",
            PackageKind::Mod,
            vec![ManagedFile {
                relative_path: PathBuf::from("mods/sym/main.js"),
                sha256: lockfile::sha256_bytes(b"original"),
            }],
        );

        let drifted = detect_drift(&herdr_home, &record).expect("inside symlink is Modified");
        assert_eq!(drifted.files.len(), 1);
        assert_eq!(drifted.files[0].kind, DriftKind::Modified);
        assert_eq!(drifted.files[0].actual_sha256, None);

        // Replace with escaping symlink -> ValidationFailed.
        fs::remove_file(&inside_link).expect("remove inside symlink");
        symlink(&outside, &inside_link).expect("symlink outside");
        let err = detect_drift(&herdr_home, &record).expect_err("escaping symlink rejected");
        assert!(matches!(err, ShepherdError::ValidationFailed { .. }));

        // Reject `..` and absolute paths.
        let bad_rel = make_record(
            "bad",
            "bad",
            PackageKind::Mod,
            vec![ManagedFile {
                relative_path: PathBuf::from("../outside.txt"),
                sha256: "abc".to_string(),
            }],
        );
        assert!(matches!(
            detect_drift(&herdr_home, &bad_rel),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        let bad_abs = make_record(
            "bad",
            "bad",
            PackageKind::Mod,
            vec![ManagedFile {
                relative_path: PathBuf::from("/etc/passwd"),
                sha256: "abc".to_string(),
            }],
        );
        assert!(matches!(
            detect_drift(&herdr_home, &bad_abs),
            Err(ShepherdError::ValidationFailed { .. })
        ));
    }

    #[test]
    fn unified_diff_handles_text_context_and_binary_inputs() {
        let identical = unified_diff("a/file.js", "b/file.js", b"one\ntwo\n", b"one\ntwo\n");
        assert!(!identical.is_binary);
        assert!(!identical.has_changes);
        assert!(identical.text.is_empty());

        let old = b"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13\n14\n";
        let new = b"1\n2\n3\n4\nFIVE\n6\n7\n8\n9\n10\n11\n12\n13\nFOURTEEN\n";
        let diff = unified_diff("a/num.txt", "b/num.txt", old, new);
        assert!(!diff.is_binary);
        assert!(diff.has_changes);
        assert!(diff.text.starts_with("--- a/num.txt\n+++ b/num.txt\n"));
        assert!(
            diff.text
                .contains("@@ -2,7 +2,7 @@\n 2\n 3\n 4\n-5\n+FIVE\n 6\n 7\n 8\n")
        );
        assert!(
            diff.text
                .contains("@@ -11,4 +11,4 @@\n 11\n 12\n 13\n-14\n+FOURTEEN\n")
        );

        let nul_diff = unified_diff("a/bin", "b/bin", b"abc\0def", b"abc\0xyz");
        assert!(nul_diff.is_binary);
        assert!(nul_diff.has_changes);
        assert!(
            nul_diff
                .text
                .contains("Binary files a/bin and b/bin differ")
        );

        let bad_utf8 = unified_diff("a/raw", "b/raw", &[0xff, 0xfe], &[0xff, 0xfe]);
        assert!(bad_utf8.is_binary);
        assert!(!bad_utf8.has_changes);
        assert!(bad_utf8.text.is_empty());
    }

    #[test]
    fn reconstruct_baseline_files_handles_missing_cache_and_as_renames() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = AppPaths::resolve(
            Some(&tmp.path().join("herdr")),
            Some(&tmp.path().join("shepherd")),
            None,
        );
        fs::create_dir_all(&paths.herdr_home).expect("mkdir herdr");
        fs::create_dir_all(paths.repos_cache_dir()).expect("mkdir cache");

        // Unconfigured / ad-hoc repo returns Ok(None).
        let ad_hoc_rec = make_record("widget", "widget", PackageKind::Mod, vec![]);
        let cfg_empty = Config::default();
        assert_eq!(
            reconstruct_baseline_files(&paths, &cfg_empty, &ad_hoc_rec).expect("ad-hoc"),
            None
        );

        // Create a cached git repo with commit 1 and commit 2.
        let cached_repo = GitClient::repo_dir(paths.repos_cache_dir(), "acme").expect("repo_dir");
        fs::create_dir_all(cached_repo.join("mods/widget")).expect("mkdir mod");
        git_run(&cached_repo, &["init", "-b", "main"]);
        git_run(&cached_repo, &["config", "user.name", "Test"]);
        git_run(&cached_repo, &["config", "user.email", "test@example.com"]);

        fs::write(
            cached_repo.join("mods/widget/mod.json"),
            r#"{"name":"widget","palette":[{"command":"widget.toggle","title":"Toggle"}]}"#,
        )
        .expect("write mod.json");
        fs::write(
            cached_repo.join("mods/widget/main.js"),
            "const asset = 'mods/widget/icon.svg';\n",
        )
        .expect("write main.js");
        git_run(&cached_repo, &["add", "."]);
        git_run(&cached_repo, &["commit", "-m", "v1"]);
        let sha_v1 = git_run(&cached_repo, &["rev-parse", "HEAD"]);

        // Advance cached repo to v2 so baseline reconstruction must check out v1.
        fs::write(
            cached_repo.join("mods/widget/main.js"),
            "export default { id: 'widget', v: 2 };\n",
        )
        .expect("write v2");
        git_run(&cached_repo, &["add", "."]);
        git_run(&cached_repo, &["commit", "-m", "v2"]);

        let cfg = Config {
            repos: vec![RepoSource {
                alias: "acme".to_string(),
                remote: "acme/widgets".to_string(),
                default_ref: Some("main".to_string()),
            }],
            ..Config::default()
        };

        // Missing commit returns Ok(None).
        let mut missing_sha_rec = make_record("widget", "my-widget", PackageKind::Mod, vec![]);
        missing_sha_rec.commit_sha = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string();
        assert_eq!(
            reconstruct_baseline_files(&paths, &cfg, &missing_sha_rec).expect("missing sha"),
            None
        );

        // Valid v1 commit with `--as my-widget` reconstructs rewritten v1 bytes!
        let mut renamed_rec = make_record("widget", "my-widget", PackageKind::Mod, vec![]);
        renamed_rec.commit_sha = sha_v1;
        let baseline = reconstruct_baseline_files(&paths, &cfg, &renamed_rec)
            .expect("reconstruct")
            .expect("some baseline");

        let mod_json = std::str::from_utf8(
            baseline
                .get(&PathBuf::from("mods/my-widget/mod.json"))
                .expect("mod.json present"),
        )
        .expect("utf8");
        assert!(mod_json.contains("\"command\": \"my-widget.toggle\""));

        let main_js = std::str::from_utf8(
            baseline
                .get(&PathBuf::from("mods/my-widget/main.js"))
                .expect("main.js present"),
        )
        .expect("utf8");
        assert!(main_js.contains("mods/my-widget/icon.svg"));
        assert!(!main_js.contains("v: 2"));
    }
}
