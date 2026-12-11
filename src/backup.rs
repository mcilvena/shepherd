//! Pre-update / pre-force backup snapshots and rollback restoration.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::commands::repo_init::validate_package_name;
use crate::error::{Result, ShepherdError};
use crate::herdr::{self, ShippedInventory};
use crate::keys::{self, KeysMergePlan};
use crate::lockfile::atomic_write;
use crate::model::{InstalledRecord, ManagedKeyBinding, PackageKind};

const SNAPSHOT_MANIFEST_VERSION: u32 = 1;
const MANIFEST_FILE_NAME: &str = "manifest.toml";
const FILES_DIR_NAME: &str = "files";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Metadata manifest persisted as `manifest.toml` inside each snapshot directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub version: u32,
    pub created_at_epoch_secs: u64,
    pub reason: String,
    pub record: InstalledRecord,
    #[serde(default)]
    pub backed_up_files: Vec<PathBuf>,
}

/// A materialized snapshot on disk together with its parsed manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotInfo {
    pub dir: PathBuf,
    pub manifest: SnapshotManifest,
}

/// Summary of actions performed by [`restore_snapshot`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    pub snapshot_dir: PathBuf,
    pub restored_files: Vec<PathBuf>,
    pub removed_files: Vec<PathBuf>,
    pub keys_removed: usize,
    pub keys_restored: usize,
    pub record: InstalledRecord,
}

struct TempDirGuard {
    path: PathBuf,
    armed: bool,
}

impl TempDirGuard {
    fn create_in(parent: &Path) -> Result<Self> {
        fs::create_dir_all(parent)?;
        let pid = std::process::id();
        loop {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!(".tmp-{pid}-{seq}"));
            match fs::create_dir(&candidate) {
                Ok(()) => {
                    return Ok(Self {
                        path: candidate,
                        armed: true,
                    });
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

fn pkg_backups_dir(backups_dir: &Path, installed_as: &str, kind: PackageKind) -> Result<PathBuf> {
    validate_package_name(installed_as)?;
    Ok(backups_dir.join(format!("{kind}-{installed_as}")))
}

fn normalize_rel_path(path: &Path, context: &str) -> Result<PathBuf> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(ShepherdError::ValidationFailed {
            target: context.to_string(),
            details: format!("path must be non-empty and relative: {}", path.display()),
        });
    }

    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ShepherdError::ValidationFailed {
                    target: context.to_string(),
                    details: format!("unsafe relative path: {}", path.display()),
                });
            }
        }
    }

    if normalized.as_os_str().is_empty() {
        return Err(ShepherdError::ValidationFailed {
            target: context.to_string(),
            details: format!("path must be non-empty and relative: {}", path.display()),
        });
    }

    Ok(normalized)
}

fn is_herdr_generated_rel(rel_path: &Path) -> bool {
    rel_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(herdr::is_herdr_generated_file)
}

/// Verify that `base.join(rel_path)` does not traverse through a symlink escaping `base`.
///
/// If `base` or the target path does not exist yet, checks any existing prefix components
/// and returns `Ok(false)` when the full target path does not exist.
fn ensure_no_escaping_symlink(
    base: &Path,
    canonical_base: Option<&Path>,
    rel_path: &Path,
    context: &str,
) -> Result<bool> {
    let Some(canonical_base) = canonical_base else {
        return Ok(false);
    };

    let mut cur = base.to_path_buf();
    let mut seen_components = Vec::new();

    for comp in rel_path.components() {
        if let Component::Normal(part) = comp {
            cur.push(part);
            seen_components.push(part);

            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        let resolved = fs::canonicalize(&cur).map_err(|_| {
                            ShepherdError::ValidationFailed {
                                target: context.to_string(),
                                details: format!(
                                    "dangling or unsafe symlink in path: {}",
                                    rel_path.display()
                                ),
                            }
                        })?;
                        if !resolved.starts_with(canonical_base) {
                            return Err(ShepherdError::ValidationFailed {
                                target: context.to_string(),
                                details: format!(
                                    "symlink resolves outside root directory: {}",
                                    rel_path.display()
                                ),
                            });
                        }
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
                Err(err) => return Err(err.into()),
            }
        }
    }

    let resolved = fs::canonicalize(&cur).map_err(|_| ShepherdError::ValidationFailed {
        target: context.to_string(),
        details: format!("cannot resolve path: {}", rel_path.display()),
    })?;
    if !resolved.starts_with(canonical_base) {
        return Err(ShepherdError::ValidationFailed {
            target: context.to_string(),
            details: format!(
                "path resolves outside root directory: {}",
                rel_path.display()
            ),
        });
    }

    Ok(true)
}

