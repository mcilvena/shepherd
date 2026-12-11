use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Map, Value};

use crate::error::{Result, ShepherdError};
use crate::lockfile::atomic_write;
use crate::model::ManagedKeyBinding;

/// Conflict between an existing user binding in `keys.json` and a package binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyConflict {
    pub section: String,
    pub key: String,
    pub existing_action: String,
    pub package_action: String,
}

/// Planned merge of a package's `keys.json` into Herdr's `keys.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeysMergePlan {
    /// New bindings that would be added because `(section, key)` is absent.
    pub additions: Vec<ManagedKeyBinding>,
    /// Conflicts where `(section, key)` already exists with a different action (never overwritten).
    pub conflicts: Vec<KeyConflict>,
    /// Bindings already present in `keys.json` with the exact same action.
    pub already_present: Vec<ManagedKeyBinding>,
    /// `true` when applying this plan will modify an already-existing `keys.json` file.
    pub modifies_existing_file: bool,
}

fn rewrite_section(
    section: &str,
    layout_rename: Option<(&str, &str)>,
    mod_renames: &BTreeMap<String, String>,
) -> String {
    if let Some(layout_name) = section.strip_prefix("layout:") {
        if let Some((_, new)) = layout_rename.filter(|(old, _)| *old == layout_name) {
            return format!("layout:{new}");
        }
        return section.to_string();
    }

    if let Some(mod_name) = section.strip_prefix("mod:") {
        if let Some(new_mod) = mod_renames.get(mod_name) {
            return format!("mod:{new_mod}");
        }
        return section.to_string();
    }

    section.to_string()
}

fn rewrite_action(action: &str, mod_renames: &BTreeMap<String, String>) -> String {
    if let Some((new_mod, rest)) = action
        .split_once('.')
        .and_then(|(prefix, rest)| mod_renames.get(prefix).map(|new_mod| (new_mod, rest)))
    {
        return format!("{new_mod}.{rest}");
    }
    action.to_string()
}

fn parse_package_keys(
    package_keys_path: &Path,
    layout_rename: Option<(&str, &str)>,
    mod_renames: &BTreeMap<String, String>,
) -> Result<BTreeMap<(String, String), String>> {
    let raw = fs::read_to_string(package_keys_path)?;
    let value: Value = serde_json::from_str(&raw)?;
    let target = package_keys_path.display().to_string();

    let sections = value
        .as_object()
        .ok_or_else(|| ShepherdError::ValidationFailed {
            target: target.clone(),
            details: "package keys.json root must be a JSON object mapping section names to binding objects"
                .to_string(),
        })?;

    let mut parsed = BTreeMap::new();

    for (section_name, section_value) in sections {
        if section_name.trim().is_empty() {
            return Err(ShepherdError::ValidationFailed {
                target: target.clone(),
                details: "package keys.json contains an empty section name".to_string(),
            });
        }

        let bindings =
            section_value
                .as_object()
                .ok_or_else(|| ShepherdError::ValidationFailed {
                    target: target.clone(),
                    details: format!(
                        "section '{section_name}' in package keys.json must be a JSON object"
                    ),
                })?;

        let rewritten_section = rewrite_section(section_name, layout_rename, mod_renames);

        for (key_chord, action_value) in bindings {
            if key_chord.is_empty() {
                return Err(ShepherdError::ValidationFailed {
                    target: target.clone(),
                    details: format!(
                        "section '{section_name}' in package keys.json contains an empty key chord"
                    ),
                });
            }

            let action = action_value
                .as_str()
                .ok_or_else(|| ShepherdError::ValidationFailed {
                    target: target.clone(),
                    details: format!(
                        "binding '{key_chord}' in section '{section_name}' must map to an action string"
                    ),
                })?;

            let rewritten_action = rewrite_action(action, mod_renames);
            let entry_key = (rewritten_section.clone(), key_chord.clone());
            if parsed
                .insert(entry_key, rewritten_action.clone())
                .is_some_and(|prev_action| prev_action != rewritten_action)
            {
                return Err(ShepherdError::ValidationFailed {
                    target: target.clone(),
                    details: format!(
                        "package keys.json has conflicting actions for '{rewritten_section}' / '{key_chord}' after rename"
                    ),
                });
            }
        }
    }

    Ok(parsed)
}

