//! `shepherd remove`: safely uninstall a Shepherd-managed layout or mod.

use crate::style;
use anstream::eprintln;
use anstream::println;
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use crate::backup;
use crate::drift::{self, PackageDrift};
use crate::error::{Result, ShepherdError};
use crate::herdr::ShippedInventory;
use crate::keys;
use crate::lockfile;
use crate::model::{InstalledRecord, Lockfile, ManagedKeyBinding, PackageKind};
use crate::paths::AppPaths;

/// Options for [`run`].
#[derive(Debug, Clone, Copy)]
pub struct RemoveOptions {
    pub force: bool,
    pub dry_run: bool,
    pub json_output: bool,
}

/// One package scheduled for deletion.
#[derive(Debug, Clone, Serialize)]
pub struct RemovedPackage {
    pub installed_as: String,
    pub kind: PackageKind,
    pub files: Vec<PathBuf>,
    pub drifted_files: Vec<PathBuf>,
    pub snapshot_needed: bool,
}

/// Orphaned dependency that was kept installed.
#[derive(Debug, Clone, Serialize)]
pub struct KeptOrphan {
    pub installed_as: String,
    pub reason: String,
}

/// Structured result of `shepherd remove`.
#[derive(Debug, Clone, Serialize)]
pub struct RemoveReport {
    pub dry_run: bool,
    pub forced: bool,
    pub target: RemovedPackage,
    pub pruned: Vec<RemovedPackage>,
    pub kept_orphans: Vec<KeptOrphan>,
    pub keybindings: Vec<ManagedKeyBinding>,
    pub keybindings_removed: usize,
    pub snapshot_needed: bool,
    pub snapshots: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

struct PlanItem {
    record: InstalledRecord,
    drift: PackageDrift,
}

/// Entry point for `shepherd remove`.
pub fn run(paths: &AppPaths, package: &str, opts: RemoveOptions) -> Result<()> {
    let report = remove_package(paths, package, opts)?;
    if opts.json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }
    Ok(())
}

