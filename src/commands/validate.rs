//! `shepherd validate [path]`: convention, JSON, hygiene, capability, and `herdr-app check`
//! validation of a layout/mod repository for local and PR CI use.

use crate::style;
use anstream::println;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::audit;
use crate::commands::scratch::{ScratchDir, copy_dir_recursive};
use crate::discovery::{self, IssueSeverity, RepoLayoutKind, ValidationIssue};
use crate::error::{Result, ShepherdError};
use crate::model::{CapabilityFinding, CapabilityKind, PackageKind};

/// Per-package result of `validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidatedPackage {
    pub name: String,
    pub kind: PackageKind,
    pub repo_rel_path: PathBuf,
    pub mod_dirs: Vec<PathBuf>,
    pub capabilities: Vec<CapabilityKind>,
    pub findings: Vec<CapabilityFinding>,
}

/// Result of running `herdr-app check` against one mod directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModCheckResult {
    pub mod_dir: PathBuf,
    pub passed: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub output: String,
}

/// Full `validate` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ValidateReport {
    pub path: PathBuf,
    pub layout_kind: RepoLayoutKind,
    pub passed: bool,
    pub error_count: usize,
    pub warning_count: usize,
    pub packages: Vec<ValidatedPackage>,
    pub issues: Vec<ValidationIssue>,
    pub check_skipped: bool,
    pub checks: Vec<ModCheckResult>,
}

/// Execute `shepherd validate`. Prints the report, then fails if any error-level issue was found.
pub fn run(path: &Path, skip_check: bool, json_output: bool) -> Result<()> {
    let report = validate_repo(path, skip_check)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }

    if report.passed {
        Ok(())
    } else {
        Err(ShepherdError::ValidationFailed {
            target: path.display().to_string(),
            details: format!(
                "{} error(s), {} warning(s)",
                report.error_count, report.warning_count
            ),
        })
    }
}

/// Validate the repository (or package directory) at `path` and build a report.
///
/// Returns `Err` only for infrastructure failures (unreadable path, missing `herdr-app`);
/// validation problems are recorded in [`ValidateReport::issues`].
pub fn validate_repo(path: &Path, skip_check: bool) -> Result<ValidateReport> {
    let found = discovery::discover_repo(path)?;
    let mut issues = found.issues.clone();

    if found.packages.is_empty() {
        issues.push(ValidationIssue {
            severity: IssueSeverity::Error,
            path: PathBuf::from("."),
            message: "no Herdr packages found (expected `layouts/` or `mods/` at the root, or package folders containing them)".to_string(),
        });
    }

    let mut packages = Vec::with_capacity(found.packages.len());
    for pkg in &found.packages {
        let findings = audit::audit_package(path, pkg)?;
        packages.push(ValidatedPackage {
            name: pkg.name.clone(),
            kind: pkg.kind,
            repo_rel_path: pkg.repo_rel_path.clone(),
            mod_dirs: pkg.mod_dirs.clone(),
            capabilities: audit::unique_capabilities(&findings),
            findings,
        });
    }

    let mut checks = Vec::new();
    if !skip_check {
        let mod_dirs: Vec<&PathBuf> = found.packages.iter().flat_map(|p| &p.mod_dirs).collect();
        if !mod_dirs.is_empty() {
            // `herdr-app check` writes `jsconfig.json` / `*.d.ts` next to the mod, so run it
            // against staged copies to keep the working tree clean.
            let staging = ScratchDir::new("validate")?;
            for (idx, rel) in mod_dirs.into_iter().enumerate() {
                let result = run_herdr_check(path, rel, staging.path(), idx)?;
                if !result.passed {
                    let detail = if result.output.is_empty() {
                        "no output".to_string()
                    } else {
                        result.output.clone()
                    };
                    issues.push(ValidationIssue {
                        severity: IssueSeverity::Error,
                        path: rel.clone(),
                        message: format!("`herdr-app check` failed: {detail}"),
                    });
                }
                checks.push(result);
            }
        }
    }

    let error_count = issues
        .iter()
        .filter(|i| i.severity == IssueSeverity::Error)
        .count();
    let warning_count = issues.len() - error_count;

    Ok(ValidateReport {
        path: path.to_path_buf(),
        layout_kind: found.layout_kind,
        passed: error_count == 0,
        error_count,
        warning_count,
        packages,
        issues,
        check_skipped: skip_check,
        checks,
    })
}

fn run_herdr_check(
    repo_root: &Path,
    rel: &Path,
    staging_root: &Path,
    idx: usize,
) -> Result<ModCheckResult> {
    let mod_name = rel
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| "mod".into());
    let staged = staging_root.join(idx.to_string()).join(mod_name);
    copy_dir_recursive(&repo_root.join(rel), &staged)?;

    let output = Command::new("herdr-app")
        .arg("check")
        .arg(&staged)
        .output()
        .map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                ShepherdError::ToolUnavailable {
                    tool: "herdr-app",
                    hint: "install herdr-app or pass --skip-check",
                }
            } else {
                ShepherdError::Io(err)
            }
        })?;

    let mut combined = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !stderr.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&stderr);
    }
    // Report the repository-relative path rather than the temporary staging path.
    let staged_str = staged.to_string_lossy();
    let combined = combined
        .replace(staged_str.as_ref(), &rel.display().to_string())
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");

    Ok(ModCheckResult {
        mod_dir: rel.to_path_buf(),
        passed: output.status.success(),
        output: if output.status.success() {
            String::new()
        } else {
            combined
        },
    })
}

fn print_human(report: &ValidateReport) {
    println!(
        "{} {} {}",
        style::bold("Validating"),
        style::cyan(report.path.display()),
        style::dim(format!(
            "({}, {} package(s))",
            report.layout_kind,
            report.packages.len()
        ))
    );

    for pkg in &report.packages {
        let caps = if pkg.capabilities.is_empty() {
            style::green("none")
        } else {
            style::capabilities(pkg.capabilities.iter().copied())
        };
        println!(
            "  {} {} at {}  capabilities: {caps}",
            style::name(&pkg.name),
            style::magenta(format!("[{}]", pkg.kind)),
            pkg.repo_rel_path.display()
        );
        for f in &pkg.findings {
            let location = match f.line {
                Some(line) => format!("{}:{line}", f.file.display()),
                None => f.file.display().to_string(),
            };
            println!(
                "      [{}] {}: {}",
                style::capability(f.kind),
                style::dim(location),
                f.detail
            );
        }
    }

    if report.check_skipped {
        println!(
            "herdr-app check: {}",
            style::yellow("skipped (--skip-check)")
        );
    } else if !report.checks.is_empty() {
        println!("{}", style::bold("herdr-app check:"));
        for check in &report.checks {
            let status = if check.passed {
                style::green("pass")
            } else {
                style::red_bold("FAIL")
            };
            println!("  {status}  {}", check.mod_dir.display());
        }
    }

    if !report.issues.is_empty() {
        println!("{}", style::bold("Issues:"));
        for issue in &report.issues {
            let label = match issue.severity {
                IssueSeverity::Error => style::red_bold("ERROR"),
                IssueSeverity::Warning => style::yellow("warning"),
            };
            println!("  {label}: {}: {}", issue.path.display(), issue.message);
        }
    }

    println!(
        "{} {} ({} error(s), {} warning(s))",
        style::bold("Result:"),
        if report.passed {
            style::green(style::bold("passed"))
        } else {
            style::red_bold("FAILED")
        },
        report.error_count,
        report.warning_count
    );
}