struct ExistingKeysFile {
    root: Map<String, Value>,
    raw_bytes: Option<Vec<u8>>,
}

fn load_existing_keys_map(herdr_keys_path: &Path) -> Result<ExistingKeysFile> {
    match fs::read(herdr_keys_path) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes)?;
            let root = match value {
                Value::Object(map) => map,
                _ => {
                    return Err(ShepherdError::ValidationFailed {
                        target: herdr_keys_path.display().to_string(),
                        details: "existing keys.json root must be a JSON object".to_string(),
                    });
                }
            };
            Ok(ExistingKeysFile {
                root,
                raw_bytes: Some(bytes),
            })
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(ExistingKeysFile {
            root: Map::new(),
            raw_bytes: None,
        }),
        Err(err) => Err(err.into()),
    }
}

fn write_keys_backup(backup_dir: &Path, existing_bytes: &[u8]) -> Result<PathBuf> {
    fs::create_dir_all(backup_dir)?;

    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();

    for attempt in 0u32..10_000 {
        let filename = if attempt == 0 {
            format!("keys.json.bak.{ts_ms}")
        } else {
            format!("keys.json.bak.{ts_ms}.{attempt}")
        };
        let candidate = backup_dir.join(filename);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                file.write_all(existing_bytes)?;
                return Ok(candidate);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "unable to allocate unique keys.json backup filename",
    )
    .into())
}

/// Plan a safe, non-destructive merge of `package_keys_path` into `herdr_keys_path`.
///
/// Rewrites `layout:<old>` / `mod:<old>` section names and `<old>.<cmd>` action prefixes
/// according to `layout_rename` and `mod_renames`, then classifies each binding as an
/// addition, already present, or a conflict without modifying any files.
pub fn plan_merge(
    herdr_keys_path: &Path,
    package_keys_path: &Path,
    layout_rename: Option<(&str, &str)>,
    mod_renames: &BTreeMap<String, String>,
) -> Result<KeysMergePlan> {
    let package_bindings = parse_package_keys(package_keys_path, layout_rename, mod_renames)?;
    let existing = load_existing_keys_map(herdr_keys_path)?;
    let existing_file_present = existing.raw_bytes.is_some();
    let existing_root = existing.root;

    let mut additions = Vec::new();
    let mut conflicts = Vec::new();
    let mut already_present = Vec::new();

    for ((section, key), action) in package_bindings {
        match existing_root.get(&section) {
            None => {
                additions.push(ManagedKeyBinding {
                    section,
                    key,
                    action,
                });
            }
            Some(Value::Object(sec_map)) => match sec_map.get(&key) {
                None => {
                    additions.push(ManagedKeyBinding {
                        section,
                        key,
                        action,
                    });
                }
                Some(Value::String(existing_action)) if existing_action == &action => {
                    already_present.push(ManagedKeyBinding {
                        section,
                        key,
                        action,
                    });
                }
                Some(Value::String(existing_action)) => {
                    conflicts.push(KeyConflict {
                        section,
                        key,
                        existing_action: existing_action.clone(),
                        package_action: action,
                    });
                }
                Some(other) => {
                    conflicts.push(KeyConflict {
                        section,
                        key,
                        existing_action: other.to_string(),
                        package_action: action,
                    });
                }
            },
            Some(_) => {
                return Err(ShepherdError::ValidationFailed {
                    target: herdr_keys_path.display().to_string(),
                    details: format!("section '{section}' in existing keys.json is not an object"),
                });
            }
        }
    }

    let modifies_existing_file = existing_file_present && !additions.is_empty();

    Ok(KeysMergePlan {
        additions,
        conflicts,
        already_present,
        modifies_existing_file,
    })
}

