//! Self-cleaning scratch directories for ad-hoc clones and `herdr-app check` staging.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::Result;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A uniquely named directory under the OS temp dir that is removed (best effort) on drop.
#[derive(Debug)]
pub struct ScratchDir {
    path: PathBuf,
}

impl ScratchDir {
    /// Create a new, empty scratch directory named `shepherd-<label>-<unique>`.
    pub fn new(label: &str) -> Result<Self> {
        let base = std::env::temp_dir();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        loop {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = base.join(format!(
                "shepherd-{label}-{}-{nanos}-{n}",
                std::process::id()
            ));
            match fs::create_dir(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err.into()),
            }
        }
    }

    /// Path of the scratch directory.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Recursively copy regular files and directories from `src` into `dst`.
///
/// Symlinks are skipped (never followed); discovery already reports them as errors.
pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_dir_is_unique_and_removed_on_drop() {
        let a = ScratchDir::new("test").expect("scratch a");
        let b = ScratchDir::new("test").expect("scratch b");
        assert_ne!(a.path(), b.path());
        assert!(a.path().is_dir());
        let kept = a.path().to_path_buf();
        fs::write(kept.join("file.txt"), "x").expect("write");
        drop(a);
        assert!(!kept.exists());
    }

    #[test]
    fn copy_dir_recursive_copies_nested_files() {
        let src = ScratchDir::new("copy-src").expect("src");
        let dst = ScratchDir::new("copy-dst").expect("dst");
        fs::create_dir_all(src.path().join("nested")).expect("mkdir");
        fs::write(src.path().join("main.js"), "export default {}").expect("write");
        fs::write(src.path().join("nested").join("a.json"), "{}").expect("write");

        let target = dst.path().join("mod");
        copy_dir_recursive(src.path(), &target).expect("copy");
        assert!(target.join("main.js").is_file());
        assert!(target.join("nested").join("a.json").is_file());
    }
}