fn copy_file_with_permissions(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    let meta = fs::metadata(src)?;
    fs::copy(src, dst)?;
    fs::set_permissions(dst, meta.permissions())?;
    Ok(())
}

fn atomic_copy_file_with_permissions(src: &Path, dst: &Path) -> Result<()> {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                ErrorKind::InvalidInput,
                format!("destination has no parent directory: {}", dst.display()),
            )
        })?;
    fs::create_dir_all(parent)?;

    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("shepherd");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dst.with_file_name(format!("{file_name}.tmp.{}.{seq}", std::process::id()));

    let copy_res = (|| -> Result<()> {
        let mut src_file = File::open(src)?;
        let src_meta = src_file.metadata()?;
        let mut dst_file = File::create(&tmp_path)?;
        io::copy(&mut src_file, &mut dst_file)?;
        dst_file.sync_data()?;
        drop(dst_file);
        fs::set_permissions(&tmp_path, src_meta.permissions())?;

        #[cfg(windows)]
        if dst.exists() {
            let _ = fs::remove_file(dst);
        }

        fs::rename(&tmp_path, dst)?;
        Ok(())
    })();

    if copy_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    copy_res
}

/// Create an atomic backup snapshot of `record` (and any `extra_rel_paths`) under
/// `backups_dir/<kind>-<installed_as>/<timestamp_ms>-<seq>/`.
pub fn create_snapshot(
    backups_dir: &Path,
    herdr_home: &Path,
    record: &InstalledRecord,
    extra_rel_paths: &[PathBuf],
    reason: &str,
) -> Result<SnapshotInfo> {
    let pkg_dir = pkg_backups_dir(backups_dir, &record.installed_as, record.kind)?;

    let mut candidate_paths = BTreeSet::new();
    for mf in &record.files {
        let norm = normalize_rel_path(&mf.relative_path, &record.installed_as)?;
        if !is_herdr_generated_rel(&norm) {
            candidate_paths.insert(norm);
        }
    }
    for extra in extra_rel_paths {
        let norm = normalize_rel_path(extra, &record.installed_as)?;
        if !is_herdr_generated_rel(&norm) {
            candidate_paths.insert(norm);
        }
    }

    let canonical_home = if herdr_home.exists() {
        Some(fs::canonicalize(herdr_home)?)
    } else {
        None
    };

    let mut temp_guard = TempDirGuard::create_in(&pkg_dir)?;
    let temp_files_root = temp_guard.path().join(FILES_DIR_NAME);
    fs::create_dir_all(&temp_files_root)?;

    let mut backed_up_files = Vec::new();
    for rel_path in candidate_paths {
        if !ensure_no_escaping_symlink(
            herdr_home,
            canonical_home.as_deref(),
            &rel_path,
            &record.installed_as,
        )? {
            continue;
        }

        let src = herdr_home.join(&rel_path);
        let meta = fs::metadata(&src)?;
        if !meta.is_file() {
            continue;
        }

        let dst = temp_files_root.join(&rel_path);
        copy_file_with_permissions(&src, &dst)?;
        backed_up_files.push(rel_path);
    }

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let manifest = SnapshotManifest {
        version: SNAPSHOT_MANIFEST_VERSION,
        created_at_epoch_secs: now.as_secs(),
        reason: reason.to_string(),
        record: record.clone(),
        backed_up_files,
    };

    let manifest_toml = toml::to_string_pretty(&manifest)?;
    atomic_write(
        &temp_guard.path().join(MANIFEST_FILE_NAME),
        manifest_toml.as_bytes(),
    )?;

    let ts_ms = now.as_millis();
    let mut final_dir = None;
    for seq in 0u32..10_000 {
        let candidate = pkg_dir.join(format!("{ts_ms:013}-{seq:04}"));
        if candidate.exists() {
            continue;
        }
        match fs::rename(temp_guard.path(), &candidate) {
            Ok(()) => {
                temp_guard.disarm();
                final_dir = Some(candidate);
                break;
            }
            Err(err)
                if err.kind() == ErrorKind::AlreadyExists
                    || err.kind() == ErrorKind::DirectoryNotEmpty =>
            {
                continue;
            }
            Err(err) => return Err(err.into()),
        }
    }

    let dir = final_dir.ok_or_else(|| {
        io::Error::new(
            ErrorKind::AlreadyExists,
            "unable to allocate unique snapshot directory",
        )
    })?;

    Ok(SnapshotInfo { dir, manifest })
}

