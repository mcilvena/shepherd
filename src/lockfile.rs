use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};

use crate::error::{Result, ShepherdError};
use crate::herdr;
use crate::model::{InstalledRecord, Lockfile, ManagedFile, PackageKind};

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn bytes_to_lower_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX_DIGITS[(b >> 4) as usize] as char);
        out.push(HEX_DIGITS[(b & 0x0f) as usize] as char);
    }
    out
}

fn kind_sort_key(kind: PackageKind) -> u8 {
    match kind {
        PackageKind::Layout => 0,
        PackageKind::Mod => 1,
    }
}

/// Write `contents` to `path` atomically via a sibling temp file and Windows-safe rename.
pub(crate) fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("shepherd");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = path.with_file_name(format!("{file_name}.tmp.{}.{seq}", std::process::id()));

    if let Err(err) = fs::write(&tmp_path, contents) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    #[cfg(windows)]
    if path.exists() {
        let _ = fs::remove_file(path);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

/// Load `lock.toml` from `path`, returning `Lockfile::default()` if the file does not exist.
pub fn load(path: &Path) -> Result<Lockfile> {
    match fs::read_to_string(path) {
        Ok(raw) => {
            let lock: Lockfile = toml::from_str(&raw)?;
            Ok(lock)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Lockfile::default()),
        Err(err) => Err(err.into()),
    }
}

/// Persist `lock` to `path`, creating parent directories and writing atomically.
pub fn save(path: &Path, lock: &Lockfile) -> Result<()> {
    let serialized = toml::to_string_pretty(lock)?;
    atomic_write(path, serialized.as_bytes())
}

/// Compute the lowercase 64-character SHA-256 hex digest of `bytes`.
pub fn sha256_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    bytes_to_lower_hex(&digest)
}

/// Compute the lowercase 64-character SHA-256 hex digest of the file at `path`.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];

    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }

    Ok(bytes_to_lower_hex(&hasher.finalize()))
}

