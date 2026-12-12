//! `shepherd rollback <package>`: restore a package from its most recent backup snapshot.

use crate::style;
use anstream::println;
use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::Serialize;

use crate::backup::{self, SnapshotInfo};
use crate::commands::repo::short_sha;
use crate::error::{Result, ShepherdError};
use crate::herdr::ShippedInventory;
use crate::lockfile;
use crate::model::{InstalledRecord, PackageKind};
use crate::paths::AppPaths;

/// Report returned by `shepherd rollback` (both dry-run and applied).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RollbackReport {
    pub dry_run: bool,
    pub name: String,
    pub installed_as: String,
    pub kind: PackageKind,
    pub snapshot_dir: PathBuf,
    pub snapshot_reason: String,
    pub snapshot_created_at_epoch_secs: u64,
    /// Commit SHA currently installed (if the package is installed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_commit_sha: Option<String>,
    /// Commit SHA restored from the snapshot.
    pub restored_commit_sha: String,
    pub restored_files: Vec<PathBuf>,
    pub removed_files: Vec<PathBuf>,
    pub keys_removed: usize,
    pub keys_restored: usize,
}

/// Execute `shepherd rollback`.
pub fn run(paths: &AppPaths, package: &str, dry_run: bool, json_output: bool) -> Result<()> {
    let report = rollback_package(paths, package, dry_run)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }
    Ok(())
}

/// Locate the latest snapshot for `package` and restore (or preview restoring) it.
pub fn rollback_package(paths: &AppPaths, package: &str, dry_run: bool) -> Result<RollbackReport> {
    if !paths.herdr_home.is_dir() {
        return Err(ShepherdError::HerdrHomeNotFound(paths.herdr_home.clone()));
    }
    let mut lock = lockfile::load(&paths.lock_file())?;
    let shipped = if paths.installed_json().is_file() {
        ShippedInventory::load(&paths.installed_json())?
    } else {
        ShippedInventory::default()
    };

    let backups = paths.backups_dir();
    let snapshots = backup::list_all_snapshots_for_name(&backups, package.trim())?;
    let Some(snapshot) = snapshots.first().cloned() else {
        return Err(ShepherdError::NoBackupFound {
            package: package.to_string(),
        });
    };

    let kinds: BTreeSet<&str> = snapshots
        .iter()
        .map(|s| match s.manifest.record.kind {
            PackageKind::Layout => "layout",
            PackageKind::Mod => "mod",
        })
        .collect();
    if kinds.len() > 1 {
        let name = &snapshot.manifest.record.installed_as;
        return Err(ShepherdError::AmbiguousInstalledPackage {
            package: package.to_string(),
            candidates: format!("layout:{name}, mod:{name}"),
        });
    }

    let target = &snapshot.manifest.record;
    let current = lock.find(&target.installed_as, target.kind).cloned();

    if dry_run {
        return Ok(preview(&snapshot, current.as_ref()));
    }

    let restored = backup::restore_snapshot(
        &snapshot,
        &paths.herdr_home,
        &backups,
        current.as_ref(),
        &shipped,
    )?;
    lock.upsert(restored.record.clone());
    lockfile::save(&paths.lock_file(), &lock)?;

    Ok(RollbackReport {
        dry_run: false,
        name: restored.record.name.clone(),
        installed_as: restored.record.installed_as.clone(),
        kind: restored.record.kind,
        snapshot_dir: snapshot.dir.clone(),
        snapshot_reason: snapshot.manifest.reason.clone(),
        snapshot_created_at_epoch_secs: snapshot.manifest.created_at_epoch_secs,
        current_commit_sha: current.map(|c| c.commit_sha),
        restored_commit_sha: restored.record.commit_sha.clone(),
        restored_files: restored.restored_files,
        removed_files: restored.removed_files,
        keys_removed: restored.keys_removed,
        keys_restored: restored.keys_restored,
    })
}

fn preview(snapshot: &SnapshotInfo, current: Option<&InstalledRecord>) -> RollbackReport {
    let target = &snapshot.manifest.record;
    let restored_files: BTreeSet<PathBuf> =
        snapshot.manifest.backed_up_files.iter().cloned().collect();
    let removed_files: Vec<PathBuf> = current
        .map(|c| {
            c.files
                .iter()
                .map(|f| f.relative_path.clone())
                .filter(|p| !restored_files.contains(p))
                .collect()
        })
        .unwrap_or_default();
    let keys_removed = current.map_or(0, |c| {
        c.key_bindings
            .iter()
            .filter(|b| !target.key_bindings.contains(b))
            .count()
    });
    RollbackReport {
        dry_run: true,
        name: target.name.clone(),
        installed_as: target.installed_as.clone(),
        kind: target.kind,
        snapshot_dir: snapshot.dir.clone(),
        snapshot_reason: snapshot.manifest.reason.clone(),
        snapshot_created_at_epoch_secs: snapshot.manifest.created_at_epoch_secs,
        current_commit_sha: current.map(|c| c.commit_sha.clone()),
        restored_commit_sha: target.commit_sha.clone(),
        restored_files: restored_files.into_iter().collect(),
        removed_files,
        keys_removed,
        keys_restored: target.key_bindings.len(),
    }
}

fn print_human(report: &RollbackReport) {
    let verb = if report.dry_run {
        "Would roll back"
    } else {
        "Rolled back"
    };
    let current = report
        .current_commit_sha
        .as_deref()
        .map_or_else(|| "removed".to_string(), |s| short_sha(s).to_string());
    println!(
        "{} {} '{}': {} -> {} {}",
        if report.dry_run {
            style::yellow(style::bold(verb))
        } else {
            style::green(style::bold(verb))
        },
        report.kind,
        style::name(&report.installed_as),
        style::dim(current),
        style::cyan(short_sha(&report.restored_commit_sha)),
        style::dim(format!("(snapshot reason: {})", report.snapshot_reason))
    );
    println!(
        "  {} {}",
        style::dim("snapshot:"),
        report.snapshot_dir.display()
    );
    for f in &report.restored_files {
        println!("  {} {}", style::green("restore"), f.display());
    }
    for f in &report.removed_files {
        println!("  {}  {}", style::red("remove"), f.display());
    }
    if report.keys_removed > 0 || report.keys_restored > 0 {
        println!(
            "  keys.json: {} removed, {} restored",
            report.keys_removed, report.keys_restored
        );
    }
}
