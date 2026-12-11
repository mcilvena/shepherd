//! Pre-install staging, `herdr-app check` validation, atomic-with-rollback commit,
//! and layout activation.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static STAGING_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

use serde_json::Value;

use crate::commands::repo_init::validate_package_name;
use crate::commands::scratch::ScratchDir;
use crate::error::{Result, ShepherdError};
use crate::herdr;
use crate::model::DiscoveredPackage;
use crate::rewrite::{self, RenamePlan};

/// A package staged into a self-cleaning temporary directory ready for validation and commit.
///
/// The temporary directory is automatically removed when `StagedInstall` is dropped.
#[derive(Debug)]
pub struct StagedInstall {
    staging_dir: ScratchDir,
    /// Relative path to the staged layout JSON (e.g. `layouts/<name>.json`), if any.
    pub layout_rel_path: Option<PathBuf>,
    /// Relative paths to staged mod directories (e.g. `mods/<name>`).
    pub mod_rel_dirs: Vec<PathBuf>,
    /// All staged file paths relative to `herdr_home`.
    pub staged_files: Vec<PathBuf>,
}

impl StagedInstall {
    /// Root path of the temporary staging directory.
    pub fn root(&self) -> &Path {
        self.staging_dir.path()
    }
}

/// Stage a discovered package into a temporary directory, applying `rename_plan` and
/// `external_mod_renames` to layout JSON, `mod.json`, and `.js`/`.mjs` files.
///
/// Rejects symlinks and path traversal, and skips Herdr-generated support files
/// (`jsconfig.json`, `*.d.ts`).
pub fn stage_package(
    repo_root: &Path,
    pkg: &DiscoveredPackage,
    rename_plan: &RenamePlan,
    external_mod_renames: &BTreeMap<String, String>,
) -> Result<StagedInstall> {
    let mut combined_mod_renames = external_mod_renames.clone();
    for (old, new) in &rename_plan.mod_renames {
        combined_mod_renames.insert(old.clone(), new.clone());
    }

    let staging_dir = ScratchDir::new("stage")?;
    let mut layout_rel_path: Option<PathBuf> = None;
    let mut mod_rel_dirs: Vec<PathBuf> = Vec::new();
    let mut staged_files: Vec<PathBuf> = Vec::new();

    if let Some(layout_rel) = &pkg.layout_file {
        ensure_safe_rel_path(layout_rel, &pkg.name)?;
        ensure_no_symlinks_in_path(repo_root, layout_rel, &pkg.name)?;

        let src_layout = repo_root.join(layout_rel);
        let meta = fs::symlink_metadata(&src_layout)?;
        if meta.file_type().is_symlink() {
            return Err(ShepherdError::ValidationFailed {
                target: pkg.name.clone(),
                details: format!(
                    "symlinks are not allowed in package: {}",
                    layout_rel.display()
                ),
            });
        }
        if !meta.is_file() {
            return Err(ShepherdError::ValidationFailed {
                target: pkg.name.clone(),
                details: format!(
                    "layout path is not a regular file: {}",
                    layout_rel.display()
                ),
            });
        }

        let orig_layout = layout_rel
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| ShepherdError::ValidationFailed {
                target: pkg.name.clone(),
                details: format!("invalid layout filename: {}", layout_rel.display()),
            })?;
        validate_package_name(orig_layout)?;

        let target_layout = rename_plan.target_layout_name(orig_layout);
        validate_package_name(target_layout)?;

        let raw = fs::read_to_string(&src_layout)?;
        let parsed: Value = serde_json::from_str(&raw)?;
        if !parsed.is_object() {
            return Err(ShepherdError::ValidationFailed {
                target: pkg.name.clone(),
                details: format!(
                    "layout JSON root must be an object: {}",
                    layout_rel.display()
                ),
            });
        }

        let rewritten = rewrite::rewrite_layout_json(&parsed, &combined_mod_renames);
        let dest_rel = PathBuf::from("layouts").join(format!("{target_layout}.json"));
        let dest_full = staging_dir.path().join(&dest_rel);
        if let Some(parent) = dest_full.parent() {
            fs::create_dir_all(parent)?;
        }
        if rewritten != parsed {
            let mut formatted = serde_json::to_string_pretty(&rewritten)?;
            formatted.push('\n');
            fs::write(&dest_full, formatted)?;
        } else {
            fs::write(&dest_full, raw)?;
        }

        layout_rel_path = Some(dest_rel.clone());
        staged_files.push(dest_rel);
    }

    let mut seen_target_mods = BTreeSet::new();
    for mod_rel in &pkg.mod_dirs {
        ensure_safe_rel_path(mod_rel, &pkg.name)?;
        ensure_no_symlinks_in_path(repo_root, mod_rel, &pkg.name)?;

        let orig_mod = mod_rel
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| ShepherdError::ValidationFailed {
                target: pkg.name.clone(),
                details: format!("invalid mod directory path: {}", mod_rel.display()),
            })?;
        validate_package_name(orig_mod)?;

        let target_mod = rename_plan.target_mod_name(orig_mod);
        validate_package_name(target_mod)?;

        if !seen_target_mods.insert(target_mod.to_string()) {
            return Err(ShepherdError::Collision {
                kind: "mod".to_string(),
                name: target_mod.to_string(),
            });
        }

        let src_mod_dir = repo_root.join(mod_rel);
        let meta = fs::symlink_metadata(&src_mod_dir)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(ShepherdError::ValidationFailed {
                target: pkg.name.clone(),
                details: format!(
                    "mod path must be a real directory (no symlinks): {}",
                    mod_rel.display()
                ),
            });
        }

        let dest_mod_rel = PathBuf::from("mods").join(target_mod);
        let dest_mod_dir = staging_dir.path().join(&dest_mod_rel);
        fs::create_dir_all(&dest_mod_dir)?;

        stage_mod_dir_recursive(
            &src_mod_dir,
            &dest_mod_dir,
            &dest_mod_rel,
            Path::new(""),
            &pkg.name,
            orig_mod,
            target_mod,
            &combined_mod_renames,
            &mut staged_files,
        )?;

        mod_rel_dirs.push(dest_mod_rel);
    }

    mod_rel_dirs.sort();
    staged_files.sort();

    Ok(StagedInstall {
        staging_dir,
        layout_rel_path,
        mod_rel_dirs,
        staged_files,
    })
}

