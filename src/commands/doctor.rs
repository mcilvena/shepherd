use std::path::Path;

use crate::style;
use anstream::println;
use serde::Serialize;

use crate::config;
use crate::error::Result;
use crate::git::{ToolStatus, probe_tool};
use crate::herdr::ShippedInventory;
use crate::model::GitProtocol;
use crate::paths::AppPaths;

#[derive(Debug, Serialize)]
struct DoctorReport {
    paths: AppPaths,
    backups_dir: std::path::PathBuf,
    herdr_home_exists: bool,
    installed_json_exists: bool,
    shipped_layouts: Option<usize>,
    shipped_mods: Option<usize>,
    config_exists: bool,
    system_config_exists: bool,
    /// IT-managed policy file that is always enforced, even over `--system-config`.
    managed_config_path: std::path::PathBuf,
    managed_config_exists: bool,
    default_repo: Option<String>,
    github_host: String,
    git_protocol: GitProtocol,
    allowed_orgs: Vec<String>,
    allowed_repos: Vec<String>,
    lock_exists: bool,
    git: ToolStatus,
    gh: ToolStatus,
    herdr_app: ToolStatus,
}

/// Run environment diagnostics and print either human-readable text or JSON.
pub fn run(paths: &AppPaths, json_output: bool) -> Result<()> {
    let herdr_home_exists = paths.herdr_home.is_dir();
    let installed_json_path = paths.installed_json();
    let installed_json_exists = installed_json_path.is_file();

    let (shipped_layouts, shipped_mods) = if installed_json_exists {
        let inv = ShippedInventory::load(&installed_json_path)?;
        (
            Some(inv.shipped_layout_count()),
            Some(inv.shipped_mod_count()),
        )
    } else {
        (None, None)
    };

    let config_path = paths.config_file();
    let config_exists = config_path.is_file();
    let sys_path = paths.system_config_path.as_deref();
    let system_config_exists = sys_path.is_some_and(Path::is_file);
    let managed_path = crate::paths::default_system_config_path();
    let effective_cfg = config::load_effective(sys_path, &config_path)?;

    let report = DoctorReport {
        paths: paths.clone(),
        backups_dir: paths.backups_dir(),
        herdr_home_exists,
        installed_json_exists,
        shipped_layouts,
        shipped_mods,
        config_exists,
        system_config_exists,
        managed_config_path: managed_path.clone(),
        managed_config_exists: managed_path.is_file(),
        default_repo: effective_cfg.default_repo.clone(),
        github_host: effective_cfg.effective_github_host().to_string(),
        git_protocol: effective_cfg.effective_git_protocol(),
        allowed_orgs: effective_cfg.allowed_orgs.clone(),
        allowed_repos: effective_cfg.allowed_repos.clone(),
        lock_exists: paths.lock_file().is_file(),
        git: probe_tool("git"),
        gh: probe_tool("gh"),
        herdr_app: probe_tool("herdr-app"),
    };

    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", style::bold("shepherd doctor"));
        println!(
            "  herdr home:     {} ({})",
            report.paths.herdr_home.display(),
            if report.herdr_home_exists {
                style::green("found")
            } else {
                style::red("missing")
            }
        );
        match (report.shipped_layouts, report.shipped_mods) {
            (Some(layouts), Some(mods)) => {
                println!(
                    "  installed.json: found ({layouts} shipped layouts, {mods} shipped mods)"
                );
            }
            _ => {
                println!(
                    "  installed.json: {}",
                    if report.installed_json_exists {
                        "found"
                    } else {
                        "missing"
                    }
                );
            }
        }
        println!(
            "  config dir:     {} (config.toml: {}, lock.toml: {})",
            report.paths.config_dir.display(),
            if report.config_exists { "yes" } else { "no" },
            if report.lock_exists { "yes" } else { "no" }
        );
        if let Some(sys) = &report.paths.system_config_path {
            println!(
                "  system config:  {} ({})",
                sys.display(),
                if report.system_config_exists {
                    "found"
                } else {
                    "none"
                }
            );
        }
        println!(
            "  managed policy: {} ({})",
            report.managed_config_path.display(),
            if report.managed_config_exists {
                style::green("enforced")
            } else {
                style::dim("none")
            }
        );
        if !report.allowed_orgs.is_empty() || !report.allowed_repos.is_empty() {
            println!(
                "  allowed:        orgs [{}], repos [{}]",
                report.allowed_orgs.join(", "),
                report.allowed_repos.join(", ")
            );
        }
        println!(
            "  default repo:   {}",
            report.default_repo.as_deref().unwrap_or("(none)")
        );
        println!(
            "  github:         {} ({})",
            report.github_host, report.git_protocol
        );
        println!("  cache dir:      {}", report.paths.cache_dir.display());
        println!("  backups dir:    {}", report.backups_dir.display());
        print_tool("git (required)", &report.git);
        print_tool("gh (optional)", &report.gh);
        print_tool("herdr-app (opt)", &report.herdr_app);
    }

    Ok(())
}

fn print_tool(label: &str, status: &ToolStatus) {
    match (&status.available, &status.version) {
        (true, Some(ver)) => println!("  {label:<15} {}", style::green(ver)),
        (true, None) => println!("  {label:<15} {}", style::green("available")),
        (false, _) if label.contains("required") => {
            println!("  {label:<15} {}", style::red_bold("not found"))
        }
        (false, _) => println!("  {label:<15} {}", style::yellow("not found")),
    }
}
