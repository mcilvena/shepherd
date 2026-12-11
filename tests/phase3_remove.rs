//! Offline CLI integration tests for `shepherd remove`.

use std::fs;
use std::path::{Path, PathBuf};

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::{Value, json};
use shepherd::lockfile;
use shepherd::model::{InstalledRecord, Lockfile, ManagedFile, ManagedKeyBinding, PackageKind};
use tempfile::TempDir;

struct Env {
    tmp: TempDir,
    herdr_home: PathBuf,
    config_dir: PathBuf,
    lock: Lockfile,
}

impl Env {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tmp");
        let herdr_home = tmp.path().join("herdr-home");
        let config_dir = tmp.path().join("cfg");
        fs::create_dir_all(&herdr_home).expect("home");
        fs::create_dir_all(&config_dir).expect("cfg");
        Self {
            tmp,
            herdr_home,
            config_dir,
            lock: Lockfile::default(),
        }
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("shepherd");
        cmd.arg("--herdr-home")
            .arg(&self.herdr_home)
            .arg("--config-dir")
            .arg(&self.config_dir)
            .arg("--system-config")
            .arg(self.tmp.path().join("missing-system.toml"));
        cmd
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.herdr_home.join(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(p, content).expect("write");
    }

    fn exists(&self, rel: &str) -> bool {
        self.herdr_home.join(rel).exists()
    }

    fn add_record(
        &mut self,
        installed_as: &str,
        kind: PackageKind,
        files: &[(&str, &str)],
        explicit: bool,
        deps: &[&str],
        keys: &[(&str, &str, &str)],
    ) {
        let mut managed = Vec::new();
        for (rel, content) in files {
            self.write(rel, content);
            managed.push(ManagedFile {
                relative_path: PathBuf::from(rel),
                sha256: lockfile::sha256_bytes(content.as_bytes()),
            });
        }
        self.lock.upsert(InstalledRecord {
            name: installed_as.to_string(),
            installed_as: installed_as.to_string(),
            kind,
            repo_alias: "team".to_string(),
            repo_rel_path: PathBuf::from(installed_as),
            commit_sha: "0123456789abcdef".to_string(),
            tracked_ref: None,
            explicit,
            dependencies: deps.iter().map(|s| s.to_string()).collect(),
            audited_capabilities: Vec::new(),
            files: managed,
            key_bindings: keys
                .iter()
                .map(|(s, k, a)| ManagedKeyBinding {
                    section: s.to_string(),
                    key: k.to_string(),
                    action: a.to_string(),
                })
                .collect(),
        });
    }

    fn save_lock(&self) {
        lockfile::save(&self.config_dir.join("lock.toml"), &self.lock).expect("save lock");
    }

    fn load_lock(&self) -> Lockfile {
        lockfile::load(&self.config_dir.join("lock.toml")).expect("load lock")
    }

    fn backups_dir(&self) -> PathBuf {
        self.config_dir.join("cache").join("backups")
    }

    fn snapshot_count(&self) -> usize {
        fn count(dir: &Path) -> usize {
            let Ok(rd) = fs::read_dir(dir) else { return 0 };
            rd.flatten()
                .map(|e| {
                    if e.path().join("manifest.toml").is_file() {
                        1
                    } else if e.path().is_dir() {
                        count(&e.path())
                    } else {
                        0
                    }
                })
                .sum()
        }
        count(&self.backups_dir())
    }
}

/// Mod `solo` (explicit, standalone).
fn solo_env() -> Env {
    let mut env = Env::new();
    env.add_record(
        "solo",
        PackageKind::Mod,
        &[
            ("mods/solo/main.js", "export default {};\n"),
            ("mods/solo/mod.json", "{}\n"),
        ],
        true,
        &[],
        &[],
    );
    env.write("mods/solo/jsconfig.json", "{}");
    env.write("mods/solo/herdr.d.ts", "// generated");
    env.save_lock();
    env
}

/// Layout `dash` -> mod `dash-panel` (explicit=false) -> mod `helper` (explicit=false).
fn chain_env() -> Env {
    let mut env = Env::new();
    env.add_record(
        "helper",
        PackageKind::Mod,
        &[("mods/helper/main.js", "helper\n")],
        false,
        &[],
        &[],
    );
    env.add_record(
        "dash-panel",
        PackageKind::Mod,
        &[("mods/dash-panel/main.js", "panel\n")],
        false,
        &["helper"],
        &[],
    );
    env.add_record(
        "dash",
        PackageKind::Layout,
        &[("layouts/dash.json", "{}\n")],
        true,
        &["dash-panel"],
        &[],
    );
    env.save_lock();
    env
}

