use std::fs;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

#[test]
fn help_lists_core_subcommands() {
    cargo_bin_cmd!("shepherd")
        .arg("--help")
        .assert()
        .success()
        .stdout(
            predicate::str::contains("config")
                .and(predicate::str::contains("repo"))
                .and(predicate::str::contains("repo-init"))
                .and(predicate::str::contains("list"))
                .and(predicate::str::contains("inspect"))
                .and(predicate::str::contains("install"))
                .and(predicate::str::contains("update"))
                .and(predicate::str::contains("rollback"))
                .and(predicate::str::contains("remove"))
                .and(predicate::str::contains("status"))
                .and(predicate::str::contains("diff"))
                .and(predicate::str::contains("export"))
                .and(predicate::str::contains("validate"))
                .and(predicate::str::contains("doctor")),
        );
}

#[test]
fn version_prints_package_version() {
    cargo_bin_cmd!("shepherd")
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("shepherd 0.1.0"));
}

#[test]
fn doctor_json_succeeds_with_isolated_dirs() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");
    let missing_sys = config_dir.path().join("missing-system.toml");

    let installed_json = r#"{
        "layout:main": { "json": "abc123" },
        "agents": { "main.js": "def456" }
    }"#;
    fs::write(herdr_home.path().join("installed.json"), installed_json)
        .expect("write installed.json");

    let output = cargo_bin_cmd!("shepherd")
        .args([
            "doctor",
            "--herdr-home",
            herdr_home.path().to_str().expect("utf8 path"),
            "--config-dir",
            config_dir.path().to_str().expect("utf8 path"),
            "--system-config",
            missing_sys.to_str().expect("utf8 path"),
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let report: Value = serde_json::from_slice(&output).expect("parse doctor json");
    assert_eq!(report["herdr_home_exists"], Value::Bool(true));
    assert_eq!(report["installed_json_exists"], Value::Bool(true));
    assert_eq!(report["system_config_exists"], Value::Bool(false));
    assert_eq!(report["shipped_layouts"], Value::from(1));
    assert_eq!(report["shipped_mods"], Value::from(1));
    assert_eq!(report["github_host"], Value::from("github.com"));
    assert_eq!(report["git_protocol"], Value::from("ssh"));
    assert_eq!(report["git"]["available"], Value::Bool(true));
}

#[test]
fn unimplemented_subcommand_reports_clear_error() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");
    let missing_sys = config_dir.path().join("missing-system.toml");

    cargo_bin_cmd!("shepherd")
        .args([
            "status",
            "--herdr-home",
            herdr_home.path().to_str().expect("utf8 path"),
            "--config-dir",
            config_dir.path().to_str().expect("utf8 path"),
            "--system-config",
            missing_sys.to_str().expect("utf8 path"),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not yet implemented"));
}

#[test]
fn config_lifecycle_works_end_to_end() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");
    let missing_sys = config_dir.path().join("missing-system.toml");
    let herdr_arg = herdr_home.path().to_str().expect("utf8 path");
    let config_arg = config_dir.path().to_str().expect("utf8 path");
    let sys_arg = missing_sys.to_str().expect("utf8 path");

    // 1. config path before init
    let path_out = cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "path",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let path_json: Value = serde_json::from_slice(&path_out).expect("parse path json");
    assert_eq!(path_json["exists"], Value::Bool(false));
    assert!(
        path_json["path"]
            .as_str()
            .expect("path str")
            .ends_with("config.toml")
    );

    // 2. config init with --default-repo
    cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "init",
            "--default-repo",
            "acme/herdr-packages",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
        ])
        .assert()
        .success();

    // 3. config init without --force fails when config exists
    cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "init",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));

    // 4. config get default_repo
    cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "get",
            "default_repo",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("acme/herdr-packages"));

    // 5. config set with kebab-case alias
    cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "set",
            "default-repo",
            "acme/central-herdr",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
        ])
        .assert()
        .success();

    // 6. config show --json
    let show_out = cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "show",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let show_json: Value = serde_json::from_slice(&show_out).expect("parse show json");
    assert_eq!(
        show_json["config"]["default_repo"],
        Value::from("acme/central-herdr")
    );

    // 7. doctor --json reflects config_exists and default_repo
    let doctor_out = cargo_bin_cmd!("shepherd")
        .args([
            "doctor",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doctor_json: Value = serde_json::from_slice(&doctor_out).expect("parse doctor json");
    assert_eq!(doctor_json["config_exists"], Value::Bool(true));
    assert_eq!(
        doctor_json["default_repo"],
        Value::from("acme/central-herdr")
    );

    // 8. config unset default_repo
    cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "unset",
            "default_repo",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
        ])
        .assert()
        .success();

    let get_out = cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "get",
            "default_repo",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let get_json: Value = serde_json::from_slice(&get_out).expect("parse get json");
    assert_eq!(get_json["value"], Value::Null);
}