#[allow(clippy::too_many_arguments)]
fn stage_mod_dir_recursive(
    src_dir: &Path,
    dst_dir: &Path,
    dest_mod_rel: &Path,
    rel_inside_mod: &Path,
    pkg_name: &str,
    orig_mod: &str,
    target_mod: &str,
    combined_mod_renames: &BTreeMap<String, String>,
    staged_files: &mut Vec<PathBuf>,
) -> Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(src_dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((name, entry.path(), file_type));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, src_path, file_type) in entries {
        let entry_inside = if rel_inside_mod.as_os_str().is_empty() {
            PathBuf::from(&name)
        } else {
            rel_inside_mod.join(&name)
        };
        let entry_rel = dest_mod_rel.join(&entry_inside);

        if file_type.is_symlink() {
            return Err(ShepherdError::ValidationFailed {
                target: pkg_name.to_string(),
                details: format!(
                    "symlinks are not allowed in package: {}",
                    entry_rel.display()
                ),
            });
        }

        if file_type.is_dir() {
            let sub_dst = dst_dir.join(&name);
            fs::create_dir_all(&sub_dst)?;
            stage_mod_dir_recursive(
                &src_path,
                &sub_dst,
                dest_mod_rel,
                &entry_inside,
                pkg_name,
                orig_mod,
                target_mod,
                combined_mod_renames,
                staged_files,
            )?;
            continue;
        }

        if !file_type.is_file() {
            continue;
        }

        if herdr::is_herdr_generated_file(&name) {
            continue;
        }

        let dst_file = dst_dir.join(&name);

        if entry_inside == Path::new("mod.json") {
            let raw = fs::read_to_string(&src_path)?;
            let parsed: Value = serde_json::from_str(&raw)?;
            if !parsed.is_object() {
                return Err(ShepherdError::ValidationFailed {
                    target: pkg_name.to_string(),
                    details: format!("mod.json root must be an object: {}", entry_rel.display()),
                });
            }
            let rewritten = rewrite::rewrite_mod_json(&parsed, orig_mod, target_mod);
            if rewritten != parsed {
                let mut formatted = serde_json::to_string_pretty(&rewritten)?;
                formatted.push('\n');
                fs::write(&dst_file, formatted)?;
            } else {
                fs::write(&dst_file, raw)?;
            }
        } else if is_rewritable_js_file(&name) && !combined_mod_renames.is_empty() {
            let bytes = fs::read(&src_path)?;
            match String::from_utf8(bytes) {
                Ok(text) => {
                    let rewritten = rewrite::rewrite_mod_js(&text, combined_mod_renames);
                    fs::write(&dst_file, rewritten)?;
                }
                Err(_) => {
                    fs::copy(&src_path, &dst_file)?;
                }
            }
        } else {
            fs::copy(&src_path, &dst_file)?;
        }

        staged_files.push(entry_rel);
    }

    Ok(())
}

/// Validate every staged mod directory by running `herdr-app check <stage>/<mod_rel_dir>`.
pub fn check_staged_mods(staged: &StagedInstall) -> Result<()> {
    check_staged_mods_with_bin(staged, OsStr::new("herdr-app"))
}

fn check_staged_mods_with_bin(staged: &StagedInstall, herdr_bin: &OsStr) -> Result<()> {
    for mod_rel_dir in &staged.mod_rel_dirs {
        let staged_mod_path = staged.root().join(mod_rel_dir);
        let output = Command::new(herdr_bin)
            .arg("check")
            .arg(&staged_mod_path)
            .output()
            .map_err(|err| {
                if err.kind() == ErrorKind::NotFound {
                    ShepherdError::ToolUnavailable {
                        tool: "herdr-app",
                        hint: "install herdr-app or pass --skip-check",
                    }
                } else {
                    ShepherdError::Io(err)
                }
            })?;

        if !output.status.success() {
            let combined = format_command_output(&output.stdout, &output.stderr);
            let details =
                rewrite_staged_paths(&combined, staged.root(), &staged_mod_path, mod_rel_dir);
            let details = if details.is_empty() {
                format!("herdr-app check exited with {}", output.status)
            } else {
                details
            };
            return Err(ShepherdError::ValidationFailed {
                target: mod_rel_dir.display().to_string(),
                details,
            });
        }
    }

    Ok(())
}

