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
            predicate::str::contains("repo")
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
