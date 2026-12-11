use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::error::Result;

/// Filenames generated automatically by Herdr inside mod directories.
///
/// These should be ignored when computing mod checksums or detecting local drift.
pub const HERDR_GENERATED_MOD_FILES: &[&str] = &["jsconfig.json", "gpui-kit.d.ts", "herdr.d.ts"];

/// Returns `true` if `file_name` is a Herdr-generated TypeScript/JS support file.
pub fn is_herdr_generated_file(file_name: &str) -> bool {
    HERDR_GENERATED_MOD_FILES.contains(&file_name) || file_name.ends_with(".d.ts")
}

/// Inventory of Herdr's shipped layouts and mods parsed from `installed.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShippedInventory {
    layouts: BTreeSet<String>,
    mods: BTreeSet<String>,
}

impl ShippedInventory {
    /// Parse `installed.json` content into a `ShippedInventory`.
    pub fn from_json_str(json: &str) -> Result<Self> {
        let raw: BTreeMap<String, BTreeMap<String, String>> = serde_json::from_str(json)?;
        let mut layouts = BTreeSet::new();
        let mut mods = BTreeSet::new();

        for key in raw.keys() {
            if let Some(layout_name) = key.strip_prefix("layout:") {
                layouts.insert(layout_name.to_string());
            } else {
                mods.insert(key.clone());
            }
        }

        Ok(Self { layouts, mods })
    }

    /// Load and parse `installed.json` from disk.
    pub fn load(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)?;
        Self::from_json_str(&content)
    }

    /// Returns `true` if `name` is a Herdr-shipped layout.
    pub fn is_shipped_layout(&self, name: &str) -> bool {
        self.layouts.contains(name)
    }

    /// Returns `true` if `name` is a Herdr-shipped mod.
    pub fn is_shipped_mod(&self, name: &str) -> bool {
        self.mods.contains(name)
    }

    /// Number of shipped layouts recorded in `installed.json`.
    pub fn shipped_layout_count(&self) -> usize {
        self.layouts.len()
    }

    /// Number of shipped mods recorded in `installed.json`.
    pub fn shipped_mod_count(&self) -> usize {
        self.mods.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shipped_layouts_and_mods_from_installed_json() {
        let sample = r#"{
            "agents": {
                "main.js": "1cf79c0c5f578fcd",
                "mod.json": "c1d087260ba7b076"
            },
            "files": {
                "main.js": "3f4ef37e8d1550c7",
                "mod.json": "433fbf9dfa3e359a"
            },
            "layout:main": {
                "json": "cfaa788593052097"
            },
            "layout:win98": {
                "json": "657fdb5a0f469344"
            }
        }"#;

        let inv = ShippedInventory::from_json_str(sample).expect("parse installed.json");
        assert_eq!(inv.shipped_layout_count(), 2);
        assert_eq!(inv.shipped_mod_count(), 2);
        assert!(inv.is_shipped_layout("main"));
        assert!(inv.is_shipped_layout("win98"));
        assert!(!inv.is_shipped_layout("my-main"));
        assert!(inv.is_shipped_mod("agents"));
        assert!(inv.is_shipped_mod("files"));
        assert!(!inv.is_shipped_mod("plan"));
    }

    #[test]
    fn identifies_herdr_generated_files() {
        assert!(is_herdr_generated_file("jsconfig.json"));
        assert!(is_herdr_generated_file("gpui-kit.d.ts"));
        assert!(is_herdr_generated_file("herdr.d.ts"));
        assert!(is_herdr_generated_file("custom.d.ts"));
        assert!(!is_herdr_generated_file("main.js"));
        assert!(!is_herdr_generated_file("mod.json"));
    }
}
