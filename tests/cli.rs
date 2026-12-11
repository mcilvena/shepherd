use std::fs;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

#[test]
fn help_lists_core_subcommands() {
    cargo_bin_cmd!("shepard")
        .arg("--help")
        .assert()
        .success()
        .stdout(
            predicate::str::contains("config")
                .and(predicate::str::contains("repo"))
                .and(predicate::str::contains("list"))
                .and(predicate::str::contains("inspect"))
                .and(predicate::str::contains("install"))
                .and(predicate::str::contains("update"))
                .and(predicate::str::contains("remove"))
                .and(predicate::str::contains("status"))
                .and(predicate::str::contains("doctor")),
        );
}

#[test]
fn version_prints_package_version() {
    cargo_bin_cmd!("shepard")
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("shepard 0.1.0"));
}

#[test]
fn doctor_json_succeeds_with_isolated_dirs() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");

    let installed_json = r#"{
        "layout:main": { "json": "abc123" },
        "agents": { "main.js": "def456" }
    }"#;
    fs::write(herdr_home.path().join("installed.json"), installed_json)
        .expect("write installed.json");

    let output = cargo_bin_cmd!("shepard")
        .args([
            "doctor",
            "--herdr-home",
            herdr_home.path().to_str().expect("utf8 path"),
            "--config-dir",
            config_dir.path().to_str().expect("utf8 path"),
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
    assert_eq!(report["shipped_layouts"], Value::from(1));
    assert_eq!(report["shipped_mods"], Value::from(1));
    assert_eq!(report["git"]["available"], Value::Bool(true));
}

#[test]
fn unimplemented_subcommand_reports_clear_error() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");

    cargo_bin_cmd!("shepard")
        .args([
            "status",
            "--herdr-home",
            herdr_home.path().to_str().expect("utf8 path"),
            "--config-dir",
            config_dir.path().to_str().expect("utf8 path"),
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not yet implemented"));
}

#[test]
fn config_lifecycle_works_end_to_end() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");
    let herdr_arg = herdr_home.path().to_str().expect("utf8 path");
    let config_arg = config_dir.path().to_str().expect("utf8 path");

    // 1. config path before init
    let path_out = cargo_bin_cmd!("shepard")
        .args([
            "config",
            "path",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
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
    cargo_bin_cmd!("shepard")
        .args([
            "config",
            "init",
            "--default-repo",
            "acme/herdr-packages",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
        ])
        .assert()
        .success();

    // 3. config init without --force fails when config exists
    cargo_bin_cmd!("shepard")
        .args([
            "config",
            "init",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));

    // 4. config get default_repo
    cargo_bin_cmd!("shepard")
        .args([
            "config",
            "get",
            "default_repo",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
        ])
        .assert()
        .success()
        .stdout(predicate::str::contains("acme/herdr-packages"));

    // 5. config set with kebab-case alias
    cargo_bin_cmd!("shepard")
        .args([
            "config",
            "set",
            "default-repo",
            "acme/central-herdr",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
        ])
        .assert()
        .success();

    // 6. config show --json
    let show_out = cargo_bin_cmd!("shepard")
        .args([
            "config",
            "show",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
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
    let doctor_out = cargo_bin_cmd!("shepard")
        .args([
            "doctor",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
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
    cargo_bin_cmd!("shepard")
        .args([
            "config",
            "unset",
            "default_repo",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
        ])
        .assert()
        .success();

    let get_out = cargo_bin_cmd!("shepard")
        .args([
            "config",
            "get",
            "default_repo",
            "--config-dir",
            config_arg,
            "--herdr-home",
            herdr_arg,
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

    cargo_bin_cmd!("shepard")
        .args([
            "config",
            "set",
            "nonexistent_key",
            "val",
            "--config-dir",
            config_dir.path().to_str().expect("utf8 path"),
            "--herdr-home",
            herdr_home.path().to_str().expect("utf8 path"),
        ])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("unknown config key")
                .and(predicate::str::contains("default_repo")),
        );
}