fn normalize_managed_rel_path(path: &Path) -> Result<PathBuf> {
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

/// Hash each relative file under `herdr_home`, skipping Herdr-generated support files
/// (`jsconfig.json`, `*.d.ts`), rejecting absolute/`..` or escaping paths, and returning
/// deterministic sorted `ManagedFile` records.
pub fn collect_managed_files(herdr_home: &Path, rel_paths: &[PathBuf]) -> Result<Vec<ManagedFile>> {
    let mut unique_rel_paths = BTreeSet::new();

    for rel in rel_paths {
        let normalized = normalize_managed_rel_path(rel)?;
        let is_generated = normalized
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(herdr::is_herdr_generated_file);
        if is_generated {
            continue;
        }
        unique_rel_paths.insert(normalized);
    }

    if unique_rel_paths.is_empty() {
        return Ok(Vec::new());
    }

    let canonical_home = fs::canonicalize(herdr_home)?;
    let mut managed = Vec::with_capacity(unique_rel_paths.len());

    for rel_path in unique_rel_paths {
        let full_path = herdr_home.join(&rel_path);
        let canonical_full = fs::canonicalize(&full_path)?;

        if !canonical_full.starts_with(&canonical_home) {
            return Err(ShepherdError::ValidationFailed {
                target: rel_path.display().to_string(),
                details: "managed file resolves outside herdr home".to_string(),
            });
        }

        if !canonical_full.is_file() {
            return Err(ShepherdError::ValidationFailed {
                target: rel_path.display().to_string(),
                details: "managed file path must point to a regular file".to_string(),
            });
        }

        let sha256 = sha256_file(&canonical_full)?;
        managed.push(ManagedFile {
            relative_path: rel_path,
            sha256,
        });
    }

    Ok(managed)
}

impl Lockfile {
    /// Find an installed record by its local `installed_as` name and `PackageKind`.
    ///
    /// Prefer this over [`Self::find_by_installed_as`] whenever the kind is known, because
    /// Herdr namespaces layouts (`layout:<name>`) separately from mods (`<name>`), allowing a
    /// layout and a mod to share the same `installed_as` name.
    pub fn find(&self, installed_as: &str, kind: PackageKind) -> Option<&InstalledRecord> {
        self.installed
            .iter()
            .find(|record| record.installed_as == installed_as && record.kind == kind)
    }

    /// Find an installed record by its local `installed_as` name.
    pub fn find_by_installed_as(&self, installed_as: &str) -> Option<&InstalledRecord> {
        self.installed
            .iter()
            .find(|record| record.installed_as == installed_as)
    }

    /// Find an installed record by its source repository alias and upstream package name.
    pub fn find_by_source(&self, repo_alias: &str, name: &str) -> Option<&InstalledRecord> {
        self.installed
            .iter()
            .find(|record| record.repo_alias == repo_alias && record.name == name)
    }

    /// Insert or replace an installed record matching `(installed_as, kind)`, keeping
    /// `installed` sorted deterministically by `installed_as` (and then `kind`).
    pub fn upsert(&mut self, record: InstalledRecord) {
        if let Some(existing) = self
            .installed
            .iter_mut()
            .find(|r| r.installed_as == record.installed_as && r.kind == record.kind)
        {
            *existing = record;
        } else {
            self.installed.push(record);
        }

        self.installed.sort_by(|a, b| {
            a.installed_as
                .cmp(&b.installed_as)
                .then_with(|| kind_sort_key(a.kind).cmp(&kind_sort_key(b.kind)))
        });
    }

    /// Remove and return the installed record matching `(installed_as, kind)`, if present.
    pub fn remove(&mut self, installed_as: &str, kind: PackageKind) -> Option<InstalledRecord> {
        let idx = self
            .installed
            .iter()
            .position(|record| record.installed_as == installed_as && record.kind == kind)?;
        Some(self.installed.remove(idx))
    }

    /// Remove and return the installed record matching `installed_as`, if present.
    pub fn remove_record(&mut self, installed_as: &str) -> Option<InstalledRecord> {
        let idx = self
            .installed
            .iter()
            .position(|record| record.installed_as == installed_as)?;
        Some(self.installed.remove(idx))
    }

    /// Return all installed records whose `dependencies` contain `installed_as`.
    pub fn dependents_of(&self, installed_as: &str) -> Vec<&InstalledRecord> {
        self.installed
            .iter()
            .filter(|record| record.dependencies.iter().any(|dep| dep == installed_as))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::model::{CapabilityKind, ManagedKeyBinding};

    fn sample_record(
        name: &str,
        installed_as: &str,
        kind: PackageKind,
        repo_alias: &str,
        dependencies: Vec<&str>,
    ) -> InstalledRecord {
        InstalledRecord {
            name: name.to_string(),
            installed_as: installed_as.to_string(),
            kind,
            repo_alias: repo_alias.to_string(),
            repo_rel_path: PathBuf::from(name),
            commit_sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
            tracked_ref: Some("main".to_string()),
            explicit: true,
            dependencies: dependencies.into_iter().map(str::to_string).collect(),
            audited_capabilities: vec![CapabilityKind::Exec],
            files: vec![ManagedFile {
                relative_path: PathBuf::from("mods").join(installed_as).join("main.js"),
                sha256: sha256_bytes(b"console.log('hi');"),
            }],
            key_bindings: vec![ManagedKeyBinding {
                section: "global".to_string(),
                key: "ctrl-shift-p".to_string(),
                action: format!("{installed_as}.toggle"),
            }],
        }
    }

    #[test]
    fn load_missing_file_returns_default_lockfile() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("lock.toml");

        let lock = load(&path).expect("load default");
        assert_eq!(lock, Lockfile::default());
        assert_eq!(lock.version, 1);
        assert!(lock.installed.is_empty());
    }

    #[test]
    fn save_creates_parents_round_trips_and_overwrites_atomically() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("nested").join("shepherd").join("lock.toml");

        let mut lock = Lockfile::default();
        lock.upsert(sample_record(
            "pr-sidebar",
            "pr-sidebar",
            PackageKind::Mod,
            "acme",
            vec![],
        ));

        save(&path, &lock).expect("initial save");
        assert!(path.is_file());
        assert_eq!(load(&path).expect("load 1"), lock);

        lock.upsert(sample_record(
            "team-layout",
            "team-layout",
            PackageKind::Layout,
            "acme",
            vec!["pr-sidebar"],
        ));
        save(&path, &lock).expect("atomic overwrite");
        assert_eq!(load(&path).expect("load 2"), lock);

        // Verify no leftover temp files remain in the target directory.
        let parent = path.parent().expect("parent");
        let entries: Vec<_> = fs::read_dir(parent)
            .expect("read_dir")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0], "lock.toml");
    }

    #[test]
    fn sha256_bytes_and_file_match_known_test_vectors() {
        // Empty input SHA-256 vector
        assert_eq!(
            sha256_bytes(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        // "abc" SHA-256 vector
        assert_eq!(
            sha256_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let dir = TempDir::new().expect("tempdir");
        let file_path = dir.path().join("payload.bin");
        let large_payload: Vec<u8> = (0..50_000usize).map(|i| (i % 251) as u8).collect();
        fs::write(&file_path, &large_payload).expect("write payload");

        let file_hash = sha256_file(&file_path).expect("hash file");
        assert_eq!(file_hash.len(), 64);
        assert_eq!(file_hash, sha256_bytes(&large_payload));
        assert!(
            file_hash
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );
    }

    #[test]
    fn collect_managed_files_hashes_normalizes_sorts_and_skips_generated() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_home = dir.path();

        let mod_dir = herdr_home.join("mods").join("pr-sidebar");
        let layouts_dir = herdr_home.join("layouts");
        fs::create_dir_all(&mod_dir).expect("create mod dir");
        fs::create_dir_all(&layouts_dir).expect("create layouts dir");

        fs::write(mod_dir.join("main.js"), b"export default {};").expect("write main.js");
        fs::write(mod_dir.join("mod.json"), b"{\"name\":\"pr-sidebar\"}").expect("write mod.json");
        fs::write(mod_dir.join("jsconfig.json"), b"{}").expect("write jsconfig.json");
        fs::write(mod_dir.join("gpui-kit.d.ts"), b"declare module 'gpui-kit';")
            .expect("write gpui-kit.d.ts");
        fs::write(mod_dir.join("herdr.d.ts"), b"declare module 'herdr';")
            .expect("write herdr.d.ts");
        fs::write(mod_dir.join("extra.d.ts"), b"declare const x: number;")
            .expect("write extra.d.ts");
        fs::write(layouts_dir.join("dev.json"), b"{\"blocks\":[]}").expect("write dev.json");

        let rel_paths = vec![
            PathBuf::from("mods").join("pr-sidebar").join("mod.json"),
            PathBuf::from(".")
                .join("mods")
                .join("pr-sidebar")
                .join("main.js"),
            // Duplicate after normalization
            PathBuf::from("mods").join("pr-sidebar").join("main.js"),
            // Herdr-generated files to skip
            PathBuf::from("mods")
                .join("pr-sidebar")
                .join("jsconfig.json"),
            PathBuf::from("mods")
                .join("pr-sidebar")
                .join("gpui-kit.d.ts"),
            PathBuf::from("mods").join("pr-sidebar").join("herdr.d.ts"),
            PathBuf::from("mods").join("pr-sidebar").join("extra.d.ts"),
            PathBuf::from("layouts").join("dev.json"),
        ];

        let managed = collect_managed_files(herdr_home, &rel_paths).expect("collect files");
        assert_eq!(managed.len(), 3);

        assert_eq!(
            managed[0],
            ManagedFile {
                relative_path: PathBuf::from("layouts").join("dev.json"),
                sha256: sha256_bytes(b"{\"blocks\":[]}"),
            }
        );
        assert_eq!(
            managed[1],
            ManagedFile {
                relative_path: PathBuf::from("mods").join("pr-sidebar").join("main.js"),
                sha256: sha256_bytes(b"export default {};"),
            }
        );
        assert_eq!(
            managed[2],
            ManagedFile {
                relative_path: PathBuf::from("mods").join("pr-sidebar").join("mod.json"),
                sha256: sha256_bytes(b"{\"name\":\"pr-sidebar\"}"),
            }
        );
    }

    #[test]
    fn collect_managed_files_rejects_absolute_parent_traversal_and_empty_paths() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_home = dir.path();

        let absolute = dir.path().join("layouts").join("dev.json");
        assert!(matches!(
            collect_managed_files(herdr_home, &[absolute]),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        let parent_traversal = PathBuf::from("..").join("secret.txt");
        assert!(matches!(
            collect_managed_files(herdr_home, &[parent_traversal]),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        let nested_traversal = PathBuf::from("mods")
            .join("..")
            .join("..")
            .join("secret.txt");
        assert!(matches!(
            collect_managed_files(herdr_home, &[nested_traversal]),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        // Even if the filename is a Herdr-generated file, traversal must still be rejected.
        let generated_traversal = PathBuf::from("..").join("jsconfig.json");
        assert!(matches!(
            collect_managed_files(herdr_home, &[generated_traversal]),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        assert!(matches!(
            collect_managed_files(herdr_home, &[PathBuf::from("")]),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        assert!(matches!(
            collect_managed_files(herdr_home, &[PathBuf::from(".")]),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        // Directory path instead of regular file must be rejected
        let sub_dir = herdr_home.join("mods").join("some-dir");
        fs::create_dir_all(&sub_dir).expect("create sub dir");
        assert!(matches!(
            collect_managed_files(herdr_home, &[PathBuf::from("mods").join("some-dir")]),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        // Missing file returns an I/O error
        assert!(matches!(
            collect_managed_files(herdr_home, &[PathBuf::from("mods").join("missing.js")]),
            Err(ShepherdError::Io(_))
        ));

        // Empty slice and generated-only slice return empty vec cleanly
        assert!(
            collect_managed_files(herdr_home, &[])
                .expect("empty slice")
                .is_empty()
        );
        assert!(
            collect_managed_files(
                herdr_home,
                &[PathBuf::from("mods").join("some-dir").join("jsconfig.json")]
            )
            .expect("generated only")
            .is_empty()
        );
    }

    #[cfg(unix)]
    #[test]
    fn collect_managed_files_rejects_symlink_escaping_herdr_home() {
        use std::os::unix::fs::symlink;

        let outer = TempDir::new().expect("outer tempdir");
        let herdr_home = outer.path().join("herdr-home");
        let mods_dir = herdr_home.join("mods").join("evil");
        fs::create_dir_all(&mods_dir).expect("create mods dir");

        let outside_file = outer.path().join("outside-secret.txt");
        fs::write(&outside_file, b"secret").expect("write outside file");

        symlink(&outside_file, mods_dir.join("main.js")).expect("create escaping symlink");

        let rel = PathBuf::from("mods").join("evil").join("main.js");
        let err = collect_managed_files(&herdr_home, &[rel]).expect_err("must reject escape");
        assert!(matches!(err, ShepherdError::ValidationFailed { .. }));
    }

    #[test]
    fn lockfile_lookup_upsert_remove_and_dependents_work_deterministically() {
        let mut lock = Lockfile::default();

        lock.upsert(sample_record(
            "zeta",
            "zeta",
            PackageKind::Layout,
            "acme",
            vec!["shared-mod"],
        ));
        lock.upsert(sample_record(
            "shared-mod",
            "shared-mod",
            PackageKind::Mod,
            "acme",
            vec![],
        ));
        lock.upsert(sample_record(
            "alpha",
            "alpha-custom",
            PackageKind::Layout,
            "acme",
            vec!["shared-mod", "other-mod"],
        ));

        // Upsert keeps records sorted by installed_as
        let names: Vec<&str> = lock
            .installed
            .iter()
            .map(|r| r.installed_as.as_str())
            .collect();
        assert_eq!(names, vec!["alpha-custom", "shared-mod", "zeta"]);

        // Lookups
        assert_eq!(
            lock.find_by_installed_as("alpha-custom")
                .map(|r| r.name.as_str()),
            Some("alpha")
        );
        assert_eq!(
            lock.find_by_source("acme", "alpha")
                .map(|r| r.installed_as.as_str()),
            Some("alpha-custom")
        );
        assert!(lock.find_by_source("other-repo", "alpha").is_none());

        // Dependents ref-counting
        let deps: Vec<&str> = lock
            .dependents_of("shared-mod")
            .into_iter()
            .map(|r| r.installed_as.as_str())
            .collect();
        assert_eq!(deps, vec!["alpha-custom", "zeta"]);
        assert!(lock.dependents_of("zeta").is_empty());

        // Upsert replaces existing (installed_as, kind) in place
        let mut updated = sample_record(
            "alpha",
            "alpha-custom",
            PackageKind::Layout,
            "acme",
            vec!["other-mod"],
        );
        updated.commit_sha = "ffffffffffffffffffffffffffffffffffffffff".to_string();
        lock.upsert(updated);
        assert_eq!(lock.installed.len(), 3);
        assert_eq!(
            lock.find_by_installed_as("alpha-custom")
                .expect("updated record")
                .commit_sha,
            "ffffffffffffffffffffffffffffffffffffffff"
        );
        // After removing shared-mod from alpha-custom's deps, only zeta depends on it
        let deps_after: Vec<&str> = lock
            .dependents_of("shared-mod")
            .into_iter()
            .map(|r| r.installed_as.as_str())
            .collect();
        assert_eq!(deps_after, vec!["zeta"]);

        // Upsert with same installed_as but different kind keeps both entries,
        // and kind-aware find/remove operate on each independently.
        lock.upsert(sample_record(
            "zeta",
            "zeta",
            PackageKind::Mod,
            "acme",
            vec![],
        ));
        assert_eq!(lock.installed.len(), 4);
        assert_eq!(
            lock.find("zeta", PackageKind::Layout).map(|r| r.kind),
            Some(PackageKind::Layout)
        );
        assert_eq!(
            lock.find("zeta", PackageKind::Mod).map(|r| r.kind),
            Some(PackageKind::Mod)
        );

        let removed_mod = lock
            .remove("zeta", PackageKind::Mod)
            .expect("removed zeta mod");
        assert_eq!(removed_mod.kind, PackageKind::Mod);
        assert!(lock.find("zeta", PackageKind::Mod).is_none());
        assert!(lock.find("zeta", PackageKind::Layout).is_some());
        assert!(lock.remove("zeta", PackageKind::Mod).is_none());

        // Remove record
        let removed = lock.remove_record("alpha-custom").expect("removed");
        assert_eq!(removed.installed_as, "alpha-custom");
        assert!(lock.find_by_installed_as("alpha-custom").is_none());
        assert!(lock.remove_record("nonexistent").is_none());
    }
}