/// Plan and (unless `dry_run`) perform the removal.
pub fn remove_package(
    paths: &AppPaths,
    package: &str,
    opts: RemoveOptions,
) -> Result<RemoveReport> {
    if !paths.herdr_home.is_dir() {
        return Err(ShepherdError::HerdrHomeNotFound(paths.herdr_home.clone()));
    }
    let mut lock = lockfile::load(&paths.lock_file())?;
    let shipped = if paths.installed_json().is_file() {
        ShippedInventory::load(&paths.installed_json())?
    } else {
        ShippedInventory::default()
    };

    let record = drift::resolve_installed_record(&lock, package)?.clone();

    if let Some((kind, name)) = shipped_violation(&record, &shipped) {
        return Err(ShepherdError::ShippedAssetProtected { kind, name });
    }

    let dependents: Vec<String> = lock
        .dependents_of(&record.installed_as)
        .iter()
        .map(|r| r.installed_as.clone())
        .collect();
    if !dependents.is_empty() {
        return Err(ShepherdError::StillRequired {
            package: record.installed_as.clone(),
            dependents,
        });
    }

    let target_drift = drift::detect_drift(&paths.herdr_home, &record)?;
    if !target_drift.is_clean() && !opts.force {
        return Err(ShepherdError::LocalModifications {
            name: record.installed_as.clone(),
            paths: target_drift.drifted_paths(),
        });
    }

    let mut plan = vec![PlanItem {
        record,
        drift: target_drift,
    }];
    let mut kept: Vec<KeptOrphan> = Vec::new();
    plan_orphans(paths, &lock, &shipped, opts.force, &mut plan, &mut kept)?;

    let mut warnings: Vec<String> = kept
        .iter()
        .map(|k| {
            format!(
                "kept orphaned dependency '{}' installed: {}",
                k.installed_as, k.reason
            )
        })
        .collect();

    let keybindings: Vec<ManagedKeyBinding> = plan
        .iter()
        .flat_map(|p| p.record.key_bindings.iter().cloned())
        .collect();
    let snapshot_needed = plan.iter().any(|p| !p.drift.is_clean());

    let describe = |item: &PlanItem| RemovedPackage {
        installed_as: item.record.installed_as.clone(),
        kind: item.record.kind,
        files: item
            .record
            .files
            .iter()
            .map(|f| f.relative_path.clone())
            .collect(),
        drifted_files: item.drift.drifted_paths(),
        snapshot_needed: !item.drift.is_clean(),
    };
    let target_desc = describe(&plan[0]);
    let pruned_desc: Vec<RemovedPackage> = plan[1..].iter().map(describe).collect();

    let mut report = RemoveReport {
        dry_run: opts.dry_run,
        forced: opts.force,
        target: target_desc,
        pruned: pruned_desc,
        kept_orphans: kept,
        keybindings: keybindings.clone(),
        keybindings_removed: 0,
        snapshot_needed,
        snapshots: Vec::new(),
        warnings: Vec::new(),
    };

    if opts.dry_run {
        report.warnings = warnings;
        return Ok(report);
    }

    // Snapshot drifted packages before touching anything.
    let mut snapshots = Vec::new();
    for item in &plan {
        if item.drift.is_clean() {
            continue;
        }
        let mut snap_record = item.record.clone();
        snap_record
            .files
            .retain(|f| paths.herdr_home.join(&f.relative_path).is_file());
        let extra: Vec<PathBuf> = item
            .drift
            .files
            .iter()
            .filter(|f| f.kind == drift::DriftKind::Untracked)
            .map(|f| f.relative_path.clone())
            .collect();
        let info = backup::create_snapshot(
            &paths.backups_dir(),
            &paths.herdr_home,
            &snap_record,
            &extra,
            "force-remove",
        )?;
        snapshots.push(info.dir);
    }

    // Validate every path before deleting anything.
    for item in &plan {
        for f in &item.record.files {
            validate_rel(&f.relative_path)?;
        }
    }

    let removed_keys: Vec<(String, PackageKind)> = plan
        .iter()
        .map(|p| (p.record.installed_as.clone(), p.record.kind))
        .collect();
    for item in &plan {
        delete_package(paths, &lock, &removed_keys, &item.record)?;
    }

    report.keybindings_removed =
        keys::remove_managed(&paths.keys_json(), &paths.backups_dir(), &keybindings)?;

    for (name, kind) in &removed_keys {
        lock.remove(name, *kind);
    }
    lockfile::save(&paths.lock_file(), &lock)?;

    report.snapshots = snapshots;
    report.warnings = std::mem::take(&mut warnings);
    Ok(report)
}

/// Returns `(kind, name)` of the first Herdr-shipped asset owned by `record`.
fn shipped_violation(
    record: &InstalledRecord,
    shipped: &ShippedInventory,
) -> Option<(String, String)> {
    match record.kind {
        PackageKind::Layout if shipped.is_shipped_layout(&record.installed_as) => {
            return Some(("layout".to_string(), record.installed_as.clone()));
        }
        PackageKind::Mod if shipped.is_shipped_mod(&record.installed_as) => {
            return Some(("mod".to_string(), record.installed_as.clone()));
        }
        _ => {}
    }
    for dir in owned_mod_dirs(record) {
        if let Some(name) = dir.file_name().and_then(|n| n.to_str())
            && shipped.is_shipped_mod(name)
        {
            return Some(("mod".to_string(), name.to_string()));
        }
    }
    None
}

fn plan_orphans(
    paths: &AppPaths,
    lock: &Lockfile,
    shipped: &ShippedInventory,
    force: bool,
    plan: &mut Vec<PlanItem>,
    kept: &mut Vec<KeptOrphan>,
) -> Result<()> {
    loop {
        let mut changed = false;
        let removed: Vec<(String, PackageKind)> = plan
            .iter()
            .map(|p| (p.record.installed_as.clone(), p.record.kind))
            .collect();

        let mut candidates: Vec<String> = Vec::new();
        for item in plan.iter() {
            for dep in &item.record.dependencies {
                if !candidates.contains(dep) {
                    candidates.push(dep.clone());
                }
            }
        }

        for dep in candidates {
            if removed.contains(&(dep.clone(), PackageKind::Mod))
                || kept.iter().any(|k| k.installed_as == dep)
            {
                continue;
            }
            let Some(rec) = lock.find(&dep, PackageKind::Mod) else {
                continue;
            };
            if rec.explicit {
                continue;
            }
            let still_needed = lock
                .dependents_of(&dep)
                .iter()
                .any(|d| !removed.contains(&(d.installed_as.clone(), d.kind)));
            if still_needed {
                continue;
            }
            if let Some((_, name)) = shipped_violation(rec, shipped) {
                kept.push(KeptOrphan {
                    installed_as: dep,
                    reason: format!("Herdr-shipped asset '{name}' is protected"),
                });
                continue;
            }
            let drift = drift::detect_drift(&paths.herdr_home, rec)?;
            if !drift.is_clean() && !force {
                kept.push(KeptOrphan {
                    installed_as: dep,
                    reason: "local modifications detected (use --force to remove)".to_string(),
                });
                continue;
            }
            plan.push(PlanItem {
                record: rec.clone(),
                drift,
            });
            changed = true;
            break;
        }
        if !changed {
            return Ok(());
        }
    }
}

