use serde::Serialize;

use crate::config;
use crate::error::Result;
use crate::git::{ToolStatus, probe_tool};
use crate::herdr::ShippedInventory;
use crate::paths::AppPaths;

#[derive(Debug, Serialize)]
struct DoctorReport {
    paths: AppPaths,
    herdr_home_exists: bool,
    installed_json_exists: bool,
    shipped_layouts: Option<usize>,
    shipped_mods: Option<usize>,
    config_exists: bool,
    default_repo: Option<String>,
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
    let default_repo = if config_exists {
        config::load(&config_path)?.default_repo
    } else {
        None
    };

    let report = DoctorReport {
        paths: paths.clone(),
        herdr_home_exists,
        installed_json_exists,
        shipped_layouts,
        shipped_mods,
        config_exists,
        default_repo,
        lock_exists: paths.lock_file().is_file(),
        git: probe_tool("git"),
        gh: probe_tool("gh"),
        herdr_app: probe_tool("herdr-app"),
    };

    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("shepard doctor");
        println!(
            "  herdr home:     {} ({})",
            report.paths.herdr_home.display(),
            if report.herdr_home_exists {
                "found"
            } else {
                "missing"
            }
        );
        match (report.shipped_layouts, report.shipped_mods) {
            (Some(layouts), Some(mods)) => {
                println!("  installed.json: found ({layouts} shipped layouts, {mods} shipped mods)");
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
        println!(
            "  default repo:   {}",
            report.default_repo.as_deref().unwrap_or("(none)")
        );
        println!("  cache dir:      {}", report.paths.cache_dir.display());
        print_tool("git (required)", &report.git);
        print_tool("gh (optional)", &report.gh);
        print_tool("herdr-app (opt)", &report.herdr_app);
    }

    Ok(())
}

fn print_tool(label: &str, status: &ToolStatus) {
    match (&status.available, &status.version) {
        (true, Some(ver)) => println!("  {label:<15} {ver}"),
        (true, None) => println!("  {label:<15} available"),
        (false, _) => println!("  {label:<15} not found"),
    }
}
