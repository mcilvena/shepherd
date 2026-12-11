//! Offline CLI integration tests for `shepherd update` and `shepherd rollback`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::Value;
use shepherd::backup;
use shepherd::lockfile;
use shepherd::model::{CapabilityKind, PackageKind};
use shepherd::paths::AppPaths;
use tempfile::TempDir;

struct TestEnv {
    tmp: TempDir,
    herdr_home: PathBuf,
    config_dir: PathBuf,
    system_config: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = TempDir::new().expect("temp root");
        let herdr_home = tmp.path().join("herdr-home");
        let config_dir = tmp.path().join("shepherd-config");
        fs::create_dir_all(&herdr_home).expect("herdr home");
        let system_config = tmp.path().join("missing-system.toml");
        fs::write(
            herdr_home.join("installed.json"),
            r#"{ "agents": { "main.js": "abc" }, "layout:main": { "json": "def" } }"#,
        )
        .expect("installed.json");
        Self {
            tmp,
            herdr_home,
            config_dir,
            system_config,
        }
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn cmd(&self) -> assert_cmd::Command {
        let mut cmd = cargo_bin_cmd!("shepherd");
        cmd.arg("--herdr-home")
            .arg(&self.herdr_home)
            .arg("--config-dir")
            .arg(&self.config_dir)
            .arg("--system-config")
            .arg(&self.system_config);
        cmd
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self
            .cmd()
            .args(args)
            .arg("--json")
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        serde_json::from_slice(&out).unwrap_or_else(|e| panic!("parse json for {args:?}: {e}"))
    }

    fn lock(&self) -> shepherd::model::Lockfile {
        lockfile::load(&self.config_dir.join("lock.toml")).expect("load lock")
    }

    fn backups_dir(&self) -> PathBuf {
        AppPaths::resolve(
            Some(&self.herdr_home),
            Some(&self.config_dir),
            Some(&self.system_config),
        )
        .backups_dir()
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.herdr_home.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
    }

    fn keys(&self) -> Value {
        serde_json::from_str(&self.read("keys.json")).expect("keys.json")
    }