fn validate_rel(rel: &Path) -> Result<()> {
    let ok = !rel.as_os_str().is_empty()
        && rel
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if ok {
        Ok(())
    } else {
        Err(ShepherdError::ValidationFailed {
            target: rel.display().to_string(),
            details: "managed file path must be relative without '..'".to_string(),
        })
    }
}

fn owned_mod_dirs(record: &InstalledRecord) -> BTreeSet<PathBuf> {
    let mut dirs = BTreeSet::new();
    for f in &record.files {
        let comps: Vec<Component> = f.relative_path.components().collect();
        if comps.len() >= 3
            && let (Component::Normal(root), Component::Normal(name)) = (comps[0], comps[1])
            && root == "mods"
        {
            dirs.insert(PathBuf::from("mods").join(name));
        }
    }
    dirs
}

fn delete_package(
    paths: &AppPaths,
    lock: &Lockfile,
    removed: &[(String, PackageKind)],
    record: &InstalledRecord,
) -> Result<()> {
    for f in &record.files {
        let full = paths.herdr_home.join(&f.relative_path);
        match fs::remove_file(&full) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) if e.kind() == ErrorKind::IsADirectory => {}
            Err(e) => return Err(e.into()),
        }
    }

    for dir in owned_mod_dirs(record) {
        let shared = lock
            .installed
            .iter()
            .filter(|r| !removed.contains(&(r.installed_as.clone(), r.kind)))
            .any(|r| owned_mod_dirs(r).contains(&dir));
        if shared {
            continue;
        }
        let full = paths.herdr_home.join(&dir);
        match fs::symlink_metadata(&full) {
            Ok(meta) if meta.is_dir() => fs::remove_dir_all(&full)?,
            Ok(_) => fs::remove_file(&full)?,
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn print_human(report: &RemoveReport) {
    let verb = if report.dry_run {
        "Would remove"
    } else {
        "Removed"
    };
    let describe = |p: &RemovedPackage| {
        println!(
            "{} {} '{}'",
            if report.dry_run {
                style::yellow(style::bold(verb))
            } else {
                style::green(style::bold(verb))
            },
            p.kind,
            style::name(&p.installed_as)
        );
        for f in &p.files {
            println!("  {} {}", style::red("-"), f.display());
        }
        for f in &p.drifted_files {
            println!("  {} {}", style::yellow("! drifted:"), f.display());
        }
    };
    describe(&report.target);
    if !report.pruned.is_empty() {
        println!("{}", style::bold("Pruned orphaned dependencies:"));
        for p in &report.pruned {
            describe(p);
        }
    }
    if !report.keybindings.is_empty() {
        if report.dry_run {
            println!("{}", style::bold("Keybindings to remove:"));
            for k in &report.keybindings {
                println!(
                    "  {} [{}] {} = {}",
                    style::red("-"),
                    k.section,
                    k.key,
                    k.action
                );
            }
        } else {
            println!(
                "Removed {} managed keybinding(s)",
                report.keybindings_removed
            );
        }
    }
    if report.dry_run {
        println!(
            "Snapshot needed: {}",
            if report.snapshot_needed { "yes" } else { "no" }
        );
    }
    for s in &report.snapshots {
        println!("{} {}", style::dim("Backup snapshot:"), s.display());
    }
    for w in &report.warnings {
        eprintln!("{} {w}", style::yellow("warning:"));
    }
}