/// Apply ONLY `plan.additions` to `herdr_keys_path`, backing up any existing file into `backup_dir`.
///
/// Critical Herdr invariant: if `plan.additions` is empty, `herdr_keys_path` is neither created
/// nor modified (touching `keys.json` opts out of Herdr's automatic default keymap upgrades).
pub fn apply_merge(
    herdr_keys_path: &Path,
    backup_dir: &Path,
    plan: &KeysMergePlan,
) -> Result<Vec<ManagedKeyBinding>> {
    if plan.additions.is_empty() {
        return Ok(Vec::new());
    }

    let existing = load_existing_keys_map(herdr_keys_path)?;
    let mut root = existing.root;
    let existing_bytes = existing.raw_bytes;
    let mut applied = Vec::new();

    for binding in &plan.additions {
        let entry = root
            .entry(binding.section.clone())
            .or_insert_with(|| Value::Object(Map::new()));

        let sec_map = entry
            .as_object_mut()
            .ok_or_else(|| ShepherdError::ValidationFailed {
                target: herdr_keys_path.display().to_string(),
                details: format!(
                    "section '{}' in existing keys.json is not an object",
                    binding.section
                ),
            })?;

        // Re-check before inserting so a concurrent user edit can never be overwritten.
        if sec_map.contains_key(&binding.key) {
            continue;
        }

        sec_map.insert(binding.key.clone(), Value::String(binding.action.clone()));
        applied.push(binding.clone());
    }

    if applied.is_empty() {
        return Ok(Vec::new());
    }

    if let Some(bytes) = existing_bytes.as_deref() {
        write_keys_backup(backup_dir, bytes)?;
    }

    let mut serialized = serde_json::to_string_pretty(&Value::Object(root))?;
    serialized.push('\n');
    atomic_write(herdr_keys_path, serialized.as_bytes())?;

    Ok(applied)
}

