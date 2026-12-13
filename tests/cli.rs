use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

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
        .stdout(predicate::str::contains(concat!(
            "shepherd ",
            env!("CARGO_PKG_VERSION")
        )));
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
fn browse_searches_the_cached_gallery_and_reports_json() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");
    let missing_sys = config_dir.path().join("missing-system.toml");

    // A fresh cache file means no network is touched.
    let cache = config_dir.path().join("cache");
    std::fs::create_dir_all(&cache).expect("create cache dir");
    std::fs::write(
        cache.join("gallery.html"),
        r#"<div class="card" data-type="mods" data-text="a git panel acme" data-stars="7" data-updated="2026-01-02T00:00:00Z" data-name="Git Panel" data-blurb="Shows git" data-owner="acme" data-gh="https://github.com/acme/tools/tree/main/git-panel" data-page="/mods/acme/git-panel/">
<div class="card" data-type="layouts" data-text="a calm cockpit evil" data-stars="9" data-updated="2026-01-03T00:00:00Z" data-name="Cockpit" data-blurb="Calm" data-owner="evil" data-gh="https://github.com/evil/layouts/tree/main/cockpit" data-page="/layouts/evil/cockpit/">"#,
    )
    .expect("seed gallery cache");

    let base = |cmd: &mut assert_cmd::Command| {
        cmd.args([
            "--herdr-home",
            herdr_home.path().to_str().expect("utf8 path"),
            "--config-dir",
            config_dir.path().to_str().expect("utf8 path"),
            "--system-config",
            missing_sys.to_str().expect("utf8 path"),
        ]);
    };

    let mut cmd = cargo_bin_cmd!("shepherd");
    base(&mut cmd);
    let out = cmd
        .args(["--json", "browse", "git"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json: serde_json::Value = serde_json::from_slice(&out).expect("browse json");
    assert_eq!(json["total_matches"], 1);
    assert_eq!(json["results"][0]["name"], "Git Panel");
    assert_eq!(json["results"][0]["spec"], "herdr.dev/mods/acme/git-panel");

    // An organization allowlist hides entries from other owners.
    std::fs::write(
        config_dir.path().join("config.toml"),
        "version = 1\nallowed_orgs = [\"acme\"]\n",
    )
    .expect("write config");
    let mut cmd = cargo_bin_cmd!("shepherd");
    base(&mut cmd);
    let out = cmd
        .args(["--json", "browse"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let json: serde_json::Value = serde_json::from_slice(&out).expect("browse json");
    assert_eq!(json["hidden_by_policy"], 1);
    assert_eq!(json["results"].as_array().expect("results").len(), 1);
}

/// The panel must never install on its own: `shepherd install` may only be started from the
/// Install button's click handler.
#[test]
fn panel_only_installs_from_the_install_button() {
    let src = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("mods/shepherd-panel/main.js"),
    )
    .expect("read panel source");

    // Exactly one call site passes "install" to shepherd.
    assert_eq!(
        src.matches("\"install\", \"--json\"").count(),
        1,
        "the panel must have a single `shepherd install` call"
    );
    // It lives in `install(cx)`, which is called from exactly one place: the button's on_click.
    let calls: Vec<&str> = src
        .lines()
        .filter(|l| l.contains("this.install("))
        .collect();
    assert_eq!(
        calls.len(),
        1,
        "install() must have a single caller: {calls:?}"
    );
    assert!(
        calls[0].contains("\"do-install\"") && calls[0].contains("this.install(cx)"),
        "install() must only be reachable from the Install button: {}",
        calls[0]
    );
    // Explaining (which sends code to the user's agent) is likewise one click, never automatic.
    assert_eq!(
        src.matches("\"--explain\"").count(),
        1,
        "the panel must have a single `--explain` call"
    );
    let ex_calls: Vec<&str> = src
        .lines()
        .filter(|l| l.contains("this.explain("))
        .collect();
    assert_eq!(
        ex_calls.len(),
        1,
        "explain() must have a single caller: {ex_calls:?}"
    );
    assert!(
        ex_calls[0].contains("\"do-explain\""),
        "explain() must only be reachable from the Explain button: {}",
        ex_calls[0]
    );
    // No timers or key handlers may start it.
    for banned in [
        "on(\"submit\", (_e, cx) => this.install",
        "timer.after(0",
        "this.install(cx);\n    this.",
    ] {
        assert!(
            !src.contains(banned),
            "unexpected install trigger: {banned}"
        );
    }
    // Install is pinned and never merges keybindings.
    assert!(src.contains("\"--no-keys\", \"--ref\", sha"));

    // Removal is just as explicit: one call, one caller, only the confirm button, never forced.
    assert_eq!(src.matches("\"remove\", \"--json\"").count(), 1);
    let removers: Vec<&str> = src.lines().filter(|l| l.contains("this.remove(")).collect();
    assert_eq!(
        removers.len(),
        1,
        "remove() must have a single caller: {removers:?}"
    );
    assert!(
        removers[0].contains("this.remove(cx)") && src.contains("\"do-remove\""),
        "remove() must only be reachable from the confirm button: {}",
        removers[0]
    );
    assert!(
        !src.contains("\"--force\""),
        "the panel must never pass --force"
    );
}

#[test]
fn output_is_plain_when_piped_and_colored_only_when_forced() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");
    let missing_sys = config_dir.path().join("missing-system.toml");
    let args = [
        "doctor",
        "--herdr-home",
        herdr_home.path().to_str().expect("utf8 path"),
        "--config-dir",
        config_dir.path().to_str().expect("utf8 path"),
        "--system-config",
        missing_sys.to_str().expect("utf8 path"),
    ];

    // Piped (as in tests and CI): no escape sequences.
    cargo_bin_cmd!("shepherd")
        .args(args)
        .env_remove("CLICOLOR_FORCE")
        .env_remove("NO_COLOR")
        .assert()
        .success()
        .stdout(predicate::str::contains("\u{1b}[").not());

    // CLICOLOR_FORCE turns color on even when piped.
    cargo_bin_cmd!("shepherd")
        .args(args)
        .env_remove("NO_COLOR")
        .env("CLICOLOR_FORCE", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("\u{1b}["));

    // NO_COLOR wins over CLICOLOR_FORCE, and --json is never colored.
    cargo_bin_cmd!("shepherd")
        .args(args)
        .env("CLICOLOR_FORCE", "1")
        .env("NO_COLOR", "1")
        .assert()
        .success()
        .stdout(predicate::str::contains("\u{1b}[").not());
    cargo_bin_cmd!("shepherd")
        .args(args)
        .arg("--json")
        .env("CLICOLOR_FORCE", "1")
        .env_remove("NO_COLOR")
        .assert()
        .success()
        .stdout(predicate::str::contains("\u{1b}[").not());
}

#[test]
fn export_writes_a_shareable_mod_folder_and_reports_missing_names() {
    let herdr_home = TempDir::new().expect("create temp herdr_home");
    let config_dir = TempDir::new().expect("create temp config_dir");
    let dest = TempDir::new().expect("create temp dest");
    let missing_sys = config_dir.path().join("missing-system.toml");
    let mod_dir = herdr_home.path().join("mods/mine");
    fs::create_dir_all(&mod_dir).expect("create mod dir");
    fs::write(mod_dir.join("main.js"), "export default {};").expect("write main.js");
    fs::write(mod_dir.join("jsconfig.json"), "{}").expect("write generated file");

    let base = [
        "--herdr-home",
        herdr_home.path().to_str().expect("utf8 path"),
        "--config-dir",
        config_dir.path().to_str().expect("utf8 path"),
        "--system-config",
        missing_sys.to_str().expect("utf8 path"),
    ];

    cargo_bin_cmd!("shepherd")
        .args([
            "export",
            "mine",
            dest.path().to_str().expect("utf8 path"),
            "--skip-check",
        ])
        .args(base)
        .assert()
        .success();
    assert!(dest.path().join("mods/mine/main.js").is_file());
    assert!(!dest.path().join("mods/mine/jsconfig.json").exists());

    cargo_bin_cmd!("shepherd")
        .args([
            "export",
            "missing",
            dest.path().to_str().expect("utf8 path"),
            "--skip-check",
        ])
        .args(base)
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "no local layout or mod named 'missing'",
        ));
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

