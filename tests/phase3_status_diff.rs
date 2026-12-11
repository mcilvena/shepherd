use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

struct TestEnv {
    tmp: TempDir,
    herdr_home: PathBuf,
    config_dir: PathBuf,
    system_config: PathBuf,
}

impl TestEnv {
    fn new() -> Self {
        let tmp = TempDir::new().expect("create temp root");
        let herdr_home = tmp.path().join("herdr-home");
        let config_dir = tmp.path().join("shepherd-config");
        fs::create_dir_all(&herdr_home).expect("create herdr home");
        let system_config = tmp.path().join("missing-system.toml");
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

    fn write_installed_json(&self) {
        fs::write(
            self.herdr_home.join("installed.json"),
            r#"{ "agents": { "main.js": "abc" }, "layout:main": { "json": "def" } }"#,
        )
        .expect("write installed.json");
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

fn commit_all(dir: &Path, message: &str) {
    if !dir.join(".git").exists() {
        git(dir, &["init", "-q"]);
    }
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", message]);
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().expect("parent dir")).expect("create parent dirs");
    fs::write(path, content).expect("write file");
}

fn make_collection_repo(dir: &Path) {
    write(
        &dir.join("dash/layouts/dash.json"),
        r#"{
  "id": "root",
  "content": { "mod": "dash-panel" },
  "children": [
    { "content": { "mod": "pr-badge" } },
    { "content": { "mod": "agents" } }
  ]
}"#,
    );
    write(
        &dir.join("dash/mods/dash-panel/mod.json"),
        r#"{ "name": "dash-panel", "version": "1.0.0", "entry": "main.js" }"#,
    );
    write(
        &dir.join("dash/mods/dash-panel/main.js"),
        "export default function () {\n  return 'panel-v1';\n}\n",
    );

    write(
        &dir.join("pr-badge/mods/pr-badge/mod.json"),
        r#"{ "name": "pr-badge", "version": "1.0.0", "entry": "main.js" }"#,
    );
    write(
        &dir.join("pr-badge/mods/pr-badge/main.js"),
        "export default function () {\n  return 'badge-v1';\n}\n",
    );
    write(
        &dir.join("pr-badge/mods/pr-badge/helper.js"),
        "export const v = 1;\n",
    );

    commit_all(dir, "initial commit");
}

fn setup_bare_remote_and_sync(env: &TestEnv, work_repo: &Path, bare_repo: &Path, alias: &str) {
    git(
        env.root(),
        &[
            "clone",
            "--bare",
            work_repo.to_str().expect("utf8"),
            bare_repo.to_str().expect("utf8"),
        ],
    );
    let url = format!("file://{}", bare_repo.display());
    env.cmd()
        .args(["repo", "add", &url, "--alias", alias])
        .assert()
        .success();
    env.cmd().args(["repo", "sync", alias]).assert().success();
}

#[test]
fn status_handles_empty_lockfile_and_missing_herdr_home() {
    let env = TestEnv::new();

    // Empty lockfile succeeds cleanly in both text and JSON modes.
    env.cmd()
        .args(["status"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "No Shepherd-managed packages installed.",
        ));

    let json = env.json(&["status"]);
    assert_eq!(json["total_packages"], 0);
    assert_eq!(json["clean_packages"], 0);
    assert_eq!(json["drifted_packages"], 0);
    assert_eq!(json["updates_available"], 0);
    assert_eq!(json["packages"].as_array().map(Vec::len), Some(0));

    // Missing herdr_home returns HerdrHomeNotFound.
    let missing_home = env.root().join("does-not-exist");
    cargo_bin_cmd!("shepherd")
        .args([
            "status",
            "--herdr-home",
            missing_home.to_str().expect("utf8"),
            "--config-dir",
            env.config_dir.to_str().expect("utf8"),
            "--system-config",
            env.system_config.to_str().expect("utf8"),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("herdr home directory not found"));
}

#[test]
fn status_reports_clean_drift_and_ignores_herdr_generated_files() {
    let env = TestEnv::new();
    env.write_installed_json();
    let work_repo = env.root().join("work-repo");
    let bare_repo = env.root().join("bare-repo.git");
    make_collection_repo(&work_repo);
    setup_bare_remote_and_sync(&env, &work_repo, &bare_repo, "team");

    env.cmd()
        .args(["install", "team/dash", "--skip-check", "--yes"])
        .assert()
        .success();

    // Write Herdr-generated files inside the managed mod directories; they must be ignored.
    write(
        &env.herdr_home.join("mods/pr-badge/jsconfig.json"),
        "{ \"compilerOptions\": {} }\n",
    );
    write(
        &env.herdr_home.join("mods/pr-badge/herdr.d.ts"),
        "declare module 'herdr';\n",
    );
    write(
        &env.herdr_home.join("mods/dash-panel/gpui-kit.d.ts"),
        "declare module 'gpui-kit';\n",
    );

    let clean_json = env.json(&["status"]);
    assert_eq!(clean_json["total_packages"], 2);
    assert_eq!(clean_json["clean_packages"], 2);
    assert_eq!(clean_json["drifted_packages"], 0);
    assert_eq!(clean_json["updates_available"], 0);

    let pkgs = clean_json["packages"].as_array().expect("packages array");
    let pr_badge = pkgs
        .iter()
        .find(|p| p["installed_as"] == "pr-badge")
        .expect("pr-badge status");
    assert_eq!(pr_badge["explicit"], false);
    assert_eq!(pr_badge["dependents"], serde_json::json!(["dash"]));
    assert_eq!(pr_badge["upstream_status"], "up_to_date");
    assert_eq!(pr_badge["clean"], true);

    // Introduce modified, missing, and untracked drift.
    write(
        &env.herdr_home.join("mods/pr-badge/main.js"),
        "export default function () {\n  return 'badge-local-edit';\n}\n",
    );
    fs::remove_file(env.herdr_home.join("mods/pr-badge/helper.js")).expect("remove helper.js");
    write(
        &env.herdr_home.join("mods/pr-badge/notes.txt"),
        "untracked local note\n",
    );

    let drifted_json = env.json(&["status"]);
    assert_eq!(drifted_json["clean_packages"], 1);
    assert_eq!(drifted_json["drifted_packages"], 1);
    let pr_badge = drifted_json["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["installed_as"] == "pr-badge")
        .expect("pr-badge");
    assert_eq!(pr_badge["clean"], false);
    assert_eq!(pr_badge["modified_count"], 1);
    assert_eq!(pr_badge["missing_count"], 1);
    assert_eq!(pr_badge["untracked_count"], 1);

    env.cmd().args(["status"]).assert().success().stdout(
        predicate::str::contains("pr-badge")
            .and(predicate::str::contains("dependency, required by: dash"))
            .and(predicate::str::contains(
                "1 modified, 1 missing, 1 untracked",
            ))
            .and(predicate::str::contains(format!(
                "modified: {}",
                Path::new("mods").join("pr-badge").join("main.js").display()
            )))
            .and(predicate::str::contains(format!(
                "missing: {}",
                Path::new("mods")
                    .join("pr-badge")
                    .join("helper.js")
                    .display()
            )))
            .and(predicate::str::contains(format!(
                "untracked: {}",
                Path::new("mods")
                    .join("pr-badge")
                    .join("notes.txt")
                    .display()
            ))),
    );
}

#[test]
fn status_detects_update_available_after_upstream_commit_and_repo_sync() {
    let env = TestEnv::new();
    env.write_installed_json();
    let work_repo = env.root().join("work-repo");
    let bare_repo = env.root().join("bare-repo.git");
    make_collection_repo(&work_repo);
    setup_bare_remote_and_sync(&env, &work_repo, &bare_repo, "team");

    env.cmd()
        .args(["install", "team/pr-badge", "--skip-check", "--yes"])
        .assert()
        .success();

    // Push a new commit to the bare remote.
    write(
        &work_repo.join("pr-badge/mods/pr-badge/main.js"),
        "export default function () {\n  return 'badge-v2';\n}\n",
    );
    commit_all(&work_repo, "v2 upstream");
    git(
        &work_repo,
        &["push", bare_repo.to_str().expect("utf8"), "HEAD:main"],
    );

    // Before repo sync, local cache still matches installed commit (status is read-only).
    let before_sync = env.json(&["status"]);
    assert_eq!(before_sync["updates_available"], 0);
    assert_eq!(before_sync["packages"][0]["upstream_status"], "up_to_date");

    // After repo sync, status detects update_available without network access.
    env.cmd().args(["repo", "sync", "team"]).assert().success();
    let after_sync = env.json(&["status"]);
    assert_eq!(after_sync["updates_available"], 1);
    assert_eq!(
        after_sync["packages"][0]["upstream_status"],
        "update_available"
    );

    env.cmd()
        .args(["status"])
        .assert()
        .success()
        .stdout(predicate::str::contains("update available ->"));
}

#[test]
fn status_reports_pinned_and_ad_hoc_upstream_statuses() {
    let env = TestEnv::new();
    env.write_installed_json();
    let work_repo = env.root().join("work-repo");
    let bare_repo = env.root().join("bare-repo.git");
    make_collection_repo(&work_repo);
    setup_bare_remote_and_sync(&env, &work_repo, &bare_repo, "team");
    let first_sha = git(&work_repo, &["rev-parse", "HEAD"]);

    // Install pinned by commit SHA.
    env.cmd()
        .args([
            "install",
            "team/pr-badge",
            "--ref",
            &first_sha,
            "--skip-check",
            "--yes",
        ])
        .assert()
        .success();

    // Install another package ad-hoc from a separate local repo not in config.toml.
    let adhoc_repo = env.root().join("adhoc-repo");
    write(
        &adhoc_repo.join("mods/solo/mod.json"),
        r#"{ "name": "solo", "version": "1.0.0", "entry": "main.js" }"#,
    );
    write(&adhoc_repo.join("mods/solo/main.js"), "export default 1;\n");
    commit_all(&adhoc_repo, "adhoc init");
    let adhoc_spec = format!("file://{}:solo", adhoc_repo.display());
    env.cmd()
        .args(["install", &adhoc_spec, "--skip-check", "--yes"])
        .assert()
        .success();

    let report = env.json(&["status"]);
    let pkgs = report["packages"].as_array().expect("packages");
    let pinned = pkgs
        .iter()
        .find(|p| p["installed_as"] == "pr-badge")
        .expect("pr-badge");
    assert_eq!(pinned["upstream_status"], "pinned");

    let adhoc = pkgs
        .iter()
        .find(|p| p["installed_as"] == "solo")
        .expect("solo");
    assert_eq!(adhoc["upstream_status"], "ad_hoc");
}

#[test]
fn diff_emits_unified_hunks_and_json_for_modified_missing_and_untracked_files() {
    let env = TestEnv::new();
    env.write_installed_json();
    let work_repo = env.root().join("work-repo");
    let bare_repo = env.root().join("bare-repo.git");
    make_collection_repo(&work_repo);
    setup_bare_remote_and_sync(&env, &work_repo, &bare_repo, "team");

    env.cmd()
        .args(["install", "team/pr-badge", "--skip-check", "--yes"])
        .assert()
        .success();

    // Clean diff first.
    env.cmd()
        .args(["diff", "pr-badge"])
        .assert()
        .success()
        .stdout(predicate::str::contains("No local modifications."));
    let clean_json = env.json(&["diff", "pr-badge"]);
    assert_eq!(clean_json["clean"], true);
    assert_eq!(clean_json["files"].as_array().map(Vec::len), Some(0));

    // Modify, delete, and add untracked file.
    write(
        &env.herdr_home.join("mods/pr-badge/main.js"),
        "export default function () {\n  return 'badge-edited';\n}\n",
    );
    fs::remove_file(env.herdr_home.join("mods/pr-badge/helper.js")).expect("remove helper.js");
    write(
        &env.herdr_home.join("mods/pr-badge/extra.js"),
        "export const extra = true;\n",
    );

    env.cmd()
        .args(["diff", "pr-badge"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("--- a/mods/pr-badge/main.js")
                .and(predicate::str::contains("+++ b/mods/pr-badge/main.js"))
                .and(predicate::str::contains("-  return 'badge-v1';"))
                .and(predicate::str::contains("+  return 'badge-edited';"))
                .and(predicate::str::contains("--- a/mods/pr-badge/helper.js"))
                .and(predicate::str::contains("+++ /dev/null"))
                .and(predicate::str::contains("-export const v = 1;"))
                .and(predicate::str::contains("--- /dev/null"))
                .and(predicate::str::contains("+++ b/mods/pr-badge/extra.js"))
                .and(predicate::str::contains("+export const extra = true;")),
        );

    let diff_json = env.json(&["diff", "pr-badge"]);
    assert_eq!(diff_json["clean"], false);
    assert_eq!(diff_json["baseline_available"], true);
    assert_eq!(diff_json["files"].as_array().map(Vec::len), Some(3));
}

#[test]
fn diff_reconstructs_as_renamed_package_baseline_accurately() {
    let env = TestEnv::new();
    env.write_installed_json();
    let work_repo = env.root().join("work-repo");
    let bare_repo = env.root().join("bare-repo.git");
    make_collection_repo(&work_repo);
    setup_bare_remote_and_sync(&env, &work_repo, &bare_repo, "team");

    env.cmd()
        .args([
            "install",
            "team/pr-badge",
            "--as",
            "custom-badge",
            "--skip-check",
            "--yes",
        ])
        .assert()
        .success();

    // Clean immediately after `--as` install.
    let clean = env.json(&["diff", "custom-badge"]);
    assert_eq!(clean["clean"], true);
    assert_eq!(clean["name"], "pr-badge");
    assert_eq!(clean["installed_as"], "custom-badge");

    // Edit the renamed file; baseline reconstruction must rewrite `pr-badge` -> `custom-badge`
    // so only our edit shows up in the diff.
    write(
        &env.herdr_home.join("mods/custom-badge/main.js"),
        "export default function () {\n  return 'custom-edit';\n}\n",
    );

    env.cmd()
        .args(["diff", "custom-badge"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("custom-badge (from pr-badge)")
                .and(predicate::str::contains("--- a/mods/custom-badge/main.js"))
                .and(predicate::str::contains("+++ b/mods/custom-badge/main.js"))
                .and(predicate::str::contains("-  return 'badge-v1';"))
                .and(predicate::str::contains("+  return 'custom-edit';")),
        );
}

#[test]
fn diff_supports_layout_and_mod_disambiguation_and_uncached_fallback() {
    let env = TestEnv::new();
    env.write_installed_json();

    let repo_a = env.root().join("repo-a");
    write(
        &repo_a.join("layouts/twin.json"),
        r#"{ "id": "root", "content": { "mod": "agents" } }"#,
    );
    commit_all(&repo_a, "layout twin");
    let bare_a = env.root().join("bare-a.git");
    setup_bare_remote_and_sync(&env, &repo_a, &bare_a, "repoa");

    let repo_b = env.root().join("repo-b");
    write(
        &repo_b.join("mods/twin/mod.json"),
        r#"{ "name": "twin", "version": "1.0.0", "entry": "main.js" }"#,
    );
    write(&repo_b.join("mods/twin/main.js"), "export default 1;\n");
    commit_all(&repo_b, "mod twin");
    let bare_b = env.root().join("bare-b.git");
    setup_bare_remote_and_sync(&env, &repo_b, &bare_b, "repob");

    env.cmd()
        .args(["install", "repoa/twin", "--skip-check", "--yes"])
        .assert()
        .success();
    env.cmd()
        .args(["install", "repob/twin", "--skip-check", "--yes"])
        .assert()
        .success();

    // Modify both so both have drift.
    write(
        &env.herdr_home.join("layouts/twin.json"),
        r#"{ "id": "root", "content": { "mod": "agents" }, "edited": true }"#,
    );
    write(
        &env.herdr_home.join("mods/twin/main.js"),
        "export default 2;\n",
    );

    // Bare `twin` is ambiguous.
    env.cmd().args(["diff", "twin"]).assert().failure().stderr(
        predicate::str::contains("ambiguous")
            .and(predicate::str::contains("layout:twin"))
            .and(predicate::str::contains("mod:twin")),
    );

    // Qualified `layout:twin` and `mod:twin` succeed.
    env.cmd()
        .args(["diff", "layout:twin"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--- a/layouts/twin.json"));
    env.cmd()
        .args(["diff", "mod:twin"])
        .assert()
        .success()
        .stdout(predicate::str::contains("--- a/mods/twin/main.js"));

    // Remove repo cache for `repob` and verify clear hash/status fallback.
    fs::remove_dir_all(env.config_dir.join("cache/repos/repob")).expect("remove repob cache");
    let fallback_json = env.json(&["diff", "mod:twin"]);
    assert_eq!(fallback_json["baseline_available"], false);
    assert!(fallback_json["files"][0]["unified_diff"].is_null());
    assert!(
        fallback_json["files"][0]["note"]
            .as_str()
            .unwrap_or_default()
            .contains("not cached")
    );
    env.cmd()
        .args(["diff", "mod:twin"])
        .assert()
        .success()
        .stdout(predicate::str::contains("expected=").and(predicate::str::contains("actual=")));
}