/// Copy staged files into `herdr_home` after re-checking for local collisions.
///
/// If any copy fails midway, every file and directory created during this call is removed
/// before returning the error. Returns the sorted list of installed relative paths.
pub fn commit_staged(staged: &StagedInstall, herdr_home: &Path) -> Result<Vec<PathBuf>> {
    // 1. Validate every relative path before touching `herdr_home`.
    if let Some(layout_rel) = &staged.layout_rel_path {
        ensure_safe_rel_path(layout_rel, "staged layout")?;
    }
    for mod_rel in &staged.mod_rel_dirs {
        ensure_safe_rel_path(mod_rel, "staged mod")?;
    }
    for rel_file in &staged.staged_files {
        ensure_safe_rel_path(rel_file, "staged file")?;
    }

    // 2. Defense-in-depth collision re-check against TOCTOU races.
    if let Some(layout_rel) = &staged.layout_rel_path
        && fs::symlink_metadata(herdr_home.join(layout_rel)).is_ok()
    {
        let name = layout_rel
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("layout")
            .to_string();
        return Err(ShepherdError::Collision {
            kind: "layout".to_string(),
            name,
        });
    }

    for mod_rel in &staged.mod_rel_dirs {
        if fs::symlink_metadata(herdr_home.join(mod_rel)).is_ok() {
            let name = mod_rel
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("mod")
                .to_string();
            return Err(ShepherdError::Collision {
                kind: "mod".to_string(),
                name,
            });
        }
    }

    for rel_file in &staged.staged_files {
        if fs::symlink_metadata(herdr_home.join(rel_file)).is_ok() {
            return Err(collision_for_rel_path(rel_file));
        }
    }

    // 3. Copy files atomically (`create_new`), tracking everything created for rollback.
    let mut created_files: Vec<PathBuf> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let mut installed: Vec<PathBuf> = Vec::new();

    let copy_result: Result<()> = (|| {
        for rel_file in &staged.staged_files {
            if let Some(file_name) = rel_file.file_name().and_then(|n| n.to_str())
                && herdr::is_herdr_generated_file(file_name)
            {
                continue;
            }

            let src = staged.root().join(rel_file);
            let dst = herdr_home.join(rel_file);

            if let Some(parent) = dst.parent() {
                ensure_dir_tracked(herdr_home, parent, &mut created_dirs)?;
            }

            let mut src_file = fs::File::open(&src)?;
            let src_meta = src_file.metadata()?;

            let mut dst_file = match OpenOptions::new().write(true).create_new(true).open(&dst) {
                Ok(f) => f,
                Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                    return Err(collision_for_rel_path(rel_file));
                }
                Err(err) => return Err(ShepherdError::Io(err)),
            };
            // Record immediately so a partial write failure still cleans up this file.
            created_files.push(dst.clone());

            io::copy(&mut src_file, &mut dst_file)?;
            dst_file.sync_data()?;
            drop(dst_file);

            // Preserve permissions (e.g. executable bit on helper scripts).
            let _ = fs::set_permissions(&dst, src_meta.permissions());

            installed.push(rel_file.clone());
        }
        Ok(())
    })();

    if let Err(err) = copy_result {
        rollback_created(&created_files, &created_dirs);
        return Err(err);
    }

    installed.sort();
    Ok(installed)
}

/// Commit staged files for an in-place package update into `herdr_home`.
///
/// Any path in `owned_rel_paths` may be overwritten atomically (via sibling temp file + rename),
/// while any collision against an existing path NOT in `owned_rel_paths` fails with
/// [`ShepherdError::Collision`] before mutating disk. Returns the sorted list of installed
/// relative paths.
pub fn commit_staged_update(
    staged: &StagedInstall,
    herdr_home: &Path,
    owned_rel_paths: &BTreeSet<PathBuf>,
) -> Result<Vec<PathBuf>> {
    // 1. Validate all staged and owned relative paths before touching `herdr_home`.
    if let Some(layout_rel) = &staged.layout_rel_path {
        ensure_safe_rel_path(layout_rel, "staged layout")?;
    }
    for mod_rel in &staged.mod_rel_dirs {
        ensure_safe_rel_path(mod_rel, "staged mod")?;
    }
    for rel_file in &staged.staged_files {
        ensure_safe_rel_path(rel_file, "staged file")?;
    }

    let mut normalized_owned = BTreeSet::new();
    for owned in owned_rel_paths {
        ensure_safe_rel_path(owned, "owned file")?;
        normalized_owned.insert(normalize_rel_path(owned));
    }

    // 2. Check for collisions against any existing path not owned by this package.
    if let Some(layout_rel) = &staged.layout_rel_path {
        let norm_layout = normalize_rel_path(layout_rel);
        if fs::symlink_metadata(herdr_home.join(&norm_layout)).is_ok()
            && !normalized_owned.contains(&norm_layout)
        {
            let name = norm_layout
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("layout")
                .to_string();
            return Err(ShepherdError::Collision {
                kind: "layout".to_string(),
                name,
            });
        }
    }

    for mod_rel in &staged.mod_rel_dirs {
        let norm_mod = normalize_rel_path(mod_rel);
        let is_owned_mod_dir = normalized_owned.iter().any(|p| p.starts_with(&norm_mod));
        if fs::symlink_metadata(herdr_home.join(&norm_mod)).is_ok() && !is_owned_mod_dir {
            let name = norm_mod
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("mod")
                .to_string();
            return Err(ShepherdError::Collision {
                kind: "mod".to_string(),
                name,
            });
        }
    }

    for rel_file in &staged.staged_files {
        if let Some(file_name) = rel_file.file_name().and_then(|n| n.to_str())
            && herdr::is_herdr_generated_file(file_name)
        {
            continue;
        }
        let norm_file = normalize_rel_path(rel_file);
        let dst = herdr_home.join(&norm_file);

        // Ensure ancestor directories are real directories (never symlinks or regular files).
        if let Some(parent) = norm_file.parent() {
            let mut cur = herdr_home.to_path_buf();
            for comp in parent.components() {
                if let Component::Normal(part) = comp {
                    cur.push(part);
                    if let Ok(meta) = fs::symlink_metadata(&cur)
                        && (meta.file_type().is_symlink() || !meta.is_dir())
                    {
                        return Err(ShepherdError::ValidationFailed {
                            target: norm_file.display().to_string(),
                            details: format!(
                                "ancestor path is not a real directory: {}",
                                cur.display()
                            ),
                        });
                    }
                }
            }
        }

        if let Ok(meta) = fs::symlink_metadata(&dst) {
            if !normalized_owned.contains(&norm_file) {
                return Err(collision_for_rel_path(&norm_file));
            }
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(ShepherdError::ValidationFailed {
                    target: norm_file.display().to_string(),
                    details: format!("owned target is not a regular file: {}", dst.display()),
                });
            }
        }
    }

    // 3. Write staged files: atomically overwrite owned files, create_new for new files.
    let mut created_files: Vec<PathBuf> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();
    let mut installed: Vec<PathBuf> = Vec::new();

    let copy_result: Result<()> = (|| {
        for rel_file in &staged.staged_files {
            if let Some(file_name) = rel_file.file_name().and_then(|n| n.to_str())
                && herdr::is_herdr_generated_file(file_name)
            {
                continue;
            }

            let norm_file = normalize_rel_path(rel_file);
            let src = staged.root().join(rel_file);
            let dst = herdr_home.join(&norm_file);

            if let Some(parent) = dst.parent() {
                ensure_dir_tracked(herdr_home, parent, &mut created_dirs)?;
            }

            if normalized_owned.contains(&norm_file) && fs::symlink_metadata(&dst).is_ok() {
                atomic_overwrite_file(&src, &dst)?;
            } else {
                let mut src_file = fs::File::open(&src)?;
                let src_meta = src_file.metadata()?;

                let mut dst_file = match OpenOptions::new().write(true).create_new(true).open(&dst)
                {
                    Ok(f) => f,
                    Err(err) if err.kind() == ErrorKind::AlreadyExists => {
                        return Err(collision_for_rel_path(&norm_file));
                    }
                    Err(err) => return Err(ShepherdError::Io(err)),
                };
                created_files.push(dst.clone());

                io::copy(&mut src_file, &mut dst_file)?;
                dst_file.sync_data()?;
                drop(dst_file);

                let _ = fs::set_permissions(&dst, src_meta.permissions());
            }

            installed.push(norm_file);
        }
        Ok(())
    })();

    if let Err(err) = copy_result {
        rollback_created(&created_files, &created_dirs);
        return Err(err);
    }

    installed.sort();
    Ok(installed)
}