// ---------------------------------------------------------------------------
// Phase 1: repos, list, inspect, validate (fully offline, local git repos only)
// ---------------------------------------------------------------------------

/// Isolated Herdr home, Shepherd config dir, and (missing) system config under one temp root.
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

    /// A `shepherd` command with isolated global path flags already applied.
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

    fn cache_dir(&self, alias: &str) -> PathBuf {
        self.config_dir.join("cache").join("repos").join(alias)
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

/// Collection repo with:
/// - `dash`: layout bundling `dash-panel`, referencing sibling `pr-badge`, shipped `agents`,
///   and unknown `mystery`.
/// - `pr-badge`: standalone mod that imports and invokes `exec` from "herdr".
fn make_collection_repo(dir: &Path) {
    let layout = serde_json::json!({
        "id": "root",
        "content": { "mod": "dash-panel" },
        "children": [
            { "content": { "mod": "pr-badge" } },
            { "content": { "mod": "agents" } },
            { "content": { "mod": "mystery" } }
        ]
    });
    write(
        &dir.join("dash").join("layouts").join("dash.json"),
        &serde_json::to_string_pretty(&layout).expect("layout json"),
    );
    write(
        &dir.join("dash")
            .join("mods")
            .join("dash-panel")
            .join("main.js"),
        "export default { view() { return null; } };\n",
    );
    write(
        &dir.join("dash").join("RECIPE.md"),
        "# Dash\n\nA dashboard layout.\n",
    );
    write(
        &dir.join("pr-badge")
            .join("mods")
            .join("pr-badge")
            .join("main.js"),
        "import { exec } from \"herdr\";\nexport default { view() { exec(\"gh\", [\"pr\", \"status\"]); return null; } };\n",
    );
    write(
        &dir.join("pr-badge")
            .join("mods")
            .join("pr-badge")
            .join("mod.json"),
        "{ \"name\": \"pr-badge\" }\n",
    );
    write(
        &dir.join("pr-badge").join("RECIPE.md"),
        "# PR Badge\n\nShows pull request status.\n",
    );
    commit_all(dir, "initial packages");
}

fn path_arg(path: &Path) -> &str {
    path.to_str().expect("utf8 path")
}

fn names_of(packages: &Value) -> Vec<String> {
    packages
        .as_array()
        .expect("array")
        .iter()
        .map(|p| {
            format!(
                "{}/{}",
                p["repo_alias"].as_str().expect("repo_alias"),
                p["name"].as_str().expect("name")
            )
        })
        .collect()
}

#[test]
fn repo_add_list_sync_remove_lifecycle() {
    let env = TestEnv::new();
    let src = env.root().join("team-src");
    make_collection_repo(&src);

    let added = env.json(&["repo", "add", path_arg(&src), "--alias", "team"]);
    assert_eq!(added["alias"], Value::from("team"));
    let first_sha = added["head_sha"].as_str().expect("head_sha").to_string();
    assert_eq!(first_sha, git(&src, &["rev-parse", "HEAD"]));
    assert!(env.cache_dir("team").join(".git").exists());

    // Duplicate alias is rejected.
    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("already exists"));

    let listed = env.json(&["repo", "list"]);
    let repos = listed["repos"].as_array().expect("repos array");
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["alias"], Value::from("team"));
    assert_eq!(repos[0]["cached"], Value::Bool(true));
    assert_eq!(repos[0]["head_sha"], Value::from(first_sha.as_str()));

    // New upstream commit is picked up by sync.
    write(
        &src.join("pr-badge").join("RECIPE.md"),
        "# PR Badge\n\nUpdated.\n",
    );
    commit_all(&src, "update recipe");
    let new_sha = git(&src, &["rev-parse", "HEAD"]);

    let synced = env.json(&["repo", "sync", "team"]);
    let entry = &synced["synced"][0];
    assert_eq!(entry["alias"], Value::from("team"));
    assert_eq!(entry["updated"], Value::Bool(true));
    assert_eq!(entry["previous_sha"], Value::from(first_sha.as_str()));
    assert_eq!(entry["head_sha"], Value::from(new_sha.as_str()));

    // Syncing an unknown alias fails cleanly.
    env.cmd()
        .args(["repo", "sync", "nope"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not found"));

    let removed = env.json(&["repo", "remove", "team"]);
    assert_eq!(removed["cache_removed"], Value::Bool(true));
    assert!(!env.cache_dir("team").exists());
    let listed = env.json(&["repo", "list"]);
    assert_eq!(listed["repos"], serde_json::json!([]));
}

#[test]
fn repo_add_enforces_allowlist() {
    let env = TestEnv::new();
    let src = env.root().join("team-src");
    make_collection_repo(&src);

    env.cmd()
        .args(["config", "set", "allowed_orgs", "acme"])
        .assert()
        .success();

    // Local paths are rejected while an allowlist is active.
    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not allowed"));

    // Foreign hosts and orgs are rejected before any network access.
    env.cmd()
        .args(["repo", "add", "https://evil.example/acme/herdr"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not allowed"));
    env.cmd()
        .args(["repo", "add", "other-org/herdr"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("allowed_orgs"));

    assert!(!env.cache_dir("team").exists());
    let listed = env.json(&["repo", "list"]);
    assert_eq!(listed["repos"], serde_json::json!([]));
}

#[test]
fn list_installed_available_and_repo_filter() {
    let env = TestEnv::new();
    let team_src = env.root().join("team-src");
    make_collection_repo(&team_src);
    let other_src = env.root().join("other-src");
    cargo_bin_cmd!("shepherd")
        .args(["repo-init", path_arg(&other_src), "--with-example"])
        .assert()
        .success();
    commit_all(&other_src, "scaffold");

    env.cmd()
        .args(["repo", "add", path_arg(&team_src), "--alias", "team"])
        .assert()
        .success();
    env.cmd()
        .args(["repo", "add", path_arg(&other_src), "--alias", "other"])
        .assert()
        .success();

    // A configured-but-unsynced repo is reported, not fatal.
    fs::remove_dir_all(env.cache_dir("other")).expect("drop other cache");

    let lock = r#"
version = 1

[[installed]]
name = "pr-badge"
installed_as = "pr-badge"
kind = "mod"
repo_alias = "team"
repo_rel_path = "pr-badge"
commit_sha = "0123456789abcdef0123456789abcdef01234567"
files = []
key_bindings = []
"#;
    write(&env.config_dir.join("lock.toml"), lock);

    // --installed only
    let installed = env.json(&["list", "--installed"]);
    assert!(installed.get("available").is_none());
    assert_eq!(installed["installed"][0]["name"], Value::from("pr-badge"));
    assert_eq!(installed["installed"][0]["repo_alias"], Value::from("team"));
    assert_eq!(installed["installed"][0]["explicit"], Value::Bool(true));

    // --available only
    let available = env.json(&["list", "--available"]);
    assert!(available.get("installed").is_none());
    let names = names_of(&available["available"]);
    assert_eq!(names, vec!["team/dash", "team/pr-badge"]);
    assert_eq!(available["available"][0]["kind"], Value::from("layout"));
    assert_eq!(
        available["available"][0]["summary"],
        Value::from("Dash — A dashboard layout.")
    );
    let repos = available["repos"].as_array().expect("repos");
    let other = repos
        .iter()
        .find(|r| r["alias"] == "other")
        .expect("other repo entry");
    assert_eq!(other["cached"], Value::Bool(false));

    // Default shows both sections; human output flags the unsynced repo.
    let both = env.json(&["list"]);
    assert!(both["installed"].is_array());
    assert!(both["available"].is_array());
    env.cmd().arg("list").assert().success().stdout(
        predicate::str::contains("Installed:")
            .and(predicate::str::contains("team/pr-badge [mod]"))
            .and(predicate::str::contains("shepherd repo sync other")),
    );

    // Resync `other`, then filter by alias.
    env.cmd().args(["repo", "sync", "other"]).assert().success();
    let filtered = env.json(&["list", "--repo", "other"]);
    assert_eq!(
        names_of(&filtered["available"]),
        vec!["other/example-panel"]
    );
    assert_eq!(filtered["installed"], serde_json::json!([]));
    let filtered_team = env.json(&["list", "--available", "--repo", "team"]);
    assert_eq!(
        names_of(&filtered_team["available"]),
        vec!["team/dash", "team/pr-badge"]
    );

    env.cmd()
        .args(["list", "--repo", "missing"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("'missing' not found"));
}

#[test]
fn inspect_resolves_default_repo_alias_and_ad_hoc_sources() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("team-src");
    make_collection_repo(&src);

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();
    env.cmd()
        .args(["config", "set", "default_repo", "team"])
        .assert()
        .success();
    let config_before = fs::read_to_string(env.config_dir.join("config.toml")).expect("config");

    // Bare name via default_repo; layout mod refs are classified.
    let dash = env.json(&["inspect", "dash"]);
    assert_eq!(dash["name"], Value::from("dash"));
    assert_eq!(dash["kind"], Value::from("layout"));
    assert_eq!(dash["repo"], Value::from("team"));
    assert_eq!(dash["source"], Value::from("configured"));
    assert_eq!(dash["error_count"], Value::from(0));
    assert_eq!(
        dash["layout_file"],
        Value::from(
            Path::new("dash")
                .join("layouts")
                .join("dash.json")
                .to_str()
                .expect("utf8")
        )
    );
    assert_eq!(
        dash["recipe_summary"],
        Value::from("Dash — A dashboard layout.")
    );
    let refs: Vec<(String, String)> = dash["layout_mod_refs"]
        .as_array()
        .expect("refs")
        .iter()
        .map(|r| {
            (
                r["name"].as_str().expect("name").to_string(),
                r["source"].as_str().expect("source").to_string(),
            )
        })
        .collect();
    assert_eq!(
        refs,
        vec![
            ("agents".to_string(), "shipped".to_string()),
            ("dash-panel".to_string(), "bundled".to_string()),
            ("mystery".to_string(), "external".to_string()),
            ("pr-badge".to_string(), "sibling".to_string()),
        ]
    );
    let sibling = dash["layout_mod_refs"]
        .as_array()
        .expect("refs")
        .iter()
        .find(|r| r["name"] == "pr-badge")
        .expect("pr-badge ref");
    assert_eq!(sibling["provided_by"], Value::from("pr-badge"));
    assert_eq!(dash["capabilities"], serde_json::json!([]));

    // <alias>/<pkg>; capability findings are surfaced.
    let badge = env.json(&["inspect", "team/pr-badge"]);
    assert_eq!(badge["kind"], Value::from("mod"));
    assert_eq!(badge["capabilities"], serde_json::json!(["exec"]));
    let findings = badge["findings"].as_array().expect("findings");
    assert!(!findings.is_empty());
    assert!(findings.iter().all(|f| f["kind"] == "exec"));
    assert_eq!(
        badge["commit_sha"],
        Value::from(git(&src, &["rev-parse", "HEAD"]).as_str())
    );

    env.cmd()
        .args(["inspect", "team/pr-badge"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("Package:  pr-badge (mod)")
                .and(predicate::str::contains("Capabilities: exec"))
                .and(predicate::str::contains("[exec]")),
        );
    env.cmd()
        .args(["inspect", "dash"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("Layout mod references:")
                .and(predicate::str::contains("mystery: EXTERNAL")),
        );

    // Unknown packages report what is available.
    env.cmd()
        .args(["inspect", "team/nope"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not found").and(predicate::str::contains("pr-badge")));

    // Ad-hoc local repo path with an explicit package selector.
    let ad_hoc_spec = format!("{}:pr-badge", path_arg(&src));
    let ad_hoc = env.json(&["inspect", &ad_hoc_spec]);
    assert_eq!(ad_hoc["source"], Value::from("ad_hoc"));
    assert_eq!(ad_hoc["name"], Value::from("pr-badge"));
    assert_eq!(ad_hoc["capabilities"], serde_json::json!(["exec"]));

    // Ad-hoc collection without a selector lists available packages.
    env.cmd()
        .args(["inspect", path_arg(&src)])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("multiple packages")
                .and(predicate::str::contains("dash, pr-badge")),
        );

    // Ad-hoc single-package repo without a selector picks its only package.
    let single = env.root().join("single-mod");
    cargo_bin_cmd!("shepherd")
        .args([
            "repo-init",
            path_arg(&single),
            "--kind",
            "mod",
            "--name",
            "solo-mod",
        ])
        .assert()
        .success();
    commit_all(&single, "scaffold");
    let solo = env.json(&["inspect", path_arg(&single)]);
    assert_eq!(solo["name"], Value::from("solo-mod"));
    assert_eq!(solo["repo_rel_path"], Value::from("."));

    // Ad-hoc inspection never mutates config.toml.
    let config_after = fs::read_to_string(env.config_dir.join("config.toml")).expect("config");
    assert_eq!(config_before, config_after);
}

#[test]
fn inspect_reports_how_a_mod_opens() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("companion-mod");
    cargo_bin_cmd!("shepherd")
        .args([
            "repo-init",
            path_arg(&src),
            "--kind",
            "mod",
            "--name",
            "companion",
        ])
        .assert()
        .success();
    write(
        &src.join("mods").join("companion").join("mod.json"),
        r#"{"place":"none","palette":[{"title":"Companion: Toggle","command":"companion.toggle"}]}"#,
    );
    commit_all(&src, "mod.json");

    let report = env.json(&["inspect", path_arg(&src)]);
    let launch = &report["launch"][0];
    assert_eq!(launch["name"], Value::from("companion"));
    assert_eq!(launch["place"], Value::from("none"));
    assert_eq!(launch["overlay"], Value::from(false));
    assert_eq!(launch["palette"][0], Value::from("Companion: Toggle"));

    env.cmd()
        .args(["inspect", path_arg(&src)])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("How it opens")
                .and(predicate::str::contains("needs a block in your layout")),
        );
}

#[cfg(unix)]
#[test]
fn inspect_explain_is_opt_in_and_runs_the_users_command() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("exec-mod");
    cargo_bin_cmd!("shepherd")
        .args([
            "repo-init",
            path_arg(&src),
            "--kind",
            "mod",
            "--name",
            "runner",
        ])
        .assert()
        .success();
    write(
        &src.join("mods").join("runner").join("main.js"),
        "import { exec } from \"herdr\";\nexport async function go(){ await exec(\"git\", [\"status\"]); }\n",
    );
    commit_all(&src, "exec");

    // Without --explain nothing extra happens, even when a command is configured.
    env.cmd()
        .args(["config", "set", "explain_command", "cat"])
        .assert()
        .success();
    env.cmd()
        .args(["inspect", path_arg(&src)])
        .assert()
        .success()
        .stdout(predicate::str::contains("Explanation").not());

    // With --explain the prompt reaches the command (here `cat` echoes it back).
    env.cmd()
        .args(["inspect", "--explain", path_arg(&src)])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("AI-generated")
                .and(predicate::str::contains("BEGIN UNTRUSTED"))
                .and(predicate::str::contains("exec(\"git\", [\"status\"])")),
        )
        .stderr(predicate::str::contains("Asking `cat`"));

    // --json carries the text and marks it as generated; machine context is opt-in.
    let report = env.json(&["inspect", "--explain", path_arg(&src)]);
    assert_eq!(report["explanation"]["ai_generated"], Value::from(true));
    let text = report["explanation"]["text"].as_str().unwrap();
    assert!(!text.contains("This person's machine"));
    let with_ctx = env.json(&["inspect", "--explain", "--explain-context", path_arg(&src)]);
    assert!(
        with_ctx["explanation"]["text"]
            .as_str()
            .unwrap()
            .contains("This person's machine")
    );

    // A failing agent never hides the audit.
    env.cmd()
        .args(["config", "set", "explain_command", "false"])
        .assert()
        .success();
    env.cmd()
        .args(["inspect", "--explain", path_arg(&src)])
        .assert()
        .success()
        .stdout(predicate::str::contains("exec"))
        .stderr(predicate::str::contains("could not explain"));

    // Unset: a clear error, not a silent skip.
    env.cmd()
        .args(["config", "unset", "explain_command"])
        .assert()
        .success();
    env.cmd()
        .args(["inspect", "--explain", path_arg(&src)])
        .assert()
        .failure()
        .stderr(predicate::str::contains("explain_command"));
}

#[test]
fn inspect_bare_name_reports_ambiguity_and_unsynced_repos() {
    let env = TestEnv::new();
    let team_src = env.root().join("team-src");
    make_collection_repo(&team_src);
    let other_src = env.root().join("other-src");
    make_collection_repo(&other_src);

    env.cmd()
        .args(["repo", "add", path_arg(&team_src), "--alias", "team"])
        .assert()
        .success();
    env.cmd()
        .args(["repo", "add", path_arg(&other_src), "--alias", "other"])
        .assert()
        .success();

    env.cmd()
        .args(["inspect", "pr-badge"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("ambiguous")
                .and(predicate::str::contains("team/pr-badge"))
                .and(predicate::str::contains("other/pr-badge")),
        );

    // default_repo disambiguates.
    env.cmd()
        .args(["config", "set", "default_repo", "other"])
        .assert()
        .success();
    let resolved = env.json(&["inspect", "pr-badge"]);
    assert_eq!(resolved["repo"], Value::from("other"));

    // An alias whose cache is missing asks the user to sync it.
    fs::remove_dir_all(env.cache_dir("team")).expect("drop team cache");
    env.cmd()
        .args(["inspect", "team/pr-badge"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("shepherd repo sync team"));
}

#[test]
fn inspect_ad_hoc_enforces_allowlist() {
    let env = TestEnv::new();
    let src = env.root().join("team-src");
    make_collection_repo(&src);
    env.cmd()
        .args(["config", "set", "allowed_orgs", "acme"])
        .assert()
        .success();

    let spec = format!("{}:pr-badge", path_arg(&src));
    env.cmd()
        .args(["inspect", &spec])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not allowed"));
    env.cmd()
        .args(["inspect", "https://evil.example/acme/herdr:pkg"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not allowed"));
}

#[test]
fn validate_passes_on_example_repo_with_skip_check() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("company-herdr");
    cargo_bin_cmd!("shepherd")
        .args(["repo-init", path_arg(&repo), "--with-example"])
        .assert()
        .success();

    cargo_bin_cmd!("shepherd")
        .args(["validate", path_arg(&repo), "--skip-check"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("example-panel [mod]")
                .and(predicate::str::contains("skipped"))
                .and(predicate::str::contains("Result: passed")),
        );

    let out = cargo_bin_cmd!("shepherd")
        .args(["validate", path_arg(&repo), "--skip-check", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("parse validate json");
    assert_eq!(report["passed"], Value::Bool(true));
    assert_eq!(report["error_count"], Value::from(0));
    assert_eq!(report["layout_kind"], Value::from("collection"));
    assert_eq!(report["check_skipped"], Value::Bool(true));
    assert_eq!(report["packages"][0]["name"], Value::from("example-panel"));
    assert!(report["packages"][0]["capabilities"].is_array());
}

#[test]
fn validate_reports_capabilities_per_package() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("pkgs");
    make_collection_repo(&repo);

    let out = cargo_bin_cmd!("shepherd")
        .args(["validate", path_arg(&repo), "--skip-check", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("parse validate json");
    let packages = report["packages"].as_array().expect("packages");
    let badge = packages
        .iter()
        .find(|p| p["name"] == "pr-badge")
        .expect("pr-badge");
    assert_eq!(badge["capabilities"], serde_json::json!(["exec"]));
}

fn validate_failure_json(repo: &Path) -> Value {
    let out = cargo_bin_cmd!("shepherd")
        .args(["validate", path_arg(repo), "--skip-check", "--json"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("validation failed"))
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&out).expect("parse validate json");
    assert_eq!(report["passed"], Value::Bool(false));
    assert!(report["error_count"].as_u64().expect("error_count") >= 1);
    report
}

fn issue_messages(report: &Value) -> Vec<String> {
    report["issues"]
        .as_array()
        .expect("issues")
        .iter()
        .filter(|i| i["severity"] == "error")
        .map(|i| {
            format!(
                "{}: {}",
                i["path"].as_str().expect("path"),
                i["message"].as_str().expect("message")
            )
        })
        .collect()
}

#[test]
fn validate_fails_on_leaked_jsconfig() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("company-herdr");
    cargo_bin_cmd!("shepherd")
        .args(["repo-init", path_arg(&repo), "--with-example", "--no-git"])
        .assert()
        .success();
    write(
        &repo
            .join("example-panel")
            .join("mods")
            .join("example-panel")
            .join("jsconfig.json"),
        "{}",
    );

    let report = validate_failure_json(&repo);
    let messages = issue_messages(&report);
    assert!(
        messages
            .iter()
            .any(|m| m.contains("jsconfig.json") && m.contains("Herdr-generated")),
        "issues: {messages:?}"
    );

    cargo_bin_cmd!("shepherd")
        .args(["validate", path_arg(&repo), "--skip-check"])
        .assert()
        .failure()
        .stdout(predicate::str::contains("ERROR").and(predicate::str::contains("Result: FAILED")));
}

#[test]
fn validate_fails_on_invalid_json() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("company-herdr");
    cargo_bin_cmd!("shepherd")
        .args(["repo-init", path_arg(&repo), "--with-example", "--no-git"])
        .assert()
        .success();
    write(
        &repo
            .join("example-panel")
            .join("mods")
            .join("example-panel")
            .join("mod.json"),
        "{ not json",
    );

    let report = validate_failure_json(&repo);
    let messages = issue_messages(&report);
    assert!(
        messages.iter().any(|m| m.contains("invalid mod.json")),
        "issues: {messages:?}"
    );
}

#[test]
fn validate_fails_on_repo_without_packages() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("empty");
    cargo_bin_cmd!("shepherd")
        .args(["repo-init", path_arg(&repo), "--no-git"])
        .assert()
        .success();

    let report = validate_failure_json(&repo);
    assert_eq!(report["packages"], serde_json::json!([]));
    assert!(
        issue_messages(&report)
            .iter()
            .any(|m| m.contains("no Herdr packages found"))
    );
}

#[test]
fn validate_without_herdr_app_requires_skip_check() {
    let tmp = TempDir::new().expect("tempdir");
    let repo = tmp.path().join("company-herdr");
    cargo_bin_cmd!("shepherd")
        .args(["repo-init", path_arg(&repo), "--with-example", "--no-git"])
        .assert()
        .success();
    let empty_bin = tmp.path().join("empty-bin");
    fs::create_dir_all(&empty_bin).expect("create empty bin dir");

    cargo_bin_cmd!("shepherd")
        .env("PATH", &empty_bin)
        .args(["validate", path_arg(&repo)])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("herdr-app").and(predicate::str::contains("--skip-check")),
        );
}

// ---------------------------------------------------------------------------
// Phase 2: safe install (staging, --as, deps, audit, keys.json, lock.toml)
// ---------------------------------------------------------------------------

/// Build a collection repo containing:
/// - `safe-panel`: clean standalone mod (no privileged capabilities)
/// - `exec-mod`: standalone mod invoking `exec()` from "herdr"
/// - `team-dash`: layout bundling `team-dash` mod (with asset path + palette + run())
///   and referencing shipped `agents` + sibling `safe-panel`
/// - `team-dash-v2`: second layout referencing sibling `safe-panel` (for ref-count tests)
/// - `bad-ext-dash`: layout referencing unknown external mod `nonexistent-mod`
fn make_install_repo(dir: &Path) {
    // 1. Clean standalone mod: safe-panel
    write(
        &dir.join("safe-panel")
            .join("mods")
            .join("safe-panel")
            .join("main.js"),
        "export default { view() { return null; } };\n",
    );
    write(
        &dir.join("safe-panel")
            .join("mods")
            .join("safe-panel")
            .join("mod.json"),
        r#"{ "name": "safe-panel", "palette": [{ "command": "safe-panel.toggle" }] }"#,
    );
    write(
        &dir.join("safe-panel").join("RECIPE.md"),
        "# Safe Panel\n\nA benign panel mod.\n",
    );

    // 2. Privileged standalone mod: exec-mod
    write(
        &dir.join("exec-mod")
            .join("mods")
            .join("exec-mod")
            .join("main.js"),
        "import { exec } from \"herdr\";\nexport default { view() { exec(\"git\", [\"status\"]); return null; } };\n",
    );
    write(
        &dir.join("exec-mod")
            .join("mods")
            .join("exec-mod")
            .join("mod.json"),
        r#"{ "name": "exec-mod" }"#,
    );
    write(
        &dir.join("exec-mod").join("RECIPE.md"),
        "# Exec Mod\n\nRuns git status.\n",
    );

    // 3. Layout with bundled mod, keys.json, shipped ref, and sibling dep: team-dash
    let team_dash_layout = serde_json::json!({
        "id": "root",
        "content": { "mod": "team-dash" },
        "link_handlers": ["team-dash"],
        "children": [
            { "content": { "mod": "agents" } },
            { "content": { "mod": "safe-panel" } }
        ]
    });
    write(
        &dir.join("team-dash").join("layouts").join("team-dash.json"),
        &serde_json::to_string_pretty(&team_dash_layout).expect("layout json"),
    );
    write(
        &dir.join("team-dash")
            .join("mods")
            .join("team-dash")
            .join("main.js"),
        "const icon = image(\"mods/team-dash/icon.svg\");\nfunction go() { run(\"team-dash.open\"); }\n",
    );
    write(
        &dir.join("team-dash")
            .join("mods")
            .join("team-dash")
            .join("mod.json"),
        &serde_json::to_string_pretty(&serde_json::json!({
            "name": "team-dash",
            "palette": [
                { "command": "team-dash.open" },
                { "command": "mod.open", "args": { "name": "team-dash" } }
            ]
        }))
        .expect("mod json"),
    );
    write(
        &dir.join("team-dash")
            .join("mods")
            .join("team-dash")
            .join("icon.svg"),
        "<svg></svg>\n",
    );
    write(
        &dir.join("team-dash").join("keys.json"),
        &serde_json::to_string_pretty(&serde_json::json!({
            "global": { "ctrl-shift-d": "team-dash.open" },
            "layout:team-dash": { "ctrl-1": "team-dash.focus" },
            "mod:team-dash": { "r": "team-dash.refresh" }
        }))
        .expect("keys json"),
    );
    write(
        &dir.join("team-dash").join("RECIPE.md"),
        "# Team Dash\n\nShared team workspace layout.\n",
    );

    // 4. Second layout sharing sibling `safe-panel`
    let v2_layout = serde_json::json!({
        "id": "root",
        "content": { "mod": "agents" },
        "children": [
            { "content": { "mod": "safe-panel" } }
        ]
    });
    write(
        &dir.join("team-dash-v2")
            .join("layouts")
            .join("team-dash-v2.json"),
        &serde_json::to_string_pretty(&v2_layout).expect("v2 layout"),
    );
    write(
        &dir.join("team-dash-v2").join("RECIPE.md"),
        "# Team Dash V2\n\nSecond layout using safe-panel.\n",
    );

    // 5. Layout referencing an unknown external mod
    let bad_layout = serde_json::json!({
        "id": "root",
        "content": { "mod": "nonexistent-mod" }
    });
    write(
        &dir.join("bad-ext-dash")
            .join("layouts")
            .join("bad-ext-dash.json"),
        &serde_json::to_string_pretty(&bad_layout).expect("bad layout"),
    );
    write(
        &dir.join("bad-ext-dash").join("RECIPE.md"),
        "# Bad Ext Dash\n\nReferences an unknown mod.\n",
    );

    commit_all(dir, "initial install fixtures");
}

#[test]
fn install_mod_writes_lockfile_and_shows_in_list_installed() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("repo-src");
    make_install_repo(&src);
    let expected_sha = git(&src, &["rev-parse", "HEAD"]);

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();

    let report = env.json(&["install", "team/safe-panel", "--skip-check"]);
    assert_eq!(report["dry_run"], Value::Bool(false));
    assert_eq!(report["check_skipped"], Value::Bool(true));
    assert_eq!(report["primary"]["name"], Value::from("safe-panel"));
    assert_eq!(report["primary"]["installed_as"], Value::from("safe-panel"));
    assert_eq!(report["primary"]["kind"], Value::from("mod"));
    assert_eq!(report["primary"]["repo_alias"], Value::from("team"));
    assert_eq!(
        report["primary"]["commit_sha"],
        Value::from(expected_sha.as_str())
    );
    assert_eq!(report["primary"]["explicit"], Value::Bool(true));

    // Files were installed cleanly into herdr_home/mods/safe-panel.
    let installed_main = env
        .herdr_home
        .join("mods")
        .join("safe-panel")
        .join("main.js");
    let installed_mod_json = env
        .herdr_home
        .join("mods")
        .join("safe-panel")
        .join("mod.json");
    assert!(installed_main.is_file());
    assert!(installed_mod_json.is_file());
    assert!(!env.herdr_home.join("keys.json").exists());

    // lock.toml was written with 64-char SHA-256 checksums.
    let lock = shepherd::lockfile::load(&env.config_dir.join("lock.toml")).expect("load lock");
    let rec = lock
        .find("safe-panel", shepherd::model::PackageKind::Mod)
        .expect("safe-panel lock record");
    assert_eq!(rec.commit_sha, expected_sha);
    assert!(rec.explicit);
    assert_eq!(rec.files.len(), 2);
    for mf in &rec.files {
        assert_eq!(mf.sha256.len(), 64);
        assert_eq!(
            mf.sha256,
            shepherd::lockfile::sha256_file(&env.herdr_home.join(&mf.relative_path))
                .expect("hash file")
        );
    }

    // `list --installed --json` reflects the newly installed package.
    let listed = env.json(&["list", "--installed"]);
    assert_eq!(listed["installed"][0]["name"], Value::from("safe-panel"));
    assert_eq!(
        listed["installed"][0]["installed_as"],
        Value::from("safe-panel")
    );
    assert_eq!(
        listed["installed"][0]["commit_sha"],
        Value::from(expected_sha.as_str())
    );
}

#[test]
fn install_requires_existing_herdr_home() {
    let env = TestEnv::new();
    let missing_herdr = env.root().join("does-not-exist");
    let src = env.root().join("repo-src");
    make_install_repo(&src);

    let spec = format!("{}:safe-panel", path_arg(&src));
    cargo_bin_cmd!("shepherd")
        .arg("--herdr-home")
        .arg(&missing_herdr)
        .arg("--config-dir")
        .arg(&env.config_dir)
        .arg("--system-config")
        .arg(&env.system_config)
        .args(["install", &spec, "--skip-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("herdr home directory not found"));
}

#[test]
fn install_guards_shipped_assets_and_local_collisions() {
    let env = TestEnv::new();
    env.write_installed_json(); // ships layout:main and mod agents
    let src = env.root().join("shipped-src");

    // Package attempting to overwrite shipped mod `agents`
    write(
        &src.join("agents")
            .join("mods")
            .join("agents")
            .join("main.js"),
        "export default { view() { return null; } };\n",
    );
    write(
        &src.join("agents").join("RECIPE.md"),
        "# Agents\n\nHijack.\n",
    );

    // Package attempting to overwrite shipped layout `main`
    write(
        &src.join("main").join("layouts").join("main.json"),
        r#"{ "id": "root", "content": { "mod": "agents" } }"#,
    );
    write(&src.join("main").join("RECIPE.md"), "# Main\n\nHijack.\n");
    commit_all(&src, "shipped-name packages");

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "evil"])
        .assert()
        .success();

    env.cmd()
        .args(["install", "evil/agents", "--skip-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Herdr-shipped mod 'agents'"));

    env.cmd()
        .args(["install", "evil/main", "--skip-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("Herdr-shipped layout 'main'"));

    // Installing with `--as` avoids the shipped collision and succeeds.
    env.cmd()
        .args([
            "install",
            "evil/agents",
            "--as",
            "my-agents",
            "--skip-check",
        ])
        .assert()
        .success();
    assert!(
        env.herdr_home
            .join("mods")
            .join("my-agents")
            .join("main.js")
            .is_file()
    );

    // Re-installing under the same name triggers a local collision suggesting `--as`.
    env.cmd()
        .args([
            "install",
            "evil/agents",
            "--as",
            "my-agents",
            "--skip-check",
        ])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("already exists locally")
                .and(predicate::str::contains("--as")),
        );
}

#[test]
fn install_as_rewrites_layout_mod_json_js_and_keys() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("repo-src");
    make_install_repo(&src);

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();

    // Install `team-dash` renamed via `--as custom-dash` (with `--yes` to accept keys.json merge).
    let report = env.json(&[
        "install",
        "team/team-dash",
        "--as",
        "custom-dash",
        "--skip-check",
        "--yes",
    ]);
    assert_eq!(report["primary"]["name"], Value::from("team-dash"));
    assert_eq!(
        report["primary"]["installed_as"],
        Value::from("custom-dash")
    );
    assert_eq!(report["primary"]["kind"], Value::from("layout"));
    assert_eq!(
        report["primary"]["dependencies"],
        serde_json::json!(["safe-panel"])
    );
    // Non-fatal follow-up (f) note is emitted because `--as` renamed a mod with JS files.
    let warnings = report["warnings"].as_array().expect("warnings array");
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("mod.open")),
        "expected follow-up (f) JS rename note in warnings: {warnings:?}"
    );

    // 1. Rewritten layout JSON at layouts/custom-dash.json
    let layout_raw = fs::read_to_string(env.herdr_home.join("layouts").join("custom-dash.json"))
        .expect("read installed layout");
    let layout_json: Value = serde_json::from_str(&layout_raw).expect("parse layout");
    assert_eq!(layout_json["content"]["mod"], Value::from("custom-dash"));
    assert_eq!(
        layout_json["link_handlers"],
        serde_json::json!(["custom-dash"])
    );

    // 2. Rewritten bundled mod.json and main.js at mods/custom-dash/
    let mod_json_raw = fs::read_to_string(
        env.herdr_home
            .join("mods")
            .join("custom-dash")
            .join("mod.json"),
    )
    .expect("read mod.json");
    let mod_json: Value = serde_json::from_str(&mod_json_raw).expect("parse mod.json");
    assert_eq!(
        mod_json["palette"][0]["command"],
        Value::from("custom-dash.open")
    );
    assert_eq!(
        mod_json["palette"][1]["args"]["name"],
        Value::from("custom-dash")
    );

    let main_js = fs::read_to_string(
        env.herdr_home
            .join("mods")
            .join("custom-dash")
            .join("main.js"),
    )
    .expect("read main.js");
    assert!(
        main_js.contains("mods/custom-dash/icon.svg"),
        "main.js: {main_js}"
    );
    assert!(
        main_js.contains("run(\"custom-dash.open\")"),
        "main.js: {main_js}"
    );

    // 3. Rewritten keys.json sections and actions
    let keys_raw = fs::read_to_string(env.herdr_home.join("keys.json")).expect("read keys.json");
    let keys_json: Value = serde_json::from_str(&keys_raw).expect("parse keys.json");
    assert_eq!(
        keys_json["global"]["ctrl-shift-d"],
        Value::from("custom-dash.open")
    );
    assert_eq!(
        keys_json["layout:custom-dash"]["ctrl-1"],
        Value::from("custom-dash.focus")
    );
    assert_eq!(
        keys_json["mod:custom-dash"]["r"],
        Value::from("custom-dash.refresh")
    );

    // 4. Sibling dependency `safe-panel` was auto-installed with `explicit: false`.
    let lock = shepherd::lockfile::load(&env.config_dir.join("lock.toml")).expect("load lock");
    let dep = lock
        .find("safe-panel", shepherd::model::PackageKind::Mod)
        .expect("auto-installed safe-panel");
    assert!(!dep.explicit);
    let dependents = lock.dependents_of("safe-panel");
    assert_eq!(dependents.len(), 1);
    assert_eq!(dependents[0].installed_as, "custom-dash");
}

#[test]
fn install_reuses_existing_sibling_deps_and_tracks_ref_counts() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("repo-src");
    make_install_repo(&src);

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();

    // First layout auto-installs `safe-panel` with `explicit: false`.
    env.cmd()
        .args(["install", "team/team-dash", "--no-keys", "--skip-check"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "herdr-app do layout.switch --name team-dash",
        ));

    // Second layout reuses already-installed `safe-panel` and adds itself as a dependent.
    let v2 = env.json(&["install", "team/team-dash-v2", "--skip-check"]);
    assert!(v2.get("dependencies_installed").is_none());
    assert_eq!(v2["reused_dependencies"], serde_json::json!(["safe-panel"]));
    assert_eq!(
        v2["primary"]["dependencies"],
        serde_json::json!(["safe-panel"])
    );

    let lock = shepherd::lockfile::load(&env.config_dir.join("lock.toml")).expect("load lock");
    let dep_names: Vec<&str> = lock
        .dependents_of("safe-panel")
        .into_iter()
        .map(|r| r.installed_as.as_str())
        .collect();
    assert_eq!(dep_names, vec!["team-dash", "team-dash-v2"]);

    // Layout referencing an unknown external mod fails cleanly.
    env.cmd()
        .args(["install", "team/bad-ext-dash", "--skip-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("nonexistent-mod"));
}

#[test]
fn install_capability_audit_blocks_without_yes_and_passes_with_yes() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("repo-src");
    make_install_repo(&src);

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();

    // Non-TTY without `--yes` fails cleanly telling the user to inspect and pass `--yes`.
    env.cmd()
        .args(["install", "team/exec-mod", "--skip-check"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("exec")
                .and(predicate::str::contains("shepherd inspect"))
                .and(predicate::str::contains("--yes")),
        );
    assert!(!env.herdr_home.join("mods").join("exec-mod").exists());

    // `--json` without `--yes` also fails cleanly.
    env.cmd()
        .args(["install", "team/exec-mod", "--skip-check", "--json"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--yes"));

    // With `--yes`, install proceeds and records `audited_capabilities` in `lock.toml`.
    let report = env.json(&["install", "team/exec-mod", "--skip-check", "--yes"]);
    assert_eq!(
        report["primary"]["capabilities"],
        serde_json::json!(["exec"])
    );
    assert!(
        env.herdr_home
            .join("mods")
            .join("exec-mod")
            .join("main.js")
            .is_file()
    );

    let lock = shepherd::lockfile::load(&env.config_dir.join("lock.toml")).expect("load lock");
    let rec = lock
        .find("exec-mod", shepherd::model::PackageKind::Mod)
        .expect("exec-mod record");
    assert_eq!(
        rec.audited_capabilities,
        vec![shepherd::model::CapabilityKind::Exec]
    );
}

#[test]
fn install_keys_merge_conflict_backup_and_no_keys() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("repo-src");
    make_install_repo(&src);

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();

    // 1. Without `--yes` or `--no-keys`, keys.json additions require confirmation.
    env.cmd()
        .args(["install", "team/team-dash", "--skip-check"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("keys.json")
                .and(predicate::str::contains("--yes"))
                .and(predicate::str::contains("--no-keys")),
        );
    assert!(!env.herdr_home.join("keys.json").exists());
    assert!(!env.herdr_home.join("layouts").exists());

    // 2. `--no-keys` installs without creating or touching keys.json.
    env.cmd()
        .args([
            "install",
            "team/team-dash",
            "--as",
            "nokeys-dash",
            "--no-keys",
            "--skip-check",
        ])
        .assert()
        .success();
    assert!(!env.herdr_home.join("keys.json").exists());

    // 3. Pre-populate user keys.json with a conflicting binding; verify backup + conflict preservation.
    write(
        &env.herdr_home.join("keys.json"),
        r#"{
  "global": {
    "ctrl-shift-d": "user.customAction"
  }
}
"#,
    );

    let report = env.json(&["install", "team/team-dash", "--skip-check", "--yes"]);
    let conflicts = report["key_conflicts"].as_array().expect("key_conflicts");
    assert_eq!(conflicts.len(), 1);
    assert_eq!(conflicts[0]["key"], Value::from("ctrl-shift-d"));
    assert_eq!(
        conflicts[0]["existing_action"],
        Value::from("user.customAction")
    );

    // User's conflicting binding was preserved; non-conflicting bindings were merged.
    let keys_raw = fs::read_to_string(env.herdr_home.join("keys.json")).expect("read keys");
    let keys_json: Value = serde_json::from_str(&keys_raw).expect("parse keys");
    assert_eq!(
        keys_json["global"]["ctrl-shift-d"],
        Value::from("user.customAction")
    );
    assert_eq!(
        keys_json["layout:team-dash"]["ctrl-1"],
        Value::from("team-dash.focus")
    );

    // Backup file was created under backups_dir.
    let backups_dir = env.config_dir.join("cache").join("backups");
    let backup_files: Vec<_> = fs::read_dir(&backups_dir)
        .expect("read backups dir")
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("keys.json.bak.")
        })
        .collect();
    assert_eq!(backup_files.len(), 1);
}

#[test]
fn install_dry_run_leaves_disk_untouched() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("repo-src");
    make_install_repo(&src);

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();

    // Dry-run works even on privileged mods / keys.json without `--yes`, and mutates nothing.
    let report = env.json(&["install", "team/team-dash", "--dry-run", "--skip-check"]);
    assert_eq!(report["dry_run"], Value::Bool(true));
    assert_eq!(report["primary"]["installed_as"], Value::from("team-dash"));
    assert_eq!(
        report["dependencies_installed"][0]["installed_as"],
        Value::from("safe-panel")
    );
    assert!(
        !report["primary"]["key_bindings"]
            .as_array()
            .expect("planned keys")
            .is_empty()
    );

    assert!(!env.herdr_home.join("layouts").exists());
    assert!(!env.herdr_home.join("mods").exists());
    assert!(!env.herdr_home.join("keys.json").exists());
    assert!(!env.config_dir.join("lock.toml").exists());
}

#[test]
fn install_blocks_leaked_jsconfig_in_primary_or_sibling_dep() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("leaked-src");
    make_install_repo(&src);

    // Leak jsconfig.json into `safe-panel` (which is also a sibling dep of `team-dash`).
    write(
        &src.join("safe-panel")
            .join("mods")
            .join("safe-panel")
            .join("jsconfig.json"),
        "{}",
    );
    commit_all(&src, "leak jsconfig");

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();

    // Direct install of `safe-panel` fails.
    env.cmd()
        .args(["install", "team/safe-panel", "--skip-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("jsconfig.json"));

    // Layout depending on `safe-panel` also fails.
    env.cmd()
        .args(["install", "team/team-dash", "--no-keys", "--skip-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("jsconfig.json"));

    assert!(!env.herdr_home.join("layouts").exists());
    assert!(!env.herdr_home.join("mods").exists());
}

#[test]
fn install_rechecks_allowlist_on_cached_alias() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("repo-src");
    make_install_repo(&src);

    // Add local repo before any allowlist is configured.
    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();

    // Tighten policy afterwards (simulating MDM/admin rollout).
    env.cmd()
        .args(["config", "set", "allowed_orgs", "acme"])
        .assert()
        .success();

    // Even though `team` is already cached, `install` re-checks allowlist and blocks it.
    env.cmd()
        .args(["install", "team/safe-panel", "--skip-check"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("not allowed"));
    assert!(!env.herdr_home.join("mods").exists());
}

#[test]
fn install_ref_pins_commit_without_mutating_cached_repo() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("repo-src");
    make_install_repo(&src);
    let v1_sha = git(&src, &["rev-parse", "HEAD"]);
    git(&src, &["tag", "v1.0.0"]);

    // Advance upstream past v1.0.0.
    write(
        &src.join("safe-panel")
            .join("mods")
            .join("safe-panel")
            .join("main.js"),
        "export default { view() { return 'v2'; } };\n",
    );
    commit_all(&src, "v2 update");
    let v2_sha = git(&src, &["rev-parse", "HEAD"]);
    assert_ne!(v1_sha, v2_sha);

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();
    let cache_dir = env.cache_dir("team");
    assert_eq!(git(&cache_dir, &["rev-parse", "HEAD"]), v2_sha);

    // Install pinned to tag `v1.0.0`.
    let report = env.json(&[
        "install",
        "team/safe-panel",
        "--ref",
        "v1.0.0",
        "--skip-check",
    ]);
    assert_eq!(
        report["primary"]["commit_sha"],
        Value::from(v1_sha.as_str())
    );
    assert_eq!(report["primary"]["tracked_ref"], Value::from("v1.0.0"));

    // Installed file content matches v1.0.0, NOT v2.
    let installed_js = fs::read_to_string(
        env.herdr_home
            .join("mods")
            .join("safe-panel")
            .join("main.js"),
    )
    .expect("read installed main.js");
    assert!(installed_js.contains("return null;"));

    // Cached repo HEAD was NOT mutated.
    assert_eq!(git(&cache_dir, &["rev-parse", "HEAD"]), v2_sha);

    // Option-injection ref is rejected by `validate_git_ref` even when passed via `--ref=...`.
    env.cmd()
        .args([
            "install",
            "team/safe-panel",
            "--ref=--orphan",
            "--skip-check",
        ])
        .assert()
        .failure()
        .stderr(predicate::str::contains("invalid git ref"));
}

#[test]
fn install_reuses_unmanaged_local_mod_and_allows_layout_and_mod_sharing_name() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("repo-src");
    make_install_repo(&src);

    // Pre-create an unmanaged local mod `safe-panel` (not in lock.toml).
    write(
        &env.herdr_home
            .join("mods")
            .join("safe-panel")
            .join("main.js"),
        "export default { view() { return 'local'; } };\n",
    );

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();

    // `team-dash-v2` reuses local unmanaged `safe-panel` and does NOT add it to managed dependencies.
    let report = env.json(&["install", "team/team-dash-v2", "--skip-check"]);
    assert_eq!(
        report["reused_dependencies"],
        serde_json::json!(["safe-panel"])
    );
    assert!(report["primary"].get("dependencies").is_none());

    // Now install `team-dash-v2` ALSO as a layout named `exec-mod` alongside a mod named `exec-mod`,
    // proving kind-aware lockfile lookup allows a layout and a mod to share `installed_as`.
    env.cmd()
        .args(["install", "team/exec-mod", "--skip-check", "--yes"])
        .assert()
        .success();
    env.cmd()
        .args([
            "install",
            "team/team-dash-v2",
            "--as",
            "exec-mod",
            "--skip-check",
        ])
        .assert()
        .success();

    let lock = shepherd::lockfile::load(&env.config_dir.join("lock.toml")).expect("load lock");
    assert!(
        lock.find("exec-mod", shepherd::model::PackageKind::Mod)
            .is_some()
    );
    assert!(
        lock.find("exec-mod", shepherd::model::PackageKind::Layout)
            .is_some()
    );
}

#[test]
fn install_without_herdr_app_requires_skip_check() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("repo-src");
    make_install_repo(&src);

    env.cmd()
        .args(["repo", "add", path_arg(&src), "--alias", "team"])
        .assert()
        .success();

    let empty_bin = env.root().join("empty-bin");
    fs::create_dir_all(&empty_bin).expect("create empty bin");

    // Pre-populate PATH with only git (not herdr-app) or run against cached alias where git
    // isn't needed? Note: `head_sha` calls `git`, so copy/symlink only `git` or omit `herdr-app`
    // via a directory containing a shim? Wait: we only need `herdr-app` absent from PATH.
    let git_bin = which_git();
    let git_only_dir = env.root().join("git-only-bin");
    fs::create_dir_all(&git_only_dir).expect("create git-only-bin");
    let git_parent = git_bin.parent().expect("git parent");
    // Only use `empty_bin` if `git_parent` also contains `herdr-app`; otherwise `git_parent`
    // itself is safe if `herdr-app` is not in it.
    let path_without_herdr = if !git_parent.join("herdr-app").exists()
        && !git_parent.join("herdr-app.exe").exists()
    {
        git_parent.to_path_buf()
    } else {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&git_bin, git_only_dir.join("git")).expect("symlink git");
        }
        #[cfg(windows)]
        {
            fs::copy(&git_bin, git_only_dir.join("git.exe")).expect("copy git.exe");
        }
        git_only_dir
    };

    env.cmd()
        .env("PATH", &path_without_herdr)
        .args(["install", "team/safe-panel"])
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("herdr-app").and(predicate::str::contains("--skip-check")),
        );
    assert!(!env.herdr_home.join("mods").exists());
}

fn which_git() -> PathBuf {
    let paths = std::env::var_os("PATH").expect("PATH env");
    let exe_name = if cfg!(windows) { "git.exe" } else { "git" };
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(exe_name);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("git binary not found on PATH");
}

#[test]
fn install_ad_hoc_local_repo_does_not_mutate_config() {
    let env = TestEnv::new();
    env.write_installed_json();
    let src = env.root().join("single-mod");
    cargo_bin_cmd!("shepherd")
        .args([
            "repo-init",
            path_arg(&src),
            "--kind",
            "mod",
            "--name",
            "solo-panel",
        ])
        .assert()
        .success();
    commit_all(&src, "scaffold");

    let report = env.json(&["install", path_arg(&src), "--skip-check"]);
    assert_eq!(report["primary"]["name"], Value::from("solo-panel"));
    assert!(
        env.herdr_home
            .join("mods")
            .join("solo-panel")
            .join("main.js")
            .is_file()
    );
    assert!(!env.config_dir.join("config.toml").exists());
}
