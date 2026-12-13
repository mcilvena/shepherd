//! How a mod appears in Herdr, read from its `mod.json`, so installers can say so.
//!
//! The file comes from an untrusted repository: it is size-capped, never followed through a
//! symlink, and every value is sanitised before it is reported.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

const MAX_MOD_JSON_BYTES: u64 = 256 * 1024;
const MAX_PALETTE: usize = 8;
const MAX_TITLE_CHARS: usize = 80;

/// What `mod.json` says about where and how a mod shows up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModLaunch {
    pub name: String,
    /// `right`, `left`, `top`, `bottom` or `none`; absent when unset or unrecognised.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    /// The mod declares an `overlay` (it opens as a popup).
    pub overlay: bool,
    /// The palette has an entry that opens the mod itself (`mod.open`).
    pub palette_opens_mod: bool,
    /// Titles of the palette entries it adds.
    pub palette: Vec<String>,
    /// It handles clicks on terminal links or files.
    pub link_handlers: bool,
}

/// Read `mod.json` for every mod directory (paths relative to `repo_root`).
pub fn read_mod_launches(repo_root: &Path, mod_dirs: &[PathBuf]) -> Vec<ModLaunch> {
    mod_dirs
        .iter()
        .filter_map(|dir| {
            let name = dir.file_name()?.to_string_lossy().into_owned();
            read_one(&repo_root.join(dir).join("mod.json"), name)
        })
        .collect()
}

fn read_one(path: &Path, name: String) -> Option<ModLaunch> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_MOD_JSON_BYTES {
        return None;
    }
    let json: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;

    let place = json
        .get("place")
        .and_then(Value::as_str)
        .filter(|p| matches!(*p, "right" | "left" | "top" | "bottom" | "none"))
        .map(str::to_string);

    let entries: &[Value] = json
        .get("palette")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let palette_opens_mod = entries
        .iter()
        .any(|e| e.get("command").and_then(Value::as_str) == Some("mod.open"));
    let palette = entries
        .iter()
        .filter_map(|e| e.get("title").and_then(Value::as_str))
        .map(clean_title)
        .filter(|t| !t.is_empty())
        .take(MAX_PALETTE)
        .collect();

    Some(ModLaunch {
        name,
        place,
        overlay: json.get("overlay").is_some_and(|o| !o.is_null()),
        palette_opens_mod,
        palette,
        link_handlers: json
            .get("link_handlers")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty()),
    })
}

fn clean_title(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// One-line, human description of how the mod is opened.
pub fn describe(m: &ModLaunch) -> String {
    match m.place.as_deref() {
        Some(side @ ("right" | "left" | "top" | "bottom")) => {
            format!("appears on its own, docked on the {side}")
        }
        _ if m.overlay || m.palette_opens_mod => {
            "opens as a popup from the command palette".to_string()
        }
        _ if m.link_handlers => "opens links or files you click in a terminal".to_string(),
        _ => "does not open on its own: it needs a block in your layout, or another mod to open it"
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, json: &str) {
        fs::create_dir_all(dir.join("mods/m")).unwrap();
        fs::write(dir.join("mods/m/mod.json"), json).unwrap();
    }

    #[test]
    fn reads_place_palette_overlay_and_links() {
        let tmp = tempfile::tempdir().unwrap();
        write(
            tmp.path(),
            r#"{"place":"none","overlay":{"width":1},"link_handlers":[{"kind":"file"}],
                "palette":[{"title":"Open it","command":"mod.open"},{"title":"Other\u0007","command":"m.x"}]}"#,
        );
        let got = read_mod_launches(tmp.path(), &[PathBuf::from("mods/m")]);
        assert_eq!(got.len(), 1);
        let m = &got[0];
        assert_eq!(m.name, "m");
        assert_eq!(m.place.as_deref(), Some("none"));
        assert!(m.overlay && m.palette_opens_mod && m.link_handlers);
        assert_eq!(m.palette, vec!["Open it".to_string(), "Other".to_string()]);
    }

    #[test]
    fn unknown_place_garbage_and_oversize_are_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), r#"{"place":"../../etc"}"#);
        let m = &read_mod_launches(tmp.path(), &[PathBuf::from("mods/m")])[0];
        assert_eq!(m.place, None);
        assert!(describe(m).starts_with("does not open on its own"));

        write(tmp.path(), "not json");
        assert!(read_mod_launches(tmp.path(), &[PathBuf::from("mods/m")]).is_empty());

        write(
            tmp.path(),
            &format!("{{\"x\":\"{}\"}}", "a".repeat(300_000)),
        );
        assert!(read_mod_launches(tmp.path(), &[PathBuf::from("mods/m")]).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlinked_mod_json() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("mods/m")).unwrap();
        fs::write(tmp.path().join("real.json"), r#"{"place":"right"}"#).unwrap();
        std::os::unix::fs::symlink(
            tmp.path().join("real.json"),
            tmp.path().join("mods/m/mod.json"),
        )
        .unwrap();
        assert!(read_mod_launches(tmp.path(), &[PathBuf::from("mods/m")]).is_empty());
    }

    #[test]
    fn describes_each_way_of_opening() {
        let base = ModLaunch {
            name: "m".into(),
            place: None,
            overlay: false,
            palette_opens_mod: false,
            palette: vec![],
            link_handlers: false,
        };
        let docked = ModLaunch {
            place: Some("right".into()),
            ..base.clone()
        };
        assert_eq!(describe(&docked), "appears on its own, docked on the right");
        let popup = ModLaunch {
            place: Some("none".into()),
            overlay: true,
            ..base.clone()
        };
        assert!(describe(&popup).contains("command palette"));
        let links = ModLaunch {
            link_handlers: true,
            ..base.clone()
        };
        assert!(describe(&links).contains("links"));
        assert!(describe(&base).contains("needs a block in your layout"));
    }
}