/// Selectively remove Shepherd-managed keybindings from `herdr_keys_path`.
///
/// Only removes a `(section, key)` entry when its current value still equals `binding.action`,
/// preserving any user-modified bindings. Drops a section only when it becomes empty as a result
/// of our removals. Backs up `herdr_keys_path` before writing and returns the count removed.
pub fn remove_managed(
    herdr_keys_path: &Path,
    backup_dir: &Path,
    managed: &[ManagedKeyBinding],
) -> Result<usize> {
    if managed.is_empty() {
        return Ok(0);
    }

    let existing = load_existing_keys_map(herdr_keys_path)?;
    let mut root = existing.root;
    let Some(existing_bytes) = existing.raw_bytes else {
        return Ok(0);
    };

    let mut removed = 0usize;
    let mut touched_sections = BTreeSet::new();

    for binding in managed {
        if let Some(Value::Object(sec_map)) = root.get_mut(&binding.section) {
            let matches_action = sec_map
                .get(&binding.key)
                .and_then(Value::as_str)
                .is_some_and(|current| current == binding.action);

            if matches_action {
                sec_map.shift_remove(&binding.key);
                removed += 1;
                touched_sections.insert(binding.section.clone());
            }
        }
    }

    if removed == 0 {
        return Ok(0);
    }

    for section in touched_sections {
        if root
            .get(&section)
            .and_then(Value::as_object)
            .is_some_and(Map::is_empty)
        {
            root.shift_remove(&section);
        }
    }

    write_keys_backup(backup_dir, &existing_bytes)?;

    let mut serialized = serde_json::to_string_pretty(&Value::Object(root))?;
    serialized.push('\n');
    atomic_write(herdr_keys_path, serialized.as_bytes())?;

    Ok(removed)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    fn write_json(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, content).expect("write json");
    }

    fn read_json_value(path: &Path) -> Value {
        let raw = fs::read_to_string(path).expect("read json");
        serde_json::from_str(&raw).expect("parse json")
    }

    #[test]
    fn apply_merge_does_not_create_or_touch_keys_json_when_no_additions() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_keys = dir.path().join("herdr").join("keys.json");
        let backup_dir = dir.path().join("backups");
        let pkg_keys = dir.path().join("pkg").join("keys.json");

        // Case 1: Herdr keys.json does not exist and package keys.json is empty
        write_json(&pkg_keys, "{}");
        let plan = plan_merge(&herdr_keys, &pkg_keys, None, &BTreeMap::new()).expect("plan empty");
        assert!(plan.additions.is_empty());
        assert!(plan.conflicts.is_empty());
        assert!(plan.already_present.is_empty());
        assert!(!plan.modifies_existing_file);

        let added = apply_merge(&herdr_keys, &backup_dir, &plan).expect("apply empty");
        assert!(added.is_empty());
        assert!(!herdr_keys.exists(), "must not create keys.json");
        assert!(!backup_dir.exists(), "must not create backup dir");

        // Case 2: Herdr keys.json exists and all package bindings are already present or conflicting
        let original_raw = r#"{
  "global": {
    "ctrl-shift-p": "pr-sidebar.toggle",
    "ctrl-k": "user.custom"
  }
}"#;
        write_json(&herdr_keys, original_raw);
        write_json(
            &pkg_keys,
            r#"{
  "global": {
    "ctrl-shift-p": "pr-sidebar.toggle",
    "ctrl-k": "pr-sidebar.focus"
  }
}"#,
        );

        let plan =
            plan_merge(&herdr_keys, &pkg_keys, None, &BTreeMap::new()).expect("plan no additions");
        assert!(plan.additions.is_empty());
        assert_eq!(plan.already_present.len(), 1);
        assert_eq!(plan.conflicts.len(), 1);
        assert!(!plan.modifies_existing_file);

        let added = apply_merge(&herdr_keys, &backup_dir, &plan).expect("apply no additions");
        assert!(added.is_empty());
        assert_eq!(
            fs::read_to_string(&herdr_keys).expect("read existing"),
            original_raw,
            "existing keys.json must remain byte-for-byte untouched"
        );
        assert!(!backup_dir.exists(), "no backup needed when untouched");
    }

    #[test]
    fn plan_and_apply_merge_preserve_conflicts_create_backup_and_add_new_bindings() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_keys = dir.path().join("herdr").join("keys.json");
        let backup_dir = dir.path().join("backups");
        let pkg_keys = dir.path().join("pkg").join("keys.json");

        let original_raw = r#"{
  "global": {
    "ctrl-1": "user.keep_me",
    "ctrl-2": "shared.same"
  },
  "terminal": {
    "ctrl-t": "terminal.new"
  }
}"#;
        write_json(&herdr_keys, original_raw);
        write_json(
            &pkg_keys,
            r#"{
  "global": {
    "ctrl-1": "pkg.would_conflict",
    "ctrl-2": "shared.same",
    "ctrl-3": "pkg.new_action"
  },
  "mod:notes": {
    "ctrl-n": "notes.open"
  }
}"#,
        );

        let plan = plan_merge(&herdr_keys, &pkg_keys, None, &BTreeMap::new()).expect("plan merge");
        assert!(plan.modifies_existing_file);
        assert_eq!(
            plan.additions,
            vec![
                ManagedKeyBinding {
                    section: "global".to_string(),
                    key: "ctrl-3".to_string(),
                    action: "pkg.new_action".to_string(),
                },
                ManagedKeyBinding {
                    section: "mod:notes".to_string(),
                    key: "ctrl-n".to_string(),
                    action: "notes.open".to_string(),
                },
            ]
        );
        assert_eq!(
            plan.already_present,
            vec![ManagedKeyBinding {
                section: "global".to_string(),
                key: "ctrl-2".to_string(),
                action: "shared.same".to_string(),
            }]
        );
        assert_eq!(
            plan.conflicts,
            vec![KeyConflict {
                section: "global".to_string(),
                key: "ctrl-1".to_string(),
                existing_action: "user.keep_me".to_string(),
                package_action: "pkg.would_conflict".to_string(),
            }]
        );

        let applied = apply_merge(&herdr_keys, &backup_dir, &plan).expect("apply merge");
        assert_eq!(applied, plan.additions);

        // Verify backup created with exact pre-merge bytes
        let backups: Vec<PathBuf> = fs::read_dir(&backup_dir)
            .expect("read backup dir")
            .map(|e| e.expect("entry").path())
            .collect();
        assert_eq!(backups.len(), 1);
        let backup_name = backups[0]
            .file_name()
            .and_then(|n| n.to_str())
            .expect("backup filename");
        assert!(backup_name.starts_with("keys.json.bak."));
        assert_eq!(
            fs::read_to_string(&backups[0]).expect("read backup"),
            original_raw
        );

        // Verify merged keys.json preserves user bindings and adds only additions
        let merged = read_json_value(&herdr_keys);
        assert_eq!(merged["global"]["ctrl-1"], "user.keep_me");
        assert_eq!(merged["global"]["ctrl-2"], "shared.same");
        assert_eq!(merged["global"]["ctrl-3"], "pkg.new_action");
        assert_eq!(merged["terminal"]["ctrl-t"], "terminal.new");
        assert_eq!(merged["mod:notes"]["ctrl-n"], "notes.open");
    }

    #[test]
    fn plan_merge_rewrites_layout_and_mod_sections_and_action_prefixes() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_keys = dir.path().join("herdr").join("keys.json");
        let backup_dir = dir.path().join("backups");
        let pkg_keys = dir.path().join("pkg").join("keys.json");

        write_json(
            &pkg_keys,
            r#"{
  "global": {
    "ctrl-shift-p": "sidebar.toggle",
    "ctrl-shift-q": "sidebar",
    "ctrl-shift-u": "untouched.action"
  },
  "layout:dev": {
    "ctrl-l": "sidebar.focus.pane"
  },
  "layout:other": {
    "ctrl-o": "other.cmd"
  },
  "mod:sidebar": {
    "ctrl-r": "sidebar.refresh"
  }
}"#,
        );

        let mut mod_renames = BTreeMap::new();
        mod_renames.insert("sidebar".to_string(), "team-sidebar".to_string());

        let plan = plan_merge(
            &herdr_keys,
            &pkg_keys,
            Some(("dev", "my-dev")),
            &mod_renames,
        )
        .expect("plan with renames");

        assert!(!plan.modifies_existing_file);
        assert!(plan.conflicts.is_empty());
        assert_eq!(
            plan.additions,
            vec![
                ManagedKeyBinding {
                    section: "global".to_string(),
                    key: "ctrl-shift-p".to_string(),
                    action: "team-sidebar.toggle".to_string(),
                },
                ManagedKeyBinding {
                    section: "global".to_string(),
                    key: "ctrl-shift-q".to_string(),
                    action: "sidebar".to_string(),
                },
                ManagedKeyBinding {
                    section: "global".to_string(),
                    key: "ctrl-shift-u".to_string(),
                    action: "untouched.action".to_string(),
                },
                ManagedKeyBinding {
                    section: "layout:my-dev".to_string(),
                    key: "ctrl-l".to_string(),
                    action: "team-sidebar.focus.pane".to_string(),
                },
                ManagedKeyBinding {
                    section: "layout:other".to_string(),
                    key: "ctrl-o".to_string(),
                    action: "other.cmd".to_string(),
                },
                ManagedKeyBinding {
                    section: "mod:team-sidebar".to_string(),
                    key: "ctrl-r".to_string(),
                    action: "team-sidebar.refresh".to_string(),
                },
            ]
        );

        // Creating keys.json from scratch should succeed without creating a backup
        let applied = apply_merge(&herdr_keys, &backup_dir, &plan).expect("apply new file");
        assert_eq!(applied.len(), 6);
        assert!(herdr_keys.is_file());
        assert!(!backup_dir.exists());

        let written = read_json_value(&herdr_keys);
        assert_eq!(
            written["layout:my-dev"]["ctrl-l"],
            "team-sidebar.focus.pane"
        );
        assert_eq!(
            written["mod:team-sidebar"]["ctrl-r"],
            "team-sidebar.refresh"
        );
    }

    #[test]
    fn plan_merge_rejects_malformed_package_keys_json() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_keys = dir.path().join("herdr").join("keys.json");
        let pkg_keys = dir.path().join("pkg").join("keys.json");

        // Non-object root
        write_json(&pkg_keys, r#"["global"]"#);
        assert!(matches!(
            plan_merge(&herdr_keys, &pkg_keys, None, &BTreeMap::new()),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        // Non-object section
        write_json(&pkg_keys, r#"{"global": "not-an-object"}"#);
        assert!(matches!(
            plan_merge(&herdr_keys, &pkg_keys, None, &BTreeMap::new()),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        // Non-string action value
        write_json(&pkg_keys, r#"{"global": {"ctrl-a": 123}}"#);
        assert!(matches!(
            plan_merge(&herdr_keys, &pkg_keys, None, &BTreeMap::new()),
            Err(ShepherdError::ValidationFailed { .. })
        ));

        // Empty key chord
        write_json(&pkg_keys, r#"{"global": {"": "mod.cmd"}}"#);
        assert!(matches!(
            plan_merge(&herdr_keys, &pkg_keys, None, &BTreeMap::new()),
            Err(ShepherdError::ValidationFailed { .. })
        ));
    }

    #[test]
    fn remove_managed_selectively_removes_unmodified_bindings_and_prunes_emptied_sections() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_keys = dir.path().join("herdr").join("keys.json");
        let backup_dir = dir.path().join("backups");

        // Missing file -> Ok(0)
        let managed = vec![
            ManagedKeyBinding {
                section: "global".to_string(),
                key: "ctrl-1".to_string(),
                action: "pkg.one".to_string(),
            },
            ManagedKeyBinding {
                section: "global".to_string(),
                key: "ctrl-2".to_string(),
                action: "pkg.two".to_string(),
            },
            ManagedKeyBinding {
                section: "mod:pkg".to_string(),
                key: "ctrl-p".to_string(),
                action: "pkg.open".to_string(),
            },
        ];
        assert_eq!(
            remove_managed(&herdr_keys, &backup_dir, &managed).expect("missing file"),
            0
        );
        assert!(!backup_dir.exists());

        // Populate keys.json:
        // - global/ctrl-1 matches managed -> removed
        // - global/ctrl-2 was customized by user -> MUST be preserved
        // - mod:pkg/ctrl-p matches managed -> removed AND mod:pkg becomes empty -> section dropped
        // - terminal is already empty -> NOT touched by us -> MUST be preserved
        write_json(
            &herdr_keys,
            r#"{
  "global": {
    "ctrl-1": "pkg.one",
    "ctrl-2": "user.override"
  },
  "mod:pkg": {
    "ctrl-p": "pkg.open"
  },
  "terminal": {}
}"#,
        );

        let removed = remove_managed(&herdr_keys, &backup_dir, &managed).expect("remove managed");
        assert_eq!(removed, 2);

        // Backup should exist
        let backups: Vec<_> = fs::read_dir(&backup_dir)
            .expect("read backups")
            .map(|e| e.expect("entry").path())
            .collect();
        assert_eq!(backups.len(), 1);

        let after = read_json_value(&herdr_keys);
        assert!(after["global"].get("ctrl-1").is_none());
        assert_eq!(after["global"]["ctrl-2"], "user.override");
        assert!(
            after.get("mod:pkg").is_none(),
            "section emptied by removal should be dropped"
        );
        assert!(
            after.get("terminal").is_some(),
            "pre-existing untouched empty section should be preserved"
        );

        // Running remove_managed a second time removes 0 and creates no new backup
        let removed_again =
            remove_managed(&herdr_keys, &backup_dir, &managed).expect("remove again");
        assert_eq!(removed_again, 0);
        assert_eq!(fs::read_dir(&backup_dir).expect("read backups").count(), 1);
    }

    #[test]
    fn remove_managed_with_empty_slice_is_noop() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_keys = dir.path().join("herdr").join("keys.json");
        let backup_dir = dir.path().join("backups");
        write_json(&herdr_keys, r#"{"global":{"ctrl-a":"a.b"}}"#);

        assert_eq!(
            remove_managed(&herdr_keys, &backup_dir, &[]).expect("empty managed"),
            0
        );
        assert!(!backup_dir.exists());
    }

    #[test]
    fn apply_merge_never_overwrites_binding_added_after_plan() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_keys = dir.path().join("herdr").join("keys.json");
        let backup_dir = dir.path().join("backups");
        let pkg_keys = dir.path().join("pkg").join("keys.json");

        write_json(
            &pkg_keys,
            r#"{
  "global": {
    "ctrl-1": "pkg.one",
    "ctrl-2": "pkg.two"
  }
}"#,
        );

        let plan = plan_merge(&herdr_keys, &pkg_keys, None, &BTreeMap::new()).expect("plan");
        assert_eq!(plan.additions.len(), 2);

        // Simulate user editing keys.json between plan_merge and apply_merge
        write_json(
            &herdr_keys,
            r#"{
  "global": {
    "ctrl-1": "user.concurrent"
  }
}"#,
        );

        let applied = apply_merge(&herdr_keys, &backup_dir, &plan).expect("apply");
        assert_eq!(
            applied,
            vec![ManagedKeyBinding {
                section: "global".to_string(),
                key: "ctrl-2".to_string(),
                action: "pkg.two".to_string(),
            }]
        );

        let after = read_json_value(&herdr_keys);
        assert_eq!(after["global"]["ctrl-1"], "user.concurrent");
        assert_eq!(after["global"]["ctrl-2"], "pkg.two");
    }

    #[test]
    fn apply_merge_and_remove_managed_preserve_existing_key_and_section_order() {
        let dir = TempDir::new().expect("tempdir");
        let herdr_keys = dir.path().join("herdr").join("keys.json");
        let backup_dir = dir.path().join("backups");
        let pkg_keys = dir.path().join("pkg").join("keys.json");

        // Deliberately non-alphabetical section and key ordering
        write_json(
            &herdr_keys,
            r#"{
  "terminal": {
    "ctrl-z": "user.z",
    "ctrl-m": "user.m",
    "ctrl-a": "user.a"
  },
  "global": {
    "alt-z": "user.global_z",
    "alt-b": "user.global_b",
    "alt-a": "user.global_a"
  },
  "layout:custom": {
    "f9": "user.f9",
    "f1": "user.f1"
  }
}"#,
        );

        write_json(
            &pkg_keys,
            r#"{
  "global": {
    "ctrl-p": "pkg.open"
  },
  "mod:pkg": {
    "ctrl-r": "pkg.refresh"
  }
}"#,
        );

        let plan = plan_merge(&herdr_keys, &pkg_keys, None, &BTreeMap::new()).expect("plan");
        let applied = apply_merge(&herdr_keys, &backup_dir, &plan).expect("apply");
        assert_eq!(applied.len(), 2);

        let after_apply = read_json_value(&herdr_keys);
        let root_keys: Vec<&str> = after_apply
            .as_object()
            .expect("root obj")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            root_keys,
            vec!["terminal", "global", "layout:custom", "mod:pkg"]
        );

        let terminal_keys: Vec<&str> = after_apply["terminal"]
            .as_object()
            .expect("terminal obj")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(terminal_keys, vec!["ctrl-z", "ctrl-m", "ctrl-a"]);

        let global_keys: Vec<&str> = after_apply["global"]
            .as_object()
            .expect("global obj")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(global_keys, vec!["alt-z", "alt-b", "alt-a", "ctrl-p"]);

        let layout_keys: Vec<&str> = after_apply["layout:custom"]
            .as_object()
            .expect("layout obj")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(layout_keys, vec!["f9", "f1"]);

        // Now remove the first key of `terminal` (if managed) and the added bindings,
        // verifying shift_remove preserves the exact order of all remaining keys & sections.
        let mut to_remove = applied;
        to_remove.push(ManagedKeyBinding {
            section: "terminal".to_string(),
            key: "ctrl-z".to_string(),
            action: "user.z".to_string(),
        });

        let removed = remove_managed(&herdr_keys, &backup_dir, &to_remove).expect("remove");
        assert_eq!(removed, 3);

        let after_remove = read_json_value(&herdr_keys);
        let root_keys_after: Vec<&str> = after_remove
            .as_object()
            .expect("root obj")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(root_keys_after, vec!["terminal", "global", "layout:custom"]);

        let terminal_keys_after: Vec<&str> = after_remove["terminal"]
            .as_object()
            .expect("terminal obj")
            .keys()
            .map(String::as_str)
            .collect();
        // ctrl-m MUST remain before ctrl-a (swap_remove would have inverted them)
        assert_eq!(terminal_keys_after, vec!["ctrl-m", "ctrl-a"]);

        let global_keys_after: Vec<&str> = after_remove["global"]
            .as_object()
            .expect("global obj")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(global_keys_after, vec!["alt-z", "alt-b", "alt-a"]);
    }
}
