//! `shepherd export <name> <dest>`: turn a local Herdr layout or mod into a shareable
//! convention folder (`layouts/<name>.json`, `mods/<name>/`).

use crate::style;
use anstream::println;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::commands::repo_init::validate_package_name;
use crate::commands::scratch::{ScratchDir, copy_dir_recursive};
use crate::discovery;
use crate::error::{Result, ShepherdError};
use crate::herdr::{self, ShippedInventory};
use crate::paths::AppPaths;

/// Result of an export, printed as text or JSON.
#[derive(Debug, Serialize)]
pub struct ExportReport {
    pub name: String,
    pub kind: &'static str,
    pub dest: PathBuf,
    /// Files written, relative to `dest`.
    pub files: Vec<PathBuf>,
    /// Mods referenced by the layout that were not exported (Herdr-shipped or missing).
    pub skipped_mods: Vec<String>,
    pub checked: bool,
}

/// Execute `shepherd export`.
pub fn run(
    paths: &AppPaths,
    name: &str,
    dest: &Path,
    skip_check: bool,
    force: bool,
    json_output: bool,
) -> Result<()> {
    let report = export(paths, name, dest, skip_check, force)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "{} {} '{}' to {}",
            style::green(style::bold("Exported")),
            report.kind,
            style::name(&report.name),
            style::cyan(report.dest.display())
        );
        for file in &report.files {
            println!("  {} {}", style::green("+"), file.display());
        }
        for m in &report.skipped_mods {
            println!(
                "  {} mod '{m}' is Herdr-shipped or not found locally; not exported",
                style::yellow("note:")
            );
        }
        if !report.checked {
            println!("  {}", style::yellow("herdr-app check was skipped"));
        }
        println!("Review the files for secrets or personal paths before sharing,");
        println!("then run `shepherd validate {}`.", report.dest.display());
    }
    Ok(())
}

fn export(
    paths: &AppPaths,
    name: &str,
    dest: &Path,
    skip_check: bool,
    force: bool,
) -> Result<ExportReport> {
    let name = name.trim();
    validate_package_name(name)?;
    if !paths.herdr_home.is_dir() {
        return Err(ShepherdError::HerdrHomeNotFound(paths.herdr_home.clone()));
    }
    let shipped = if paths.installed_json().is_file() {
        ShippedInventory::load(&paths.installed_json())?
    } else {
        ShippedInventory::default()
    };

    let layout_src = paths.layouts_dir().join(format!("{name}.json"));
    let mod_src = paths.mods_dir().join(name);
    let is_layout = layout_src.is_file();
    let is_mod = mod_src.is_dir();
    if !is_layout && !is_mod {
        return Err(ShepherdError::LocalNotFound {
            name: name.to_string(),
        });
    }

    let scratch = ScratchDir::new("export")?;
    let stage = scratch.path().join("pkg");
    fs::create_dir_all(&stage)?;

    let mut mods: Vec<String> = Vec::new();
    let mut skipped_mods: Vec<String> = Vec::new();

    if is_layout {
        if shipped.is_shipped_layout(name) {
            return Err(ShepherdError::ShippedAssetProtected {
                kind: "layout".to_string(),
                name: name.to_string(),
            });
        }
        let raw = fs::read_to_string(&layout_src)?;
        let value: serde_json::Value = serde_json::from_str(&raw)?;
        fs::create_dir_all(stage.join("layouts"))?;
        fs::write(stage.join("layouts").join(format!("{name}.json")), &raw)?;
        for m in discovery::extract_layout_mod_refs(&value) {
            if validate_package_name(&m).is_err()
                || shipped.is_shipped_mod(&m)
                || !paths.mods_dir().join(&m).is_dir()
            {
                skipped_mods.push(m);
            } else {
                mods.push(m);
            }
        }
    } else {
        if shipped.is_shipped_mod(name) {
            return Err(ShepherdError::ShippedAssetProtected {
                kind: "mod".to_string(),
                name: name.to_string(),
            });
        }
        mods.push(name.to_string());
    }

    for m in &mods {
        let target = stage.join("mods").join(m);
        copy_dir_recursive(&paths.mods_dir().join(m), &target)?;
        prune_generated(&target)?;
    }

    let checked = !skip_check && !mods.is_empty();
    if checked {
        for m in &mods {
            check_mod(&stage.join("mods").join(m), m)?;
        }
    }

    let mut files = Vec::new();
    collect_files(&stage, &stage, &mut files)?;
    files.sort();

    if !force && let Some(existing) = files.iter().find(|f| dest.join(f).exists()) {
        return Err(ShepherdError::TargetExists(dest.join(existing)));
    }
    copy_dir_recursive(&stage, dest)?;

    Ok(ExportReport {
        name: name.to_string(),
        kind: if is_layout { "layout" } else { "mod" },
        dest: dest.to_path_buf(),
        files,
        skipped_mods,
        checked,
    })
}