fn normalize_rel_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        if let Component::Normal(part) = comp {
            out.push(part);
        }
    }
    out
}

fn atomic_overwrite_file(src: &Path, dst: &Path) -> Result<()> {
    let file_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("shepherd");
    let seq = STAGING_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = dst.with_file_name(format!("{file_name}.tmp.{}.{seq}", std::process::id()));

    let res = (|| -> Result<()> {
        let mut src_file = fs::File::open(src)?;
        let src_meta = src_file.metadata()?;
        let mut dst_file = fs::File::create(&tmp_path)?;
        io::copy(&mut src_file, &mut dst_file)?;
        dst_file.sync_data()?;
        drop(dst_file);
        let _ = fs::set_permissions(&tmp_path, src_meta.permissions());

        #[cfg(windows)]
        if dst.exists() {
            let _ = fs::remove_file(dst);
        }

        fs::rename(&tmp_path, dst)?;
        Ok(())
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    res
}

/// Activate an installed Herdr layout via `herdr-app do layout.switch --name <layout_name>`.
pub fn activate_layout(herdr_home: &Path, layout_name: &str) -> Result<()> {
    activate_layout_with_bin(herdr_home, layout_name, OsStr::new("herdr-app"))
}

fn activate_layout_with_bin(herdr_home: &Path, layout_name: &str, herdr_bin: &OsStr) -> Result<()> {
    validate_package_name(layout_name)?;

    let output = Command::new(herdr_bin)
        .args(["do", "layout.switch", "--name", layout_name])
        .env("HERDR_APP_HOME", herdr_home)
        .output()
        .map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                ShepherdError::ToolUnavailable {
                    tool: "herdr-app",
                    hint: "install herdr-app to activate layouts (or omit --activate)",
                }
            } else {
                ShepherdError::Io(err)
            }
        })?;

    if !output.status.success() {
        let details = format_command_output(&output.stdout, &output.stderr);
        let details = if details.is_empty() {
            format!("herdr-app do layout.switch exited with {}", output.status)
        } else {
            details
        };
        return Err(ShepherdError::ValidationFailed {
            target: format!("layout:{layout_name}"),
            details,
        });
    }

    Ok(())
}

fn ensure_safe_rel_path(path: &Path, context: &str) -> Result<()> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(ShepherdError::ValidationFailed {
            target: context.to_string(),
            details: format!("path must be non-empty and relative: {}", path.display()),
        });
    }
    for comp in path.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ShepherdError::ValidationFailed {
                    target: context.to_string(),
                    details: format!("unsafe relative path: {}", path.display()),
                });
            }
        }
    }
    Ok(())
}

fn ensure_no_symlinks_in_path(base: &Path, rel: &Path, pkg_name: &str) -> Result<()> {
    let mut cur = base.to_path_buf();
    let mut cur_rel = PathBuf::new();
    for comp in rel.components() {
        if let Component::Normal(part) = comp {
            cur.push(part);
            cur_rel.push(part);
            if let Ok(meta) = fs::symlink_metadata(&cur)
                && meta.file_type().is_symlink()
            {
                return Err(ShepherdError::ValidationFailed {
                    target: pkg_name.to_string(),
                    details: format!("symlinks are not allowed in package: {}", cur_rel.display()),
                });
            }
        }
    }
    Ok(())
}

fn is_rewritable_js_file(file_name: &str) -> bool {
    Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("js")
                || ext.eq_ignore_ascii_case("mjs")
                || ext.eq_ignore_ascii_case("cjs")
        })
}