#[test]
fn config_set_rejects_unknown_key() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");
    let missing_sys = config_dir.path().join("missing-system.toml");

    cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "set",
            "nonexistent_key",
            "val",
            "--config-dir",
            config_dir.path().to_str().expect("utf8 path"),
            "--herdr-home",
            herdr_home.path().to_str().expect("utf8 path"),
            "--system-config",
            missing_sys.to_str().expect("utf8 path"),
        ])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("unknown config key")
                .and(predicate::str::contains("default_repo")),
        );
}

#[test]
fn config_layers_system_and_user_policies() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");
    let sys_file = config_dir.path().join("system-config.toml");

    fs::write(
        &sys_file,
        r#"
version = 1
default_repo = "acme/corp-herdr"
github_host = "github.acme.com"
git_protocol = "https"
allowed_orgs = ["acme"]
"#,
    )
    .expect("write system config");

    let herdr_arg = herdr_home.path().to_str().expect("utf8 path");
    let config_arg = config_dir.path().to_str().expect("utf8 path");
    let sys_arg = sys_file.to_str().expect("utf8 path");

    // User overrides default_repo and attempts to loosen allowed_orgs
    cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "set",
            "default_repo",
            "acme/team-herdr",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
        ])
        .assert()
        .success();

    cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "set",
            "allowed_orgs",
            "external-org",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
        ])
        .assert()
        .success();

    let show_out = cargo_bin_cmd!("shepherd")
        .args([
            "config",
            "show",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
            "--system-config",
            sys_arg,
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let show_json: Value = serde_json::from_slice(&show_out).expect("parse show json");
    assert_eq!(show_json["system_config_exists"], Value::Bool(true));
    assert_eq!(
        show_json["config"]["default_repo"],
        Value::from("acme/team-herdr")
    );
    assert_eq!(
        show_json["config"]["github_host"],
        Value::from("github.acme.com")
    );
    assert_eq!(show_json["config"]["git_protocol"], Value::from("https"));
    assert_eq!(
        show_json["config"]["allowed_orgs"],
        serde_json::json!(["acme"])
    );
}

#[test]
fn repo_init_collection_and_example_work() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("company-herdr");
    let repo_arg = repo_dir.to_str().expect("utf8 path");

    let out = cargo_bin_cmd!("shepherd")
        .args(["repo-init", repo_arg, "--with-example", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    let json: Value = serde_json::from_slice(&out).expect("parse repo-init json");
    assert_eq!(json["kind"], Value::from("collection"));
    assert_eq!(json["name"], Value::from("company-herdr"));
    assert_eq!(json["git_initialized"], Value::Bool(true));

    assert!(repo_dir.join(".git").is_dir());
    assert!(repo_dir.join(".gitignore").is_file());
    assert!(repo_dir.join("README.md").is_file());
    assert!(
        repo_dir
            .join("example-panel/mods/example-panel/mod.json")
            .is_file()
    );
    assert!(
        repo_dir
            .join("example-panel/mods/example-panel/main.js")
            .is_file()
    );
    assert!(repo_dir.join("example-panel/RECIPE.md").is_file());

    // Re-running without --force fails safely
    cargo_bin_cmd!("shepherd")
        .args(["repo-init", repo_arg])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));

    // Re-running with --force succeeds
    cargo_bin_cmd!("shepherd")
        .args(["repo-init", repo_arg, "--force", "--no-git"])
        .assert()
        .success();
}

#[test]
fn repo_init_layout_and_mod_kinds_produce_valid_json() {
    let tmp = TempDir::new().expect("tempdir");

    let layout_dir = tmp.path().join("layout-repo");
    cargo_bin_cmd!("shepherd")
        .args([
            "repo-init",
            layout_dir.to_str().expect("utf8 path"),
            "--kind",
            "layout",
            "--name",
            "acme-dash",
            "--no-git",
        ])
        .assert()
        .success();

    let layout_raw =
        fs::read_to_string(layout_dir.join("layouts/acme-dash.json")).expect("read layout");
    let layout_json: Value = serde_json::from_str(&layout_raw).expect("valid layout json");
    assert_eq!(layout_json["id"], Value::from("root"));

    let layout_mod_raw =
        fs::read_to_string(layout_dir.join("mods/acme-dash/mod.json")).expect("read layout mod");
    let _: Value = serde_json::from_str(&layout_mod_raw).expect("valid mod.json");

    let mod_dir = tmp.path().join("mod-repo");
    cargo_bin_cmd!("shepherd")
        .args([
            "repo-init",
            mod_dir.to_str().expect("utf8 path"),
            "--kind",
            "mod",
            "--name",
            "pr-badge",
            "--no-git",
        ])
        .assert()
        .success();

    assert!(mod_dir.join("mods/pr-badge/mod.json").is_file());
    assert!(mod_dir.join("mods/pr-badge/main.js").is_file());
    assert!(mod_dir.join("RECIPE.md").is_file());
}

#[test]
fn repo_init_rejects_invalid_name() {
    let tmp = TempDir::new().expect("tempdir");
    let repo_dir = tmp.path().join("bad-repo");

    cargo_bin_cmd!("shepherd")
        .args([
            "repo-init",
            repo_dir.to_str().expect("utf8 path"),
            "--name",
            "../evil",
            "--no-git",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid package name"));
}