fn parse_snapshot_dir_key(info: &SnapshotInfo) -> (u128, u64, String) {
    let dir_name = info
        .dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();

    if let Some((ts_str, seq_str)) = dir_name.split_once('-')
        && let (Ok(ts), Ok(seq)) = (ts_str.parse::<u128>(), seq_str.parse::<u64>())
    {
        return (ts, seq, dir_name);
    }

    (
        u128::from(info.manifest.created_at_epoch_secs) * 1000,
        0,
        dir_name,
    )
}

fn sort_snapshots_newest_first(snapshots: &mut [SnapshotInfo]) {
    snapshots.sort_by_key(|a| std::cmp::Reverse(parse_snapshot_dir_key(a)));
}

/// List all snapshots for `(installed_as, kind)` sorted newest-first.
pub fn list_snapshots(
    backups_dir: &Path,
    installed_as: &str,
    kind: PackageKind,
) -> Result<Vec<SnapshotInfo>> {
    let pkg_dir = pkg_backups_dir(backups_dir, installed_as, kind)?;
    if !pkg_dir.exists() {
        return Ok(Vec::new());
    }

    let mut snapshots = Vec::new();
    for entry in fs::read_dir(&pkg_dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !file_type.is_dir() || name.starts_with('.') {
            continue;
        }

        let dir = entry.path();
        let manifest_path = dir.join(MANIFEST_FILE_NAME);
        let raw = fs::read_to_string(&manifest_path)?;
        let manifest: SnapshotManifest = toml::from_str(&raw)?;
        snapshots.push(SnapshotInfo { dir, manifest });
    }

    sort_snapshots_newest_first(&mut snapshots);
    Ok(snapshots)
}

/// List snapshots matching `query` (`layout:<name>`, `mod:<name>`, or bare `<name>` across both kinds),
/// sorted newest-first.
pub fn list_all_snapshots_for_name(backups_dir: &Path, query: &str) -> Result<Vec<SnapshotInfo>> {
    if let Some(name) = query.strip_prefix("layout:") {
        return list_snapshots(backups_dir, name, PackageKind::Layout);
    }
    if let Some(name) = query.strip_prefix("mod:") {
        return list_snapshots(backups_dir, name, PackageKind::Mod);
    }

    validate_package_name(query)?;
    let mut combined = list_snapshots(backups_dir, query, PackageKind::Layout)?;
    combined.extend(list_snapshots(backups_dir, query, PackageKind::Mod)?);
    sort_snapshots_newest_first(&mut combined);
    Ok(combined)
}

/// Return the newest snapshot for `(installed_as, kind)`, if any.
pub fn latest_snapshot(
    backups_dir: &Path,
    installed_as: &str,
    kind: PackageKind,
) -> Result<Option<SnapshotInfo>> {
    Ok(list_snapshots(backups_dir, installed_as, kind)?
        .into_iter()
        .next())
}

fn check_rel_path_shipped(rel_path: &Path, shipped: &ShippedInventory) -> Result<()> {
    let mut comps = rel_path.components();
    let first = comps.next().and_then(|c| c.as_os_str().to_str());
    let second = comps.next().and_then(|c| c.as_os_str().to_str());

    match (first, second) {
        (Some("layouts"), Some(file)) => {
            let name = Path::new(file)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(file);
            if shipped.is_shipped_layout(name) {
                return Err(ShepherdError::ShippedAssetProtected {
                    kind: "layout".to_string(),
                    name: name.to_string(),
                });
            }
        }
        (Some("mods"), Some(mod_name)) if shipped.is_shipped_mod(mod_name) => {
            return Err(ShepherdError::ShippedAssetProtected {
                kind: "mod".to_string(),
                name: mod_name.to_string(),
            });
        }
        _ => {}
    }

    Ok(())
}