fn ensure_dir_tracked(
    herdr_home: &Path,
    target_dir: &Path,
    created_dirs: &mut Vec<PathBuf>,
) -> io::Result<()> {
    if !herdr_home.exists() {
        fs::create_dir_all(herdr_home)?;
        created_dirs.push(herdr_home.to_path_buf());
    }
    let rel = target_dir.strip_prefix(herdr_home).unwrap_or(target_dir);
    let mut cur = herdr_home.to_path_buf();
    for comp in rel.components() {
        if let Component::Normal(part) = comp {
            cur.push(part);
            if !cur.exists() {
                fs::create_dir(&cur)?;
                created_dirs.push(cur.clone());
            }
        }
    }
    Ok(())
}

fn rollback_created(created_files: &[PathBuf], created_dirs: &[PathBuf]) {
    for file in created_files.iter().rev() {
        let _ = fs::remove_file(file);
    }
    for dir in created_dirs.iter().rev() {
        let _ = fs::remove_dir(dir);
    }
}

fn collision_for_rel_path(rel_file: &Path) -> ShepherdError {
    let mut comps = rel_file.components();
    let first = comps.next().and_then(|c| c.as_os_str().to_str());
    let second = comps.next().and_then(|c| c.as_os_str().to_str());
    match (first, second) {
        (Some("layouts"), Some(file)) => ShepherdError::Collision {
            kind: "layout".to_string(),
            name: Path::new(file)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(file)
                .to_string(),
        },
        (Some("mods"), Some(mod_name)) => ShepherdError::Collision {
            kind: "mod".to_string(),
            name: mod_name.to_string(),
        },
        _ => ShepherdError::Collision {
            kind: "file".to_string(),
            name: rel_file.display().to_string(),
        },
    }
}

fn format_command_output(stdout: &[u8], stderr: &[u8]) -> String {
    let mut combined = String::from_utf8_lossy(stdout).trim().to_string();
    let stderr_str = String::from_utf8_lossy(stderr).trim().to_string();
    if !stderr_str.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&stderr_str);
    }
    combined
}