    /// Create a source repo, register it as alias `team`.
    fn source_repo(&self) -> PathBuf {
        let src = self.root().join("repo-src");
        make_repo(&src);
        self.cmd()
            .args([
                "repo",
                "add",
                src.to_str().expect("utf8"),
                "--alias",
                "team",
            ])
            .assert()
            .success();
        src
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Shepherd Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdirs");
    fs::write(path, content).expect("write");
}

fn commit_all(dir: &Path, message: &str) {
    if !dir.join(".git").exists() {
        git(dir, &["init", "-q"]);
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
}

/// Edit a file in the source repo and commit; returns the new HEAD.
fn upstream_edit(src: &Path, rel: &str, content: &str) -> String {
    write(&src.join(rel), content);
    commit_all(src, &format!("edit {rel}"));
    git(src, &["rev-parse", "HEAD"])
}

fn make_repo(dir: &Path) {
    write(
        &dir.join("safe-panel/mods/safe-panel/main.js"),
        "export default { view() { return 'v1'; } };\n",
    );
    write(
        &dir.join("safe-panel/mods/safe-panel/mod.json"),
        r#"{ "name": "safe-panel" }"#,
    );
    write(&dir.join("safe-panel/RECIPE.md"), "# Safe Panel\n");

    write(
        &dir.join("exec-mod/mods/exec-mod/main.js"),
        "import { exec } from \"herdr\";\nexport default { view() { exec(\"git\", [\"status\"]); return 'v1'; } };\n",
    );
    write(
        &dir.join("exec-mod/mods/exec-mod/mod.json"),
        r#"{ "name": "exec-mod" }"#,
    );
    write(&dir.join("exec-mod/RECIPE.md"), "# Exec Mod\n");

    let layout = serde_json::json!({
        "id": "root",
        "content": { "mod": "team-dash" },
        "children": [ { "content": { "mod": "agents" } } ]
    });
    write(
        &dir.join("team-dash/layouts/team-dash.json"),
        &serde_json::to_string_pretty(&layout).expect("layout"),
    );
    write(
        &dir.join("team-dash/mods/team-dash/main.js"),
        "function go() { run(\"team-dash.open\"); } // v1\n",
    );
    write(
        &dir.join("team-dash/mods/team-dash/mod.json"),
        r#"{ "name": "team-dash", "palette": [ { "command": "team-dash.open" } ] }"#,
    );
    write(
        &dir.join("team-dash/keys.json"),
        &serde_json::to_string_pretty(&serde_json::json!({
            "global": { "ctrl-shift-d": "team-dash.open" },
            "mod:team-dash": { "r": "team-dash.refresh" }
        }))
        .expect("keys"),
    );
    write(&dir.join("team-dash/RECIPE.md"), "# Team Dash\n");
    commit_all(dir, "initial");
}

const FETCH_JS: &str = "import { exec } from \"herdr\";\nexport default { view() { exec(\"git\", [\"status\"]); fetch(\"https://example.com\"); return 'v3'; } };\n";

#[test]
fn update_requires_exactly_one_target() {
    let env = TestEnv::new();
    env.cmd()
        .arg("update")
        .assert()
        .failure()
        .stderr(predicate::str::contains("validation failed"));
    env.cmd()
        .args(["update", "safe-panel", "--all"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not both"));
}

#[test]
fn clean_update_advances_sha_files_and_lockfile() {
    let env = TestEnv::new();
    let src = env.source_repo();
    env.cmd()
        .args(["install", "team/safe-panel", "--skip-check"])
        .assert()
        .success();
    let old_sha = env.lock().installed[0].commit_sha.clone();

    let new_sha = upstream_edit(
        &src,
        "safe-panel/mods/safe-panel/main.js",
        "export default { view() { return 'v2'; } };\n",
    );
    let report = env.json(&["update", "safe-panel", "--skip-check"]);
    assert_eq!(report["updated"], Value::from(1));
    let p = &report["packages"][0];
    assert_eq!(p["status"], Value::from("updated"));
    assert_eq!(p["old_commit_sha"], Value::from(old_sha.as_str()));
    assert_eq!(p["new_commit_sha"], Value::from(new_sha.as_str()));
    let updated_files: Vec<String> = p["files_updated"]
        .as_array()
        .expect("files_updated")
        .iter()
        .map(|v| v.as_str().expect("path").replace('\\', "/"))
        .collect();
    assert_eq!(updated_files, vec!["mods/safe-panel/main.js"]);
    assert!(p["snapshot"].is_string());

    assert!(env.read("mods/safe-panel/main.js").contains("v2"));
    let lock = env.lock();
    let rec = lock.find("safe-panel", PackageKind::Mod).expect("record");
    assert_eq!(rec.commit_sha, new_sha);
    for mf in &rec.files {
        assert_eq!(
            mf.sha256,
            lockfile::sha256_file(&env.herdr_home.join(&mf.relative_path)).expect("hash")
        );
    }
    // A snapshot of the old version exists.
    let snaps = backup::list_snapshots(&env.backups_dir(), "safe-panel", PackageKind::Mod)
        .expect("list snapshots");
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].manifest.reason, "update");
}

#[test]
fn up_to_date_update_is_a_noop_without_snapshot() {
    let env = TestEnv::new();
    env.source_repo();
    env.cmd()
        .args(["install", "team/safe-panel", "--skip-check"])
        .assert()
        .success();
    let lock_before = fs::read_to_string(env.config_dir.join("lock.toml")).expect("lock");

    let report = env.json(&["update", "safe-panel", "--skip-check"]);
    assert_eq!(report["updated"], Value::from(0));
    assert_eq!(report["packages"][0]["status"], Value::from("up_to_date"));
    assert_eq!(
        fs::read_to_string(env.config_dir.join("lock.toml")).expect("lock"),
        lock_before
    );
    assert!(
        backup::list_snapshots(&env.backups_dir(), "safe-panel", PackageKind::Mod)
            .expect("list")
            .is_empty()
    );
    env.cmd()
        .args(["update", "safe-panel", "--skip-check"])
        .assert()
        .success()
        .stdout(predicate::str::contains("up to date"));
}

#[test]
fn drift_blocks_update_and_force_saves_snapshot_with_local_edits() {
    let env = TestEnv::new();
    let src = env.source_repo();
    env.cmd()
        .args(["install", "team/safe-panel", "--skip-check"])
        .assert()
        .success();
    let old_sha = env.lock().installed[0].commit_sha.clone();

    let main_rel = "mods/safe-panel/main.js";
    fs::write(env.herdr_home.join(main_rel), "// my local edit\n").expect("edit");
    write(
        &env.herdr_home.join("mods/safe-panel/notes.txt"),
        "untracked note\n",
    );
    upstream_edit(
        &src,
        "safe-panel/mods/safe-panel/main.js",
        "export default { view() { return 'v2'; } };\n",
    );

    env.cmd()
        .args(["update", "safe-panel", "--skip-check"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("local modifications")
                .and(predicate::str::contains("main.js")),
        );
    assert_eq!(env.read(main_rel), "// my local edit\n");
    assert_eq!(env.lock().installed[0].commit_sha, old_sha);

    env.cmd()
        .args(["update", "safe-panel", "--skip-check", "--force"])
        .assert()
        .success();
    assert!(env.read(main_rel).contains("v2"));
    // Untracked files are cleaned when forced, but backed up first.
    assert!(!env.herdr_home.join("mods/safe-panel/notes.txt").exists());

    let snaps =
        backup::list_snapshots(&env.backups_dir(), "safe-panel", PackageKind::Mod).expect("list");
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].manifest.reason, "force-update");
    assert_eq!(snaps[0].manifest.record.commit_sha, old_sha);
    assert_eq!(
        fs::read_to_string(snaps[0].dir.join("files").join(main_rel)).expect("backup"),
        "// my local edit\n"
    );
    assert_eq!(
        fs::read_to_string(snaps[0].dir.join("files/mods/safe-panel/notes.txt")).expect("note"),
        "untracked note\n"
    );

    // Rollback after `update --force` restores the user's local edits and old lock state.
    env.cmd()
        .args(["rollback", "safe-panel"])
        .assert()
        .success();
    assert_eq!(env.read(main_rel), "// my local edit\n");
    assert_eq!(env.read("mods/safe-panel/notes.txt"), "untracked note\n");
    assert_eq!(env.lock().installed[0].commit_sha, old_sha);
}

#[test]
fn capability_diff_prompts_only_for_new_capabilities() {
    let env = TestEnv::new();
    let src = env.source_repo();
    env.cmd()
        .args(["install", "team/exec-mod", "--skip-check", "--yes"])
        .assert()
        .success();

    // Same capability set: updates cleanly without --yes, even non-interactively.
    upstream_edit(
        &src,
        "exec-mod/mods/exec-mod/main.js",
        "import { exec } from \"herdr\";\nexport default { view() { exec(\"git\", [\"log\"]); return 'v2'; } };\n",
    );
    env.cmd()
        .args(["update", "exec-mod", "--skip-check"])
        .assert()
        .success();
    assert!(env.read("mods/exec-mod/main.js").contains("v2"));

    // A newly added capability blocks without --yes.
    let sha3 = upstream_edit(&src, "exec-mod/mods/exec-mod/main.js", FETCH_JS);
    env.cmd()
        .args(["update", "exec-mod", "--skip-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--yes"));
    assert!(env.read("mods/exec-mod/main.js").contains("v2"));
    assert_ne!(env.lock().installed[0].commit_sha, sha3);

    // --dry-run never prompts and reports the new capability.
    let dry = env.json(&["update", "exec-mod", "--skip-check", "--dry-run"]);
    assert_eq!(dry["packages"][0]["status"], Value::from("would_update"));
    assert_eq!(
        dry["packages"][0]["new_capabilities"],
        serde_json::json!(["network_fetch"])
    );
    assert!(env.read("mods/exec-mod/main.js").contains("v2"));

    env.cmd()
        .args(["update", "exec-mod", "--skip-check", "--yes"])
        .assert()
        .success();
    assert!(env.read("mods/exec-mod/main.js").contains("v3"));
    let lock = env.lock();
    let rec = lock.find("exec-mod", PackageKind::Mod).expect("record");
    assert_eq!(rec.commit_sha, sha3);
    assert!(rec.audited_capabilities.contains(&CapabilityKind::Exec));
    assert!(
        rec.audited_capabilities
            .contains(&CapabilityKind::NetworkFetch)
    );
}

#[test]
fn update_preserves_as_rename_and_reconciles_keys_with_rollback() {
    let env = TestEnv::new();
    let src = env.source_repo();
    env.cmd()
        .args([
            "install",
            "team/team-dash",
            "--as",
            "custom-dash",
            "--skip-check",
            "--yes",
        ])
        .assert()
        .success();
    let old_keys = env.keys();
    let old_sha = env.lock().installed[0].commit_sha.clone();
    assert_eq!(
        old_keys["mod:custom-dash"]["r"],
        Value::from("custom-dash.refresh")
    );

    upstream_edit(
        &src,
        "team-dash/mods/team-dash/main.js",
        "function go() { run(\"team-dash.open\"); } // v2\n",
    );
    write(
        &src.join("team-dash/keys.json"),
        &serde_json::to_string_pretty(&serde_json::json!({
            "global": { "ctrl-shift-d": "team-dash.open" },
            "mod:team-dash": { "x": "team-dash.extra" }
        }))
        .expect("keys"),
    );
    commit_all(&src, "change keys");

    // New keybinding requires confirmation.
    env.cmd()
        .args(["update", "custom-dash", "--skip-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("keybinding"));

    let report = env.json(&["update", "custom-dash", "--skip-check", "--yes"]);
    let p = &report["packages"][0];
    assert_eq!(p["installed_as"], Value::from("custom-dash"));
    assert_eq!(p["name"], Value::from("team-dash"));

    assert!(env.herdr_home.join("layouts/custom-dash.json").is_file());
    assert!(!env.herdr_home.join("layouts/team-dash.json").exists());
    assert!(!env.herdr_home.join("mods/team-dash").exists());
    let js = env.read("mods/custom-dash/main.js");
    assert!(js.contains("v2") && js.contains("custom-dash.open"), "{js}");
    let layout: Value = serde_json::from_str(&env.read("layouts/custom-dash.json")).expect("json");
    assert_eq!(layout["content"]["mod"], Value::from("custom-dash"));

    let keys = env.keys();
    assert_eq!(
        keys["global"]["ctrl-shift-d"],
        Value::from("custom-dash.open")
    );
    assert_eq!(
        keys["mod:custom-dash"]["x"],
        Value::from("custom-dash.extra")
    );
    assert!(keys["mod:custom-dash"].get("r").is_none());

    let lock = env.lock();
    let rec = lock.find("custom-dash", PackageKind::Layout).expect("rec");
    assert_eq!(rec.name, "team-dash");
    assert_ne!(rec.commit_sha, old_sha);

    // Roll everything back: files, keys.json and lock.toml.
    env.cmd()
        .args(["rollback", "custom-dash"])
        .assert()
        .success();
    assert!(env.read("mods/custom-dash/main.js").contains("v1"));
    assert_eq!(env.keys(), old_keys);
    let lock = env.lock();
    assert_eq!(
        lock.find("custom-dash", PackageKind::Layout)
            .expect("rec")
            .commit_sha,
        old_sha
    );
}

#[test]
fn update_all_and_dry_run() {
    let env = TestEnv::new();
    let src = env.source_repo();
    env.cmd()
        .args(["install", "team/safe-panel", "--skip-check"])
        .assert()
        .success();
    env.cmd()
        .args(["install", "team/exec-mod", "--skip-check", "--yes"])
        .assert()
        .success();
    upstream_edit(
        &src,
        "safe-panel/mods/safe-panel/main.js",
        "export default { view() { return 'v2'; } };\n",
    );
    upstream_edit(
        &src,
        "exec-mod/mods/exec-mod/main.js",
        "import { exec } from \"herdr\";\nexport default { view() { exec(\"git\", [\"log\"]); return 'v2'; } };\n",
    );

    let lock_before = fs::read_to_string(env.config_dir.join("lock.toml")).expect("lock");
    let dry = env.json(&["update", "--all", "--skip-check", "--dry-run"]);
    assert_eq!(dry["dry_run"], Value::Bool(true));
    assert_eq!(dry["updated"], Value::from(2));
    assert!(env.read("mods/safe-panel/main.js").contains("v1"));
    assert!(env.read("mods/exec-mod/main.js").contains("v1"));
    assert_eq!(
        fs::read_to_string(env.config_dir.join("lock.toml")).expect("lock"),
        lock_before
    );
    assert!(!env.backups_dir().exists());

    let report = env.json(&["update", "--all", "--skip-check"]);
    assert_eq!(report["updated"], Value::from(2));
    let names: Vec<&str> = report["packages"]
        .as_array()
        .expect("array")
        .iter()
        .map(|p| p["installed_as"].as_str().expect("name"))
        .collect();
    assert_eq!(names, vec!["exec-mod", "safe-panel"]);
    assert!(env.read("mods/safe-panel/main.js").contains("v2"));
    assert!(env.read("mods/exec-mod/main.js").contains("v2"));
}

#[test]
fn rollback_dry_run_no_backup_and_after_remove() {
    let env = TestEnv::new();
    let src = env.source_repo();
    env.cmd()
        .args(["install", "team/safe-panel", "--skip-check"])
        .assert()
        .success();

    env.cmd()
        .args(["rollback", "safe-panel"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("no backup snapshot"));

    let old_sha = env.lock().installed[0].commit_sha.clone();
    upstream_edit(
        &src,
        "safe-panel/mods/safe-panel/main.js",
        "export default { view() { return 'v2'; } };\n",
    );
    env.cmd()
        .args(["update", "safe-panel", "--skip-check"])
        .assert()
        .success();

    let dry = env.json(&["rollback", "safe-panel", "--dry-run"]);
    assert_eq!(dry["dry_run"], Value::Bool(true));
    assert_eq!(dry["restored_commit_sha"], Value::from(old_sha.as_str()));
    assert!(
        dry["restored_files"]
            .as_array()
            .expect("files")
            .iter()
            .any(|v| v
                .as_str()
                .is_some_and(|s| s.replace('\\', "/") == "mods/safe-panel/main.js"))
    );
    assert!(env.read("mods/safe-panel/main.js").contains("v2"));

    let report = env.json(&["rollback", "safe-panel"]);
    assert_eq!(report["dry_run"], Value::Bool(false));
    assert_eq!(report["restored_commit_sha"], Value::from(old_sha.as_str()));
    assert!(env.read("mods/safe-panel/main.js").contains("v1"));
    assert_eq!(env.lock().installed[0].commit_sha, old_sha);

    // Simulate `remove --force`: snapshot, delete files and drop the lock record.
    let lock = env.lock();
    let rec = lock
        .find("safe-panel", PackageKind::Mod)
        .expect("rec")
        .clone();
    backup::create_snapshot(
        &env.backups_dir(),
        &env.herdr_home,
        &rec,
        &[],
        "force-remove",
    )
    .expect("snapshot");
    fs::remove_dir_all(env.herdr_home.join("mods/safe-panel")).expect("rm mod");
    let mut lock = env.lock();
    lock.remove("safe-panel", PackageKind::Mod);
    lockfile::save(&env.config_dir.join("lock.toml"), &lock).expect("save lock");
    assert!(env.lock().installed.is_empty());

    env.cmd()
        .args(["rollback", "safe-panel"])
        .assert()
        .success();
    assert!(env.read("mods/safe-panel/main.js").contains("v1"));
    assert_eq!(env.lock().installed[0].installed_as, "safe-panel");
    assert_eq!(env.lock().installed[0].commit_sha, old_sha);
}