#[test]
fn remove_deletes_files_generated_and_lock_record() {
    let env = solo_env();
    env.cmd()
        .args(["remove", "solo"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Removed mod 'solo'"));
    assert!(!env.exists("mods/solo"));
    assert!(env.herdr_home.join("mods").is_dir());
    assert!(env.load_lock().installed.is_empty());
    assert_eq!(env.snapshot_count(), 0);
}

#[test]
fn remove_requires_herdr_home_and_installed_package() {
    let env = solo_env();
    env.cmd()
        .args(["remove", "nope"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not installed"));

    let mut cmd = cargo_bin_cmd!("shepherd");
    cmd.arg("--herdr-home")
        .arg(env.tmp.path().join("missing"))
        .arg("--config-dir")
        .arg(&env.config_dir)
        .args(["remove", "solo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("herdr home directory not found"));
}

#[test]
fn remove_refuses_when_still_required_even_with_force() {
    let env = chain_env();
    for args in [
        vec!["remove", "dash-panel"],
        vec!["remove", "dash-panel", "--force"],
    ] {
        env.cmd()
            .args(args)
            .assert()
            .failure()
            .stderr(predicate::str::contains("still required by dash"));
    }
    assert!(env.exists("mods/dash-panel/main.js"));
    assert_eq!(env.load_lock().installed.len(), 3);
}

#[test]
fn remove_prunes_orphaned_transitive_dependencies() {
    let env = chain_env();
    let out = env
        .cmd()
        .args(["remove", "dash", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("json");
    assert_eq!(report["target"]["installed_as"], "dash");
    let pruned: Vec<&str> = report["pruned"]
        .as_array()
        .expect("pruned")
        .iter()
        .map(|p| p["installed_as"].as_str().expect("name"))
        .collect();
    assert_eq!(pruned, vec!["dash-panel", "helper"]);
    assert!(!env.exists("layouts/dash.json"));
    assert!(!env.exists("mods/dash-panel"));
    assert!(!env.exists("mods/helper"));
    assert!(env.load_lock().installed.is_empty());
}

#[test]
fn remove_keeps_explicit_and_still_needed_dependencies() {
    let mut env = chain_env();
    env.add_record(
        "other",
        PackageKind::Layout,
        &[("layouts/other.json", "{}\n")],
        true,
        &["dash-panel"],
        &[],
    );
    env.save_lock();
    env.cmd().args(["remove", "dash"]).assert().success();
    assert!(env.exists("mods/dash-panel/main.js"));
    assert!(env.exists("mods/helper/main.js"));
    assert_eq!(env.load_lock().installed.len(), 3);
}

#[test]
fn remove_keeps_drifted_orphan_with_warning() {
    let env = chain_env();
    env.write("mods/helper/main.js", "user edit\n");
    let out = env
        .cmd()
        .args(["remove", "dash", "--json"])
        .assert()
        .success()
        .stderr(predicate::str::is_empty())
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("json");
    assert_eq!(report["kept_orphans"][0]["installed_as"], "helper");
    assert!(
        report["warnings"][0]
            .as_str()
            .expect("warning")
            .contains("helper")
    );
    assert!(!env.exists("mods/dash-panel"));
    assert_eq!(
        fs::read_to_string(env.herdr_home.join("mods/helper/main.js")).expect("read"),
        "user edit\n"
    );
    let lock = env.load_lock();
    assert_eq!(lock.installed.len(), 1);
    assert_eq!(lock.installed[0].installed_as, "helper");
    assert_eq!(env.snapshot_count(), 0);
}

#[test]
fn remove_human_output_warns_about_kept_orphan() {
    let env = chain_env();
    env.write("mods/helper/main.js", "user edit\n");
    env.cmd()
        .args(["remove", "dash"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "kept orphaned dependency 'helper'",
        ));
}

#[test]
fn remove_blocks_on_local_modifications_without_force() {
    let env = solo_env();
    env.write("mods/solo/main.js", "edited\n");
    env.cmd()
        .args(["remove", "solo"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("local modifications"));
    assert!(env.exists("mods/solo/main.js"));
    assert_eq!(env.load_lock().installed.len(), 1);
}

#[test]
fn remove_force_snapshots_drifted_and_untracked_files_then_deletes() {
    let env = solo_env();
    env.write("mods/solo/main.js", "edited\n");
    env.write("mods/solo/notes.txt", "untracked\n");
    let out = env
        .cmd()
        .args(["remove", "solo", "--force", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("json");
    assert_eq!(report["snapshot_needed"], true);
    assert_eq!(report["snapshots"].as_array().expect("snaps").len(), 1);
    assert!(!env.exists("mods/solo"));
    assert!(env.load_lock().installed.is_empty());
    assert_eq!(env.snapshot_count(), 1);

    let snap = PathBuf::from(report["snapshots"][0].as_str().expect("path"));
    let manifest = fs::read_to_string(snap.join("manifest.toml")).expect("manifest");
    assert!(manifest.contains("force-remove"));
    assert_eq!(
        fs::read_to_string(snap.join("files/mods/solo/main.js")).expect("backup main"),
        "edited\n"
    );
    assert_eq!(
        fs::read_to_string(snap.join("files/mods/solo/notes.txt")).expect("backup notes"),
        "untracked\n"
    );
}

#[test]
fn remove_force_with_missing_tracked_file_still_succeeds() {
    let env = solo_env();
    fs::remove_file(env.herdr_home.join("mods/solo/mod.json")).expect("rm");
    env.cmd()
        .args(["remove", "solo", "--force"])
        .assert()
        .success();
    assert!(!env.exists("mods/solo"));
    assert_eq!(env.snapshot_count(), 1);
}

#[test]
fn remove_dry_run_reports_without_touching_disk() {
    let mut env = chain_env();
    env.add_record(
        "kb",
        PackageKind::Mod,
        &[("mods/kb/main.js", "kb\n")],
        true,
        &[],
        &[("global", "ctrl-k", "kb.open")],
    );
    env.save_lock();
    env.write("mods/kb/main.js", "edited\n");
    let lock_before = fs::read_to_string(env.config_dir.join("lock.toml")).expect("lock");

    let out = env
        .cmd()
        .args(["remove", "kb", "--force", "--dry-run", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("json");
    assert_eq!(report["dry_run"], true);
    assert_eq!(report["snapshot_needed"], true);
    assert_eq!(report["keybindings"][0]["key"], "ctrl-k");
    assert_eq!(
        report["target"]["files"][0]
            .as_str()
            .expect("file path")
            .replace('\\', "/"),
        "mods/kb/main.js"
    );
    assert!(env.exists("mods/kb/main.js"));
    assert_eq!(env.snapshot_count(), 0);
    assert_eq!(
        fs::read_to_string(env.config_dir.join("lock.toml")).expect("lock"),
        lock_before
    );

    let dash = env
        .cmd()
        .args(["remove", "dash", "--dry-run", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&dash).expect("json");
    assert_eq!(report["pruned"].as_array().expect("pruned").len(), 2);
    assert_eq!(report["snapshot_needed"], false);
    assert!(env.exists("mods/helper/main.js"));
}

#[test]
fn remove_selectively_cleans_keys_json() {
    let mut env = Env::new();
    env.add_record(
        "kb",
        PackageKind::Mod,
        &[("mods/kb/main.js", "kb\n")],
        true,
        &[],
        &[
            ("global", "ctrl-k", "kb.open"),
            ("global", "ctrl-j", "kb.jump"),
            ("mod:kb", "r", "kb.refresh"),
        ],
    );
    env.save_lock();
    env.write(
        "keys.json",
        &serde_json::to_string_pretty(&json!({
            "global": { "ctrl-k": "kb.open", "ctrl-j": "user.custom", "ctrl-x": "other" },
            "mod:kb": { "r": "kb.refresh" }
        }))
        .expect("keys"),
    );

    let out = env
        .cmd()
        .args(["remove", "kb", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("json");
    assert_eq!(report["keybindings_removed"], 2);

    let keys: Value =
        serde_json::from_str(&fs::read_to_string(env.herdr_home.join("keys.json")).expect("keys"))
            .expect("parse keys");
    assert_eq!(
        keys,
        json!({ "global": { "ctrl-j": "user.custom", "ctrl-x": "other" } })
    );
    assert!(env.backups_dir().exists());
}

#[test]
fn remove_guards_shipped_assets() {
    let mut env = Env::new();
    env.write(
        "installed.json",
        r#"{ "agents": { "main.js": "abc" }, "layout:main": { "json": "def" } }"#,
    );
    env.add_record(
        "main",
        PackageKind::Layout,
        &[("layouts/main.json", "{}\n")],
        true,
        &[],
        &[],
    );
    env.add_record(
        "wrapper",
        PackageKind::Layout,
        &[
            ("layouts/wrapper.json", "{}\n"),
            ("mods/agents/main.js", "x\n"),
        ],
        true,
        &[],
        &[],
    );
    env.save_lock();
    env.cmd()
        .args(["remove", "layout:main", "--force"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Herdr-shipped layout 'main'"));
    env.cmd()
        .args(["remove", "wrapper", "--force"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Herdr-shipped mod 'agents'"));
    assert!(env.exists("layouts/main.json"));
    assert!(env.exists("mods/agents/main.js"));
    assert_eq!(env.load_lock().installed.len(), 2);
}

#[test]
fn remove_json_reports_structure() {
    let env = solo_env();
    let out = env
        .cmd()
        .args(["remove", "solo", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("json");
    assert_eq!(report["dry_run"], false);
    assert_eq!(report["forced"], false);
    assert_eq!(report["target"]["installed_as"], "solo");
    assert_eq!(report["target"]["kind"], "mod");
    assert_eq!(report["snapshot_needed"], false);
    assert!(report["pruned"].as_array().expect("pruned").is_empty());
}