fn check_shipped_protection(
    record: &InstalledRecord,
    rel_paths: &[PathBuf],
    shipped: &ShippedInventory,
) -> Result<()> {
    match record.kind {
        PackageKind::Layout if shipped.is_shipped_layout(&record.installed_as) => {
            return Err(ShepherdError::ShippedAssetProtected {
                kind: "layout".to_string(),
                name: record.installed_as.clone(),
            });
        }
        PackageKind::Mod if shipped.is_shipped_mod(&record.installed_as) => {
            return Err(ShepherdError::ShippedAssetProtected {
                kind: "mod".to_string(),
                name: record.installed_as.clone(),
            });
        }
        _ => {}
    }

    for rel in rel_paths {
        check_rel_path_shipped(rel, shipped)?;
    }

    Ok(())
}

fn owned_mod_dir_of(rel_path: &Path) -> Option<PathBuf> {
    let mut comps = rel_path.components();
    let first = comps.next()?;
    let second = comps.next()?;
    if first.as_os_str() == "mods"
        && let Component::Normal(mod_name) = second
    {
        return Some(PathBuf::from("mods").join(mod_name));
    }
    None
}

fn clean_empty_subdirs(mod_dir: &Path, start_parent: &Path) {
    let mut cur = start_parent.to_path_buf();
    while cur.starts_with(mod_dir) && cur != mod_dir {
        if fs::remove_dir(&cur).is_err() {
            break;
        }
        let Some(next) = cur.parent() else {
            break;
        };
        cur = next.to_path_buf();
    }
}

/// Remove a defunct mod directory if it contains only empty directories and/or Herdr-generated
/// files (`jsconfig.json`, `*.d.ts`).
fn remove_defunct_mod_dir_if_only_generated(mod_dir: &Path) -> Result<()> {
    if !mod_dir.exists() {
        return Ok(());
    }

    let mut stack = vec![mod_dir.to_path_buf()];
    let mut generated_files = Vec::new();
    let mut dirs_post_order = Vec::new();

    while let Some(dir) = stack.pop() {
        dirs_post_order.push(dir.clone());
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if herdr::is_herdr_generated_file(&name) {
                    generated_files.push(entry.path());
                } else {
                    // Non-generated file still present; leave the mod directory intact.
                    return Ok(());
                }
            } else {
                return Ok(());
            }
        }
    }

    for file in generated_files {
        let _ = fs::remove_file(file);
    }
    for dir in dirs_post_order.into_iter().rev() {
        let _ = fs::remove_dir(dir);
    }

    Ok(())
}