fn check_mod(dir: &Path, name: &str) -> Result<()> {
    let output = Command::new("herdr-app")
        .arg("check")
        .arg(dir)
        .output()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                ShepherdError::ToolUnavailable {
                    tool: "herdr-app",
                    hint: "install herdr-app or pass --skip-check",
                }
            } else {
                ShepherdError::Io(err)
            }
        })?;
    if output.status.success() {
        return Ok(());
    }
    let mut details = String::from_utf8_lossy(&output.stdout).into_owned();
    details.push_str(&String::from_utf8_lossy(&output.stderr));
    let details = details.trim().to_string();
    Err(ShepherdError::ValidationFailed {
        target: format!("mods/{name}"),
        details: if details.is_empty() {
            format!("herdr-app check exited with {}", output.status)
        } else {
            details
        },
    })
}

/// Remove Herdr-generated support files (they must not be committed to shared repos).
fn prune_generated(dir: &Path) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            prune_generated(&path)?;
        } else if entry
            .file_name()
            .to_str()
            .is_some_and(herdr::is_herdr_generated_file)
        {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect_files(root, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn paths_for(home: &Path) -> AppPaths {
        AppPaths::resolve(
            Some(home),
            Some(&home.join("cfg")),
            Some(&home.join("sys.toml")),
        )
    }

    fn write(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    #[test]
    fn exports_layout_with_its_mods_and_drops_generated_files() {
        let home = TempDir::new().unwrap();
        let dest = TempDir::new().unwrap();
        write(
            home.path(),
            "installed.json",
            r#"{"files":{"main.js":"x"}}"#,
        );
        write(
            home.path(),
            "layouts/mine.json",
            r#"{"blocks":[{"content":{"mod":"panel"}},{"content":{"mod":"files"}}]}"#,
        );
        write(home.path(), "mods/panel/main.js", "export default {};");
        write(home.path(), "mods/panel/jsconfig.json", "{}");
        write(home.path(), "mods/panel/herdr.d.ts", "");

        let report = export(&paths_for(home.path()), "mine", dest.path(), true, false).unwrap();
        assert_eq!(report.kind, "layout");
        assert_eq!(report.skipped_mods, vec!["files".to_string()]);
        assert!(dest.path().join("layouts/mine.json").is_file());
        assert!(dest.path().join("mods/panel/main.js").is_file());
        assert!(!dest.path().join("mods/panel/jsconfig.json").exists());
        assert!(!dest.path().join("mods/panel/herdr.d.ts").exists());
    }

    #[test]
    fn refuses_shipped_assets_missing_names_and_existing_targets() {
        let home = TempDir::new().unwrap();
        let dest = TempDir::new().unwrap();
        write(
            home.path(),
            "installed.json",
            r#"{"layout:main":{"json":"x"}}"#,
        );
        write(home.path(), "layouts/main.json", "{}");
        write(home.path(), "mods/mine/main.js", "x");
        let p = paths_for(home.path());

        assert!(matches!(
            export(&p, "main", dest.path(), true, false),
            Err(ShepherdError::ShippedAssetProtected { .. })
        ));
        assert!(matches!(
            export(&p, "nope", dest.path(), true, false),
            Err(ShepherdError::LocalNotFound { .. })
        ));
        export(&p, "mine", dest.path(), true, false).unwrap();
        assert!(matches!(
            export(&p, "mine", dest.path(), true, false),
            Err(ShepherdError::TargetExists(_))
        ));
        export(&p, "mine", dest.path(), true, true).unwrap();
    }
}