fn rewrite_staged_paths(
    output: &str,
    stage_root: &Path,
    staged_mod_path: &Path,
    mod_rel_dir: &Path,
) -> String {
    let staged_mod_str = staged_mod_path.to_string_lossy();
    let rel_str = mod_rel_dir.display().to_string();
    let stage_root_str = stage_root.to_string_lossy();
    let stage_root_with_sep = format!("{stage_root_str}{}", std::path::MAIN_SEPARATOR);

    output
        .replace(staged_mod_str.as_ref(), &rel_str)
        .replace(&stage_root_with_sep, "")
        .replace(stage_root_str.as_ref(), "")
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::model::PackageKind;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let mut full = root.to_path_buf();
        for part in rel.split('/') {
            full.push(part);
        }
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write fixture");
    }

    fn sample_layout_pkg() -> DiscoveredPackage {
        DiscoveredPackage {
            name: "acme".to_string(),
            kind: PackageKind::Layout,
            repo_rel_path: PathBuf::from("."),
            layout_file: Some(PathBuf::from("layouts").join("acme.json")),
            mod_dirs: vec![PathBuf::from("mods").join("acme")],
            keys_file: None,
            recipe_file: None,
            preview_file: None,
        }
    }

    #[test]
    fn stage_package_rewrites_layout_mod_json_js_skips_generated_and_cleans_up_on_drop() {
        let repo = TempDir::new().expect("repo tempdir");
        write_file(
            repo.path(),
            "layouts/acme.json",
            r#"{
                "id": "root",
                "type": "row",
                "link_handlers": ["ext-links"],
                "children": [
                    { "id": "p", "type": "block", "content": { "mod": "acme" } }
                ]
            }"#,
        );
        write_file(
            repo.path(),
            "mods/acme/mod.json",
            r#"{
                "place": "none",
                "palette": [
                    { "label": "Toggle", "command": "acme.toggle" },
                    { "label": "Open", "command": "mod.open", "args": { "name": "acme" } }
                ]
            }"#,
        );
        write_file(
            repo.path(),
            "mods/acme/main.js",
            r#"export function go() { image("mods/acme/icon.svg"); run("acme.toggle"); run("ext-links.open"); }"#,
        );
        write_file(repo.path(), "mods/acme/icon.svg", "<svg/>");
        // Herdr-generated files must be skipped during staging.
        write_file(repo.path(), "mods/acme/jsconfig.json", "{}");
        write_file(repo.path(), "mods/acme/herdr.d.ts", "declare const x: any;");
        write_file(
            repo.path(),
            "mods/acme/custom.d.ts",
            "declare const y: any;",
        );

        let rename_plan = RenamePlan {
            layout_rename: Some(("acme".to_string(), "my-acme".to_string())),
            mod_renames: BTreeMap::from([("acme".to_string(), "my-acme".to_string())]),
        };
        let external_renames =
            BTreeMap::from([("ext-links".to_string(), "my-ext-links".to_string())]);

        let staged = stage_package(
            repo.path(),
            &sample_layout_pkg(),
            &rename_plan,
            &external_renames,
        )
        .expect("stage package");

        let stage_root = staged.root().to_path_buf();
        assert!(stage_root.is_dir());
        assert_eq!(
            staged.layout_rel_path,
            Some(PathBuf::from("layouts").join("my-acme.json"))
        );
        assert_eq!(
            staged.mod_rel_dirs,
            vec![PathBuf::from("mods").join("my-acme")]
        );

        // Generated files excluded
        assert!(
            !stage_root
                .join("mods")
                .join("my-acme")
                .join("jsconfig.json")
                .exists()
        );
        assert!(
            !stage_root
                .join("mods")
                .join("my-acme")
                .join("herdr.d.ts")
                .exists()
        );
        assert!(
            !stage_root
                .join("mods")
                .join("my-acme")
                .join("custom.d.ts")
                .exists()
        );

        // Layout JSON rewritten with both bundled & external mod renames
        let layout_val: Value = serde_json::from_str(
            &fs::read_to_string(stage_root.join("layouts").join("my-acme.json"))
                .expect("read staged layout"),
        )
        .expect("parse staged layout");
        assert_eq!(layout_val["children"][0]["content"]["mod"], "my-acme");
        assert_eq!(layout_val["link_handlers"][0], "my-ext-links");

        // mod.json rewritten
        let mod_val: Value = serde_json::from_str(
            &fs::read_to_string(stage_root.join("mods").join("my-acme").join("mod.json"))
                .expect("read staged mod.json"),
        )
        .expect("parse staged mod.json");
        assert_eq!(mod_val["palette"][0]["command"], "my-acme.toggle");
        assert_eq!(mod_val["palette"][1]["args"]["name"], "my-acme");

        // main.js rewritten
        let js = fs::read_to_string(stage_root.join("mods").join("my-acme").join("main.js"))
            .expect("read staged main.js");
        assert!(js.contains(r#"image("mods/my-acme/icon.svg")"#));
        assert!(js.contains(r#"run("my-acme.toggle")"#));
        assert!(js.contains(r#"run("my-ext-links.open")"#));

        // Dropping StagedInstall cleans up temp directory
        drop(staged);
        assert!(!stage_root.exists());
    }

    #[cfg(unix)]
    #[test]
    fn stage_package_rejects_symlinks_inside_mod_dir() {
        use std::os::unix::fs::symlink;

        let repo = TempDir::new().expect("repo");
        write_file(repo.path(), "outside.txt", "secret");
        write_file(repo.path(), "mods/bad/main.js", "export default {};");
        symlink(
            repo.path().join("outside.txt"),
            repo.path().join("mods").join("bad").join("leak.js"),
        )
        .expect("create symlink");

        let pkg = DiscoveredPackage {
            name: "bad".to_string(),
            kind: PackageKind::Mod,
            repo_rel_path: PathBuf::from("."),
            layout_file: None,
            mod_dirs: vec![PathBuf::from("mods").join("bad")],
            keys_file: None,
            recipe_file: None,
            preview_file: None,
        };

        let err = stage_package(repo.path(), &pkg, &RenamePlan::default(), &BTreeMap::new())
            .expect_err("symlink must be rejected");
        assert!(matches!(err, ShepherdError::ValidationFailed { .. }));
        assert!(err.to_string().contains("symlink"));
    }

    #[test]
    fn commit_staged_copies_files_and_rejects_existing_collisions() {
        let repo = TempDir::new().expect("repo");
        let herdr_home = TempDir::new().expect("herdr_home");

        write_file(
            repo.path(),
            "layouts/acme.json",
            r#"{"id":"root","type":"block","content":{"mod":"acme"}}"#,
        );
        write_file(repo.path(), "mods/acme/main.js", "export default {};");
        write_file(repo.path(), "mods/acme/mod.json", r#"{"place":"none"}"#);

        let staged = stage_package(
            repo.path(),
            &sample_layout_pkg(),
            &RenamePlan::default(),
            &BTreeMap::new(),
        )
        .expect("stage");

        let installed = commit_staged(&staged, herdr_home.path()).expect("commit");
        assert_eq!(installed.len(), 3);
        assert!(
            herdr_home
                .path()
                .join("layouts")
                .join("acme.json")
                .is_file()
        );
        assert!(
            herdr_home
                .path()
                .join("mods")
                .join("acme")
                .join("main.js")
                .is_file()
        );
        assert!(
            herdr_home
                .path()
                .join("mods")
                .join("acme")
                .join("mod.json")
                .is_file()
        );

        // Second commit into same herdr_home must fail with Collision
        let err = commit_staged(&staged, herdr_home.path()).expect_err("second commit collides");
        assert!(matches!(err, ShepherdError::Collision { .. }));
    }

    #[test]
    fn commit_staged_rolls_back_all_created_files_and_dirs_on_midway_failure() {
        let repo = TempDir::new().expect("repo");
        let herdr_home = TempDir::new().expect("herdr_home");

        // Pre-existing unrelated mod in herdr_home must survive rollback untouched.
        write_file(herdr_home.path(), "mods/existing/main.js", "keep me");

        write_file(
            repo.path(),
            "layouts/acme.json",
            r#"{"id":"root","type":"block","content":{"mod":"acme"}}"#,
        );
        write_file(repo.path(), "mods/acme/a.js", "export const a = 1;");
        write_file(repo.path(), "mods/acme/sub/b.js", "export const b = 2;");

        let staged = stage_package(
            repo.path(),
            &sample_layout_pkg(),
            &RenamePlan::default(),
            &BTreeMap::new(),
        )
        .expect("stage");

        // Induce a midway I/O failure by removing the last staged file before commit.
        fs::remove_file(
            staged
                .root()
                .join("mods")
                .join("acme")
                .join("sub")
                .join("b.js"),
        )
        .expect("delete last staged file");

        let err = commit_staged(&staged, herdr_home.path())
            .expect_err("commit must fail when staged file missing");
        assert!(matches!(err, ShepherdError::Io(_)));

        // Everything created during the failed commit must be cleaned up.
        assert!(!herdr_home.path().join("layouts").exists());
        assert!(!herdr_home.path().join("mods").join("acme").exists());

        // Pre-existing mods dir and unrelated mod must still exist untouched.
        assert_eq!(
            fs::read_to_string(
                herdr_home
                    .path()
                    .join("mods")
                    .join("existing")
                    .join("main.js")
            )
            .expect("read existing mod"),
            "keep me"
        );
    }

    #[test]
    fn check_staged_mods_and_activate_layout_report_missing_binary_as_tool_unavailable() {
        let repo = TempDir::new().expect("repo");
        write_file(repo.path(), "mods/acme/main.js", "export default {};");
        let pkg = DiscoveredPackage {
            name: "acme".to_string(),
            kind: PackageKind::Mod,
            repo_rel_path: PathBuf::from("."),
            layout_file: None,
            mod_dirs: vec![PathBuf::from("mods").join("acme")],
            keys_file: None,
            recipe_file: None,
            preview_file: None,
        };
        let staged = stage_package(repo.path(), &pkg, &RenamePlan::default(), &BTreeMap::new())
            .expect("stage");

        let missing_bin = OsStr::new("shepherd-nonexistent-herdr-app-binary-xyz");
        let err = check_staged_mods_with_bin(&staged, missing_bin)
            .expect_err("missing binary must return ToolUnavailable");
        assert!(matches!(
            err,
            ShepherdError::ToolUnavailable {
                tool: "herdr-app",
                ..
            }
        ));

        let err = activate_layout_with_bin(repo.path(), "acme", missing_bin)
            .expect_err("missing binary on activate must return ToolUnavailable");
        assert!(matches!(
            err,
            ShepherdError::ToolUnavailable {
                tool: "herdr-app",
                ..
            }
        ));
    }

    #[cfg(unix)]
    #[test]
    fn check_staged_mods_rewrites_temp_path_prefix_on_failure_and_activate_passes_env() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().expect("tmp");
        let repo = tmp.path().join("repo");
        let herdr_home = tmp.path().join("herdr-home");
        fs::create_dir_all(&herdr_home).expect("mkdir herdr_home");

        write_file(&repo, "mods/acme/main.js", "export default {};");
        let pkg = DiscoveredPackage {
            name: "acme".to_string(),
            kind: PackageKind::Mod,
            repo_rel_path: PathBuf::from("."),
            layout_file: None,
            mod_dirs: vec![PathBuf::from("mods").join("acme")],
            keys_file: None,
            recipe_file: None,
            preview_file: None,
        };
        let staged =
            stage_package(&repo, &pkg, &RenamePlan::default(), &BTreeMap::new()).expect("stage");

        // Fake failing `herdr-app check` script that prints the staged path
        let fake_fail = tmp.path().join("fake-herdr-fail.sh");
        fs::write(
            &fake_fail,
            "#!/bin/sh\necho \"syntax error in $2/main.js\" >&2\nexit 1\n",
        )
        .expect("write fake fail");
        fs::set_permissions(&fake_fail, fs::Permissions::from_mode(0o755)).expect("chmod");

        // Retry briefly on Linux ETXTBSY (a parallel test thread's fork() can transiently hold
        // the write fd to a freshly created script between fork and exec).
        fn run_retry_etxtbsy<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
            for _ in 0..10 {
                match f() {
                    Err(ShepherdError::Io(ref e)) if e.kind() == ErrorKind::ExecutableFileBusy => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    other => return other,
                }
            }
            f()
        }

        let err = run_retry_etxtbsy(|| check_staged_mods_with_bin(&staged, fake_fail.as_os_str()))
            .expect_err("failing check must error");
        match err {
            ShepherdError::ValidationFailed { target, details } => {
                assert_eq!(target, "mods/acme");
                assert!(
                    details.contains("mods/acme/main.js"),
                    "expected relative path in details: {details}"
                );
                assert!(
                    !details.contains(&staged.root().to_string_lossy().to_string()),
                    "temp staging path leaked into details: {details}"
                );
            }
            other => panic!("unexpected error: {other:?}"),
        }

        // Fake `herdr-app do layout.switch --name acme` verifying args + HERDR_APP_HOME
        let recorded = tmp.path().join("recorded.txt");
        let fake_ok = tmp.path().join("fake-herdr-ok.sh");
        fs::write(
            &fake_ok,
            format!(
                "#!/bin/sh\nprintf '%s|%s' \"$HERDR_APP_HOME\" \"$*\" > \"{}\"\nexit 0\n",
                recorded.display()
            ),
        )
        .expect("write fake ok");
        fs::set_permissions(&fake_ok, fs::Permissions::from_mode(0o755)).expect("chmod");

        run_retry_etxtbsy(|| activate_layout_with_bin(&herdr_home, "acme", fake_ok.as_os_str()))
            .expect("activate layout");
        let captured = fs::read_to_string(&recorded).expect("read recorded");
        assert_eq!(
            captured,
            format!("{}|do layout.switch --name acme", herdr_home.display())
        );
    }

    #[test]
    fn stage_package_rejects_parent_dir_traversal_and_commit_ignores_post_stage_generated_files() {
        let repo = TempDir::new().expect("repo");
        let herdr_home = TempDir::new().expect("herdr_home");

        let evil_pkg = DiscoveredPackage {
            name: "evil".to_string(),
            kind: PackageKind::Mod,
            repo_rel_path: PathBuf::from("."),
            layout_file: None,
            mod_dirs: vec![PathBuf::from("../outside")],
            keys_file: None,
            recipe_file: None,
            preview_file: None,
        };
        let err = stage_package(
            repo.path(),
            &evil_pkg,
            &RenamePlan::default(),
            &BTreeMap::new(),
        )
        .expect_err("must reject '..' path traversal");
        assert!(matches!(err, ShepherdError::ValidationFailed { .. }));

        // Simulate `herdr-app check` creating jsconfig.json & herdr.d.ts inside the staged dir
        // after `stage_package` succeeds; `commit_staged` must NOT copy them into `herdr_home`.
        write_file(repo.path(), "mods/clean/main.js", "export default {};");
        let clean_pkg = DiscoveredPackage {
            name: "clean".to_string(),
            kind: PackageKind::Mod,
            repo_rel_path: PathBuf::from("."),
            layout_file: None,
            mod_dirs: vec![PathBuf::from("mods").join("clean")],
            keys_file: None,
            recipe_file: None,
            preview_file: None,
        };
        let staged = stage_package(
            repo.path(),
            &clean_pkg,
            &RenamePlan::default(),
            &BTreeMap::new(),
        )
        .expect("stage clean");

        fs::write(
            staged
                .root()
                .join("mods")
                .join("clean")
                .join("jsconfig.json"),
            "{}",
        )
        .expect("simulate generated jsconfig.json");
        fs::write(
            staged.root().join("mods").join("clean").join("herdr.d.ts"),
            "export {};",
        )
        .expect("simulate generated herdr.d.ts");

        let installed = commit_staged(&staged, herdr_home.path()).expect("commit clean");
        assert_eq!(
            installed,
            vec![PathBuf::from("mods").join("clean").join("main.js")]
        );
        assert!(
            !herdr_home
                .path()
                .join("mods")
                .join("clean")
                .join("jsconfig.json")
                .exists()
        );
        assert!(
            !herdr_home
                .path()
                .join("mods")
                .join("clean")
                .join("herdr.d.ts")
                .exists()
        );
    }

    #[test]
    fn commit_staged_update_overwrites_owned_files_and_adds_new_files() {
        let repo = TempDir::new().expect("repo");
        let herdr_home = TempDir::new().expect("herdr");
        fs::create_dir_all(herdr_home.path()).expect("mkdir herdr");

        write_file(herdr_home.path(), "layouts/acme.json", "{\"v\":1}\n");
        write_file(herdr_home.path(), "mods/acme/main.js", "v1\n");

        write_file(repo.path(), "layouts/acme.json", "{\"v\":2}\n");
        write_file(repo.path(), "mods/acme/main.js", "v2\n");
        write_file(repo.path(), "mods/acme/helper.js", "new helper\n");

        let pkg = sample_layout_pkg();
        let staged = stage_package(repo.path(), &pkg, &RenamePlan::default(), &BTreeMap::new())
            .expect("stage");

        let owned: BTreeSet<PathBuf> = [
            PathBuf::from("layouts/acme.json"),
            PathBuf::from("mods/acme/main.js"),
        ]
        .into_iter()
        .collect();

        let installed =
            commit_staged_update(&staged, herdr_home.path(), &owned).expect("commit update");
        assert_eq!(
            installed,
            vec![
                PathBuf::from("layouts/acme.json"),
                PathBuf::from("mods/acme/helper.js"),
                PathBuf::from("mods/acme/main.js"),
            ]
        );
        assert_eq!(
            fs::read_to_string(herdr_home.path().join("layouts/acme.json")).expect("read"),
            "{\"v\":2}\n"
        );
        assert_eq!(
            fs::read_to_string(herdr_home.path().join("mods/acme/main.js")).expect("read"),
            "v2\n"
        );
        assert_eq!(
            fs::read_to_string(herdr_home.path().join("mods/acme/helper.js")).expect("read"),
            "new helper\n"
        );
    }

    #[test]
    fn commit_staged_update_rejects_unowned_collision_without_mutating_disk() {
        let repo = TempDir::new().expect("repo");
        let herdr_home = TempDir::new().expect("herdr");

        write_file(herdr_home.path(), "layouts/acme.json", "{\"v\":1}\n");
        write_file(herdr_home.path(), "mods/acme/main.js", "v1\n");
        // Unowned mod introduced by v2 collides with an existing local mod
        write_file(herdr_home.path(), "mods/extra/main.js", "local unmanaged\n");

        write_file(repo.path(), "layouts/acme.json", "{\"v\":2}\n");
        write_file(repo.path(), "mods/acme/main.js", "v2\n");
        write_file(repo.path(), "mods/extra/main.js", "bundled v2\n");

        let mut pkg = sample_layout_pkg();
        pkg.mod_dirs.push(PathBuf::from("mods/extra"));

        let staged = stage_package(repo.path(), &pkg, &RenamePlan::default(), &BTreeMap::new())
            .expect("stage");

        let owned: BTreeSet<PathBuf> = [
            PathBuf::from("layouts/acme.json"),
            PathBuf::from("mods/acme/main.js"),
        ]
        .into_iter()
        .collect();

        let err = commit_staged_update(&staged, herdr_home.path(), &owned)
            .expect_err("must fail on unowned collision");
        assert!(matches!(err, ShepherdError::Collision { .. }));

        // Verify nothing on disk was mutated before the collision error.
        assert_eq!(
            fs::read_to_string(herdr_home.path().join("layouts/acme.json")).expect("read"),
            "{\"v\":1}\n"
        );
        assert_eq!(
            fs::read_to_string(herdr_home.path().join("mods/acme/main.js")).expect("read"),
            "v1\n"
        );
        assert_eq!(
            fs::read_to_string(herdr_home.path().join("mods/extra/main.js")).expect("read"),
            "local unmanaged\n"
        );
    }

    #[test]
    fn commit_staged_update_rejects_traversal_in_owned_paths() {
        let repo = TempDir::new().expect("repo");
        let herdr_home = TempDir::new().expect("herdr");
        write_file(repo.path(), "mods/acme/main.js", "v2\n");

        let mut pkg = sample_layout_pkg();
        pkg.kind = PackageKind::Mod;
        pkg.layout_file = None;

        let staged = stage_package(repo.path(), &pkg, &RenamePlan::default(), &BTreeMap::new())
            .expect("stage");

        let owned: BTreeSet<PathBuf> = [PathBuf::from("../escape.txt")].into_iter().collect();
        let err = commit_staged_update(&staged, herdr_home.path(), &owned)
            .expect_err("must reject traversal");
        assert!(matches!(err, ShepherdError::ValidationFailed { .. }));
    }
}