fn reconcile_keys_on_restore(
    herdr_keys_path: &Path,
    backups_dir: &Path,
    current_record: Option<&InstalledRecord>,
    target_record: &InstalledRecord,
) -> Result<(usize, usize)> {
    let target_set: BTreeSet<(&str, &str, &str)> = target_record
        .key_bindings
        .iter()
        .map(|b| (b.section.as_str(), b.key.as_str(), b.action.as_str()))
        .collect();

    let mut keys_removed = 0usize;
    if let Some(cur) = current_record {
        let to_remove: Vec<ManagedKeyBinding> = cur
            .key_bindings
            .iter()
            .filter(|b| {
                !target_set.contains(&(b.section.as_str(), b.key.as_str(), b.action.as_str()))
            })
            .cloned()
            .collect();

        if !to_remove.is_empty() {
            keys_removed = keys::remove_managed(herdr_keys_path, backups_dir, &to_remove)?;
        }
    }

    let mut keys_restored = 0usize;
    if !target_record.key_bindings.is_empty() {
        let existing_root: Option<BTreeMap<String, Value>> = match fs::read(herdr_keys_path) {
            Ok(bytes) => {
                let value: Value = serde_json::from_slice(&bytes)?;
                match value {
                    Value::Object(map) => Some(map.into_iter().collect()),
                    _ => {
                        return Err(ShepherdError::ValidationFailed {
                            target: herdr_keys_path.display().to_string(),
                            details: "existing keys.json root must be a JSON object".to_string(),
                        });
                    }
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) => return Err(err.into()),
        };

        let mut additions = Vec::new();
        for binding in &target_record.key_bindings {
            let already_exists = existing_root
                .as_ref()
                .and_then(|root| root.get(&binding.section))
                .and_then(Value::as_object)
                .is_some_and(|sec| sec.contains_key(&binding.key));

            if !already_exists {
                additions.push(binding.clone());
            }
        }

        if !additions.is_empty() {
            let plan = KeysMergePlan {
                modifies_existing_file: existing_root.is_some(),
                additions,
                conflicts: Vec::new(),
                already_present: Vec::new(),
            };
            let applied = keys::apply_merge(herdr_keys_path, backups_dir, &plan)?;
            keys_restored = applied.len();
        }
    }

    Ok((keys_removed, keys_restored))
}

/// Restore `snapshot` into `herdr_home`, removing files added by `current_record` that were
/// absent from the snapshot and reconciling `keys.json` without clobbering user edits.
pub fn restore_snapshot(
    snapshot: &SnapshotInfo,
    herdr_home: &Path,
    backups_dir: &Path,
    current_record: Option<&InstalledRecord>,
    shipped: &ShippedInventory,
) -> Result<RestoreReport> {
    let target_record = &snapshot.manifest.record;
    validate_package_name(&target_record.installed_as)?;

    // 1. Normalize and validate all snapshot paths and current managed paths before touching disk.
    let mut normalized_backed_up = Vec::with_capacity(snapshot.manifest.backed_up_files.len());
    for rel in &snapshot.manifest.backed_up_files {
        let norm = normalize_rel_path(rel, &target_record.installed_as)?;
        normalized_backed_up.push(norm);
    }

    let mut normalized_current = Vec::new();
    if let Some(cur) = current_record {
        validate_package_name(&cur.installed_as)?;
        for mf in &cur.files {
            normalized_current.push(normalize_rel_path(&mf.relative_path, &cur.installed_as)?);
        }
    }

    // 2. Shipped-asset protection check before any filesystem mutation.
    check_shipped_protection(target_record, &normalized_backed_up, shipped)?;
    if let Some(cur) = current_record {
        check_shipped_protection(cur, &normalized_current, shipped)?;
    }

    // 3. Validate snapshot source files and herdr_home destination safety.
    let snapshot_files_root = snapshot.dir.join(FILES_DIR_NAME);
    let canonical_snapshot_files =
        fs::canonicalize(&snapshot_files_root).map_err(|_| ShepherdError::ValidationFailed {
            target: snapshot.dir.display().to_string(),
            details: "snapshot files directory is missing or unreadable".to_string(),
        })?;

    for rel in &normalized_backed_up {
        let src_exists = ensure_no_escaping_symlink(
            &snapshot_files_root,
            Some(&canonical_snapshot_files),
            rel,
            &target_record.installed_as,
        )?;
        let src = snapshot_files_root.join(rel);
        if !src_exists || !fs::symlink_metadata(&src)?.is_file() {
            return Err(ShepherdError::ValidationFailed {
                target: target_record.installed_as.clone(),
                details: format!("snapshot is missing backed-up file: {}", rel.display()),
            });
        }
    }

    let canonical_home = if herdr_home.exists() {
        Some(fs::canonicalize(herdr_home)?)
    } else {
        None
    };

    for rel in &normalized_backed_up {
        ensure_no_escaping_symlink(
            herdr_home,
            canonical_home.as_deref(),
            rel,
            &target_record.installed_as,
        )?;
    }
    for rel in &normalized_current {
        ensure_no_escaping_symlink(
            herdr_home,
            canonical_home.as_deref(),
            rel,
            &target_record.installed_as,
        )?;
    }

    // 4. Remove files owned by `current_record` that are NOT in the snapshot.
    let backed_up_set: BTreeSet<PathBuf> = normalized_backed_up.iter().cloned().collect();
    let active_mod_dirs: BTreeSet<PathBuf> = backed_up_set
        .iter()
        .filter_map(|p| owned_mod_dir_of(p))
        .collect();

    let mut removed_files = Vec::new();
    let mut defunct_mod_dirs = BTreeSet::new();

    for rel in &normalized_current {
        if backed_up_set.contains(rel) {
            continue;
        }

        let target = herdr_home.join(rel);
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_file() => {
                fs::remove_file(&target)?;
                removed_files.push(rel.clone());
                if let Some(mod_rel_dir) = owned_mod_dir_of(rel) {
                    let mod_abs = herdr_home.join(&mod_rel_dir);
                    if let Some(parent) = target.parent() {
                        clean_empty_subdirs(&mod_abs, parent);
                    }
                    if !active_mod_dirs.contains(&mod_rel_dir) {
                        defunct_mod_dirs.insert(mod_abs);
                    }
                }
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {
                if let Some(mod_rel_dir) = owned_mod_dir_of(rel)
                    && !active_mod_dirs.contains(&mod_rel_dir)
                {
                    defunct_mod_dirs.insert(herdr_home.join(&mod_rel_dir));
                }
            }
            Err(err) => return Err(err.into()),
        }
    }

    for mod_dir in defunct_mod_dirs {
        remove_defunct_mod_dir_if_only_generated(&mod_dir)?;
    }

    // 5. Restore snapshot files atomically into `herdr_home`.
    let mut restored_files = Vec::with_capacity(normalized_backed_up.len());
    for rel in &normalized_backed_up {
        let src = snapshot_files_root.join(rel);
        let dst = herdr_home.join(rel);
        atomic_copy_file_with_permissions(&src, &dst)?;
        restored_files.push(rel.clone());
    }

    removed_files.sort();
    restored_files.sort();

    // 6. Reconcile `keys.json` safely.
    let herdr_keys_path = herdr_home.join("keys.json");
    let (keys_removed, keys_restored) =
        reconcile_keys_on_restore(&herdr_keys_path, backups_dir, current_record, target_record)?;

    Ok(RestoreReport {
        snapshot_dir: snapshot.dir.clone(),
        restored_files,
        removed_files,
        keys_removed,
        keys_restored,
        record: target_record.clone(),
    })
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::*;
    use crate::model::ManagedFile;

    fn sample_record(installed_as: &str, kind: PackageKind, files: &[&str]) -> InstalledRecord {
        InstalledRecord {
            name: installed_as.to_string(),
            installed_as: installed_as.to_string(),
            kind,
            repo_alias: "acme".to_string(),
            repo_rel_path: PathBuf::from("."),
            commit_sha: "1111111111111111111111111111111111111111".to_string(),
            tracked_ref: Some("main".to_string()),
            explicit: true,
            dependencies: Vec::new(),
            audited_capabilities: Vec::new(),
            files: files
                .iter()
                .map(|p| ManagedFile {
                    relative_path: PathBuf::from(p),
                    sha256: "deadbeef".to_string(),
                })
                .collect(),
            key_bindings: Vec::new(),
        }
    }

    fn write_home_file(root: &Path, rel: &str, content: &str) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(full, content).expect("write file");
    }

    #[test]
    fn create_snapshot_captures_tracked_and_extra_files_skips_generated_and_preserves_perms() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_home = dir.path().join("herdr");
        let backups_dir = dir.path().join("backups");

        write_home_file(&herdr_home, "mods/demo/mod.json", "{\"name\":\"demo\"}\n");
        write_home_file(&herdr_home, "mods/demo/run.sh", "#!/bin/sh\necho hi\n");
        write_home_file(&herdr_home, "mods/demo/untracked.txt", "keep me\n");
        write_home_file(&herdr_home, "mods/demo/jsconfig.json", "{}\n");
        write_home_file(&herdr_home, "mods/demo/herdr.d.ts", "// types\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(herdr_home.join("mods/demo/run.sh"))
                .expect("meta")
                .permissions();
            perms.set_mode(0o755);
            fs::set_permissions(herdr_home.join("mods/demo/run.sh"), perms).expect("chmod");
        }

        let record = sample_record(
            "demo",
            PackageKind::Mod,
            &[
                "mods/demo/mod.json",
                "mods/demo/run.sh",
                "mods/demo/missing.js",
            ],
        );
        let extra = vec![
            PathBuf::from("mods/demo/untracked.txt"),
            PathBuf::from("mods/demo/jsconfig.json"),
        ];

        let snap = create_snapshot(&backups_dir, &herdr_home, &record, &extra, "force-update")
            .expect("create snapshot");

        assert!(snap.dir.starts_with(backups_dir.join("mod-demo")));
        assert_eq!(snap.manifest.version, 1);
        assert_eq!(snap.manifest.reason, "force-update");
        assert_eq!(
            snap.manifest.backed_up_files,
            vec![
                PathBuf::from("mods/demo/mod.json"),
                PathBuf::from("mods/demo/run.sh"),
                PathBuf::from("mods/demo/untracked.txt"),
            ]
        );
        assert!(!snap.dir.join("files/mods/demo/jsconfig.json").exists());
        assert!(!snap.dir.join("files/mods/demo/herdr.d.ts").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(snap.dir.join("files/mods/demo/run.sh"))
                .expect("snap meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "executable bit should be preserved");
        }
    }

    #[test]
    fn create_snapshot_rejects_traversal_and_escaping_symlinks() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_home = dir.path().join("herdr");
        let backups_dir = dir.path().join("backups");
        let outside = dir.path().join("secret.txt");
        fs::create_dir_all(herdr_home.join("mods/demo")).expect("mkdir");
        fs::write(&outside, "secret").expect("write outside");

        let mut bad_name = sample_record("../evil", PackageKind::Mod, &[]);
        bad_name.installed_as = "../evil".to_string();
        assert!(matches!(
            create_snapshot(&backups_dir, &herdr_home, &bad_name, &[], "update"),
            Err(ShepherdError::InvalidPackageName { .. })
        ));

        let bad_extra = sample_record("demo", PackageKind::Mod, &[]);
        assert!(matches!(
            create_snapshot(
                &backups_dir,
                &herdr_home,
                &bad_extra,
                &[PathBuf::from("../secret.txt")],
                "update"
            ),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, herdr_home.join("mods/demo/leak.txt"))
                .expect("symlink");
            let sym_rec = sample_record("demo", PackageKind::Mod, &["mods/demo/leak.txt"]);
            assert!(matches!(
                create_snapshot(&backups_dir, &herdr_home, &sym_rec, &[], "update"),
                Err(ShepherdError::ValidationFailed { .. })
            ));
        }
    }

    #[test]
    fn list_snapshots_and_query_disambiguate_kinds_and_sort_newest_first() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_home = dir.path().join("herdr");
        let backups_dir = dir.path().join("backups");

        write_home_file(&herdr_home, "layouts/shared.json", "{}\n");
        write_home_file(&herdr_home, "mods/shared/main.js", "export default {}\n");

        let layout_rec = sample_record("shared", PackageKind::Layout, &["layouts/shared.json"]);
        let mod_rec = sample_record("shared", PackageKind::Mod, &["mods/shared/main.js"]);

        let s1 =
            create_snapshot(&backups_dir, &herdr_home, &mod_rec, &[], "first-mod").expect("s1");
        thread::sleep(Duration::from_millis(5));
        let s2 = create_snapshot(&backups_dir, &herdr_home, &layout_rec, &[], "layout-snap")
            .expect("s2");
        thread::sleep(Duration::from_millis(5));
        let s3 =
            create_snapshot(&backups_dir, &herdr_home, &mod_rec, &[], "second-mod").expect("s3");

        let mod_snaps = list_snapshots(&backups_dir, "shared", PackageKind::Mod).expect("list mod");
        assert_eq!(mod_snaps.len(), 2);
        assert_eq!(mod_snaps[0].dir, s3.dir);
        assert_eq!(mod_snaps[1].dir, s1.dir);

        assert_eq!(
            latest_snapshot(&backups_dir, "shared", PackageKind::Mod)
                .expect("latest")
                .expect("some")
                .dir,
            s3.dir
        );

        let only_layout =
            list_all_snapshots_for_name(&backups_dir, "layout:shared").expect("layout:");
        assert_eq!(only_layout.len(), 1);
        assert_eq!(only_layout[0].dir, s2.dir);

        let only_mod = list_all_snapshots_for_name(&backups_dir, "mod:shared").expect("mod:");
        assert_eq!(only_mod.len(), 2);

        let all_shared = list_all_snapshots_for_name(&backups_dir, "shared").expect("bare");
        assert_eq!(all_shared.len(), 3);
        assert_eq!(all_shared[0].dir, s3.dir);
        assert_eq!(all_shared[1].dir, s2.dir);
        assert_eq!(all_shared[2].dir, s1.dir);
    }

    #[test]
    fn restore_snapshot_removes_newer_files_cleans_defunct_mod_dir_and_reconciles_keys() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_home = dir.path().join("herdr");
        let backups_dir = dir.path().join("backups");

        // v1 state: layout + mod-a + keys
        write_home_file(&herdr_home, "layouts/acme.json", "{\"v\":1}\n");
        write_home_file(&herdr_home, "mods/mod-a/main.js", "v1\n");
        write_home_file(&herdr_home, "mods/mod-a/jsconfig.json", "{}\n");
        write_home_file(
            &herdr_home,
            "keys.json",
            r#"{
  "global": {
    "ctrl+1": "mod-a.old",
    "ctrl+u": "user.custom"
  }
}
"#,
        );

        let mut v1_rec = sample_record(
            "acme",
            PackageKind::Layout,
            &["layouts/acme.json", "mods/mod-a/main.js"],
        );
        v1_rec.key_bindings = vec![
            ManagedKeyBinding {
                section: "global".to_string(),
                key: "ctrl+1".to_string(),
                action: "mod-a.old".to_string(),
            },
            ManagedKeyBinding {
                section: "global".to_string(),
                key: "ctrl+2".to_string(),
                action: "mod-a.conflict".to_string(),
            },
        ];

        let snap = create_snapshot(&backups_dir, &herdr_home, &v1_rec, &[], "update")
            .expect("create v1 snapshot");

        // Simulate v2 update: modified layout, deleted mod-a/main.js, added mod-b + generated files,
        // user edited ctrl+2, v2 added ctrl+3.
        write_home_file(&herdr_home, "layouts/acme.json", "{\"v\":2}\n");
        fs::remove_file(herdr_home.join("mods/mod-a/main.js")).expect("remove v1 mod-a");
        write_home_file(&herdr_home, "mods/mod-b/main.js", "v2\n");
        write_home_file(&herdr_home, "mods/mod-b/jsconfig.json", "{}\n");
        write_home_file(&herdr_home, "mods/mod-b/herdr.d.ts", "// types\n");
        write_home_file(
            &herdr_home,
            "keys.json",
            r#"{
  "global": {
    "ctrl+2": "user.edited",
    "ctrl+3": "mod-b.new",
    "ctrl+u": "user.custom"
  }
}
"#,
        );

        let mut v2_rec = sample_record(
            "acme",
            PackageKind::Layout,
            &["layouts/acme.json", "mods/mod-b/main.js"],
        );
        v2_rec.key_bindings = vec![ManagedKeyBinding {
            section: "global".to_string(),
            key: "ctrl+3".to_string(),
            action: "mod-b.new".to_string(),
        }];

        let shipped = ShippedInventory::default();
        let report = restore_snapshot(&snap, &herdr_home, &backups_dir, Some(&v2_rec), &shipped)
            .expect("restore snapshot");

        assert_eq!(
            fs::read_to_string(herdr_home.join("layouts/acme.json")).expect("read layout"),
            "{\"v\":1}\n"
        );
        assert_eq!(
            fs::read_to_string(herdr_home.join("mods/mod-a/main.js")).expect("read mod-a"),
            "v1\n"
        );
        assert!(
            herdr_home.join("mods/mod-a/jsconfig.json").exists(),
            "active mod dir should keep its Herdr-generated jsconfig.json"
        );
        assert!(
            !herdr_home.join("mods/mod-b").exists(),
            "defunct mod-b dir and its generated files should be removed"
        );
        assert_eq!(
            report.removed_files,
            vec![PathBuf::from("mods/mod-b/main.js")]
        );
        assert_eq!(report.keys_removed, 1);
        assert_eq!(report.keys_restored, 1);

        let keys_val: Value =
            serde_json::from_str(&fs::read_to_string(herdr_home.join("keys.json")).expect("keys"))
                .expect("parse keys");
        assert_eq!(keys_val["global"]["ctrl+1"], "mod-a.old");
        assert_eq!(keys_val["global"]["ctrl+2"], "user.edited");
        assert_eq!(keys_val["global"]["ctrl+u"], "user.custom");
        assert!(keys_val["global"].get("ctrl+3").is_none());

        let has_keys_backup = fs::read_dir(&backups_dir)
            .expect("read backups")
            .flatten()
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("keys.json.bak.")
            });
        assert!(has_keys_backup, "keys.json backup should be created");
    }

    #[test]
    fn restore_snapshot_refuses_shipped_assets_and_unsafe_paths() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_home = dir.path().join("herdr");
        let backups_dir = dir.path().join("backups");

        write_home_file(&herdr_home, "layouts/main.json", "{}\n");
        let shipped_rec = sample_record("main", PackageKind::Layout, &["layouts/main.json"]);
        let snap =
            create_snapshot(&backups_dir, &herdr_home, &shipped_rec, &[], "update").expect("snap");

        let shipped =
            ShippedInventory::from_json_str(r#"{"layout:main":{"json":"1"}}"#).expect("shipped");
        let err = restore_snapshot(&snap, &herdr_home, &backups_dir, None, &shipped)
            .expect_err("must refuse shipped");
        assert!(matches!(err, ShepherdError::ShippedAssetProtected { .. }));

        let mut bad_snap = snap.clone();
        bad_snap.manifest.backed_up_files = vec![PathBuf::from("../outside.txt")];
        let err = restore_snapshot(
            &bad_snap,
            &herdr_home,
            &backups_dir,
            None,
            &ShippedInventory::default(),
        )
        .expect_err("must reject traversal");
        assert!(matches!(err, ShepherdError::ValidationFailed { .. }));
    }
}
