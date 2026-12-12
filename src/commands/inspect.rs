//! `shepherd inspect <package>`: resolve a package and report its files, layout mod
//! references, validation issues, and static capability audit before installing.

use anstream::println;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::audit;
use crate::commands::list::package_issues;
use crate::commands::repo::short_sha;
pub use crate::commands::resolve::{PackageSpec, RepoSourceKind, parse_package_spec};
use crate::commands::resolve::{ResolvedPackage, resolve_package};
use crate::config;
use crate::discovery::{self, IssueSeverity, RepoDiscovery, ValidationIssue};
use crate::error::Result;
use crate::git::GitClient;
use crate::herdr::ShippedInventory;
use crate::model::{CapabilityFinding, CapabilityKind, DiscoveredPackage, PackageKind};
use crate::modinfo::{self, ModLaunch};
use crate::paths::AppPaths;
use crate::style;

/// Where a mod referenced by a layout comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModRefSource {
    /// Bundled in the layout package's own `mods/` directory.
    Bundled,
    /// Shipped with Herdr (listed in `installed.json`).
    Shipped,
    /// Provided by another package in the same repository (installed as a dependency).
    Sibling,
    /// Not found in the package, its repository, or Herdr's shipped inventory.
    External,
}

/// A mod referenced by the package's layout JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LayoutModRef {
    pub name: String,
    pub source: ModRefSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provided_by: Option<String>,
}

/// Full `inspect` report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InspectReport {
    pub name: String,
    pub kind: PackageKind,
    pub repo: String,
    pub source: RepoSourceKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_remote: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    pub repo_rel_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout_file: Option<PathBuf>,
    pub mod_dirs: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipe_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_file: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipe_summary: Option<String>,
    pub layout_mod_refs: Vec<LayoutModRef>,
    /// How each bundled mod appears in Herdr (from its `mod.json`).
    pub launch: Vec<ModLaunch>,
    pub issues: Vec<ValidationIssue>,
    pub error_count: usize,
    pub warning_count: usize,
    pub capabilities: Vec<CapabilityKind>,
    pub findings: Vec<CapabilityFinding>,
    /// Code around findings, kept only for `--explain` and never serialised.
    #[serde(skip)]
    pub snippets: Vec<crate::explain::Snippet>,
    /// Plain-language explanation from the user's local agent (`--explain`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<ExplanationOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explain_error: Option<String>,
}

/// The agent's answer, with the command that produced it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExplanationOut {
    pub command: String,
    pub text: String,
    pub cached: bool,
    /// Always `true`: the text is advice from a model, not a scanner result.
    pub ai_generated: bool,
}

/// Execute `shepherd inspect <package>`.
/// Options for `inspect --explain`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ExplainOpts {
    pub enabled: bool,
    /// Share OS and installed-package names with the agent.
    pub context: bool,
}

pub fn run(paths: &AppPaths, package: &str, json_output: bool, explain: ExplainOpts) -> Result<()> {
    // Check policy and configuration first, so a misconfigured --explain fails before any work.
    let command = if explain.enabled {
        Some(explain_command(paths)?)
    } else {
        None
    };
    let mut report = inspect_package_with(paths, package, explain.enabled)?;

    if json_output {
        if let Some(command) = &command {
            attach_explanation(paths, command, explain.context, &mut report, false);
        }
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }

    print_human(&report);
    if let Some(command) = &command {
        attach_explanation(paths, command, explain.context, &mut report, true);
        print_explanation(&report);
    }
    Ok(())
}

/// The user's explain command, after checking that policy allows it.
fn explain_command(paths: &AppPaths) -> Result<String> {
    use crate::error::ShepherdError;
    let cfg = config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;
    if cfg.explain_allowed == Some(false) {
        return Err(ShepherdError::ExplainUnavailable {
            reason: "--explain is turned off by your administrator's policy".to_string(),
        });
    }
    let Some(command) = cfg.explain_command.filter(|c| !c.trim().is_empty()) else {
        return Err(ShepherdError::ExplainUnavailable {
            reason: "--explain needs a local agent command. Set one, for example:\n  \
                     shepherd config set explain_command 'claude -p --tools \"\"'\n  \
                     shepherd config set explain_command 'agy --sandbox --print={prompt}'\n\
                     The command runs without a shell. It gets the prompt on stdin, or in place of \
                     {prompt} if that appears in an argument."
                .to_string(),
        });
    };
    crate::explain::split_command(&command)?;
    Ok(command)
}

fn attach_explanation(
    paths: &AppPaths,
    command: &str,
    context: bool,
    report: &mut InspectReport,
    announce: bool,
) {
    let machine = context.then(|| crate::explain::machine_context(paths));
    let omitted = report.findings.len().saturating_sub(report.snippets.len());
    let program = crate::explain::split_command(command)
        .ok()
        .and_then(|v| v.into_iter().next())
        .map(|p| {
            std::path::Path::new(&p)
                .file_name()
                .map_or(p.clone(), |n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    if announce {
        let kb = report.snippets.iter().map(|s| s.code.len()).sum::<usize>() / 1024;
        eprintln!(
            "\nAsking `{program}` to explain this: it will receive about {} KB of the package's code{}. \
             Ctrl-C to cancel.",
            kb.max(1),
            if context {
                ", plus your OS and the names of your installed Herdr mods and layouts"
            } else {
                ""
            },
        );
    }
    match crate::explain::explain_report(
        paths,
        command,
        report,
        &report.snippets,
        omitted,
        machine.as_deref(),
        crate::explain::DEFAULT_TIMEOUT,
    ) {
        Ok((ex, _)) => {
            report.explanation = Some(ExplanationOut {
                command: program,
                text: ex.text,
                cached: ex.cached,
                ai_generated: true,
            });
        }
        Err(err) => report.explain_error = Some(err.to_string()),
    }
}

fn print_explanation(report: &InspectReport) {
    println!();
    if let Some(ex) = &report.explanation {
        println!(
            "{}",
            style::bold(format!(
                "Explanation (written by `{}`{})",
                ex.command,
                if ex.cached { ", from cache" } else { "" }
            ))
        );
        println!(
            "{}",
            style::dim(
                "AI-generated and can be wrong. The findings above are what the scanner saw."
            )
        );
        for line in ex.text.lines() {
            println!("  {line}");
        }
    } else if let Some(err) = &report.explain_error {
        eprintln!("warning: could not explain this package: {err}");
    }
}

/// Resolve `spec` and build an [`InspectReport`]. Never mutates `config.toml`.
pub fn inspect_package(paths: &AppPaths, spec: &str) -> Result<InspectReport> {
    inspect_package_with(paths, spec, false)
}

/// Like [`inspect_package`]; `with_snippets` also reads the code around each finding (for
/// `--explain`), which must happen before the scratch checkout is removed.
pub fn inspect_package_with(
    paths: &AppPaths,
    spec: &str,
    with_snippets: bool,
) -> Result<InspectReport> {
    let cfg = config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;
    let resolved = resolve_package(paths, &cfg, spec, None, false)?;

    let inventory = if paths.installed_json().is_file() {
        Some(ShippedInventory::load(&paths.installed_json())?)
    } else {
        None
    };
    build_report(resolved, inventory.as_ref(), with_snippets)
}

fn build_report(
    resolved: ResolvedPackage,
    inventory: Option<&ShippedInventory>,
    with_snippets: bool,
) -> Result<InspectReport> {
    let pkg = &resolved.package;
    let root = &resolved.repo_root;

    let mut issues: Vec<ValidationIssue> = package_issues(&resolved.discovery, pkg)
        .into_iter()
        .cloned()
        .collect();

    let layout_mod_refs = match &pkg.layout_file {
        Some(layout_rel) => {
            let refs = read_layout_refs(&root.join(layout_rel));
            classify_mod_refs(&refs, pkg, &resolved.discovery, inventory, &mut issues)
        }
        None => Vec::new(),
    };

    let findings = audit::audit_package(root, pkg)?;
    let capabilities = audit::unique_capabilities(&findings);
    let recipe_summary = pkg
        .recipe_file
        .as_ref()
        .and_then(|f| discovery::read_recipe_summary(&root.join(f)));
    let commit_sha = GitClient::head_sha(root).ok();
    let error_count = issues
        .iter()
        .filter(|i| i.severity == IssueSeverity::Error)
        .count();
    let warning_count = issues.len() - error_count;

    let (snippets, _) = if with_snippets {
        crate::explain::collect_snippets(root, &findings)
    } else {
        (Vec::new(), 0)
    };
    Ok(InspectReport {
        name: pkg.name.clone(),
        kind: pkg.kind,
        repo: resolved.repo.clone(),
        source: resolved.source,
        resolved_remote: resolved.resolved_remote.clone(),
        commit_sha,
        repo_rel_path: pkg.repo_rel_path.clone(),
        layout_file: pkg.layout_file.clone(),
        mod_dirs: pkg.mod_dirs.clone(),
        keys_file: pkg.keys_file.clone(),
        recipe_file: pkg.recipe_file.clone(),
        preview_file: pkg.preview_file.clone(),
        recipe_summary,
        layout_mod_refs,
        launch: modinfo::read_mod_launches(root, &pkg.mod_dirs),
        issues,
        error_count,
        warning_count,
        capabilities,
        findings,
        snippets,
        explanation: None,
        explain_error: None,
    })
}

/// Parse a layout JSON file and extract referenced mod names. Unreadable or invalid JSON yields
/// no references (discovery already reports those files as errors).
fn read_layout_refs(path: &Path) -> Vec<String> {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .map(|value| discovery::extract_layout_mod_refs(&value))
        .unwrap_or_default()
}

fn mod_dir_name(dir: &Path) -> Option<&str> {
    dir.file_name().and_then(|n| n.to_str())
}

fn classify_mod_refs(
    refs: &[String],
    pkg: &DiscoveredPackage,
    found: &RepoDiscovery,
    inventory: Option<&ShippedInventory>,
    issues: &mut Vec<ValidationIssue>,
) -> Vec<LayoutModRef> {
    refs.iter()
        .map(|name| {
            let shipped = inventory.is_some_and(|inv| inv.is_shipped_mod(name));
            if let Some(dir) = pkg
                .mod_dirs
                .iter()
                .find(|d| mod_dir_name(d) == Some(name.as_str()))
            {
                if shipped {
                    issues.push(ValidationIssue {
                        severity: IssueSeverity::Warning,
                        path: dir.clone(),
                        message: format!(
                            "bundled mod '{name}' has the same name as a Herdr-shipped mod and cannot be installed over it"
                        ),
                    });
                }
                return LayoutModRef {
                    name: name.clone(),
                    source: ModRefSource::Bundled,
                    provided_by: None,
                };
            }
            if shipped {
                return LayoutModRef {
                    name: name.clone(),
                    source: ModRefSource::Shipped,
                    provided_by: None,
                };
            }
            if let Some(sibling) = found.packages.iter().find(|other| {
                other.repo_rel_path != pkg.repo_rel_path
                    && other
                        .mod_dirs
                        .iter()
                        .any(|d| mod_dir_name(d) == Some(name.as_str()))
            }) {
                return LayoutModRef {
                    name: name.clone(),
                    source: ModRefSource::Sibling,
                    provided_by: Some(sibling.name.clone()),
                };
            }
            LayoutModRef {
                name: name.clone(),
                source: ModRefSource::External,
                provided_by: None,
            }
        })
        .collect()
}

/// Stable snake_case label for a capability kind (matches its JSON form).
pub fn capability_label(kind: CapabilityKind) -> &'static str {
    match kind {
        CapabilityKind::Exec => "exec",
        CapabilityKind::HerdrCore => "herdr_core",
        CapabilityKind::NetworkFetch => "network_fetch",
        CapabilityKind::Filesystem => "filesystem",
        CapabilityKind::HelperScript => "helper_script",
    }
}

fn print_human(report: &InspectReport) {
    let source_note = match report.source {
        RepoSourceKind::Configured => "configured",
        RepoSourceKind::AdHoc => "ad-hoc",
    };
    println!(
        "{}  {} {}",
        style::dim("Package:"),
        style::name(&report.name),
        style::magenta(format!("({})", report.kind))
    );
    match &report.commit_sha {
        Some(sha) => println!(
            "{}     {} [{source_note}] @ {}",
            style::dim("Repo:"),
            style::cyan(&report.repo),
            style::dim(short_sha(sha))
        ),
        None => println!(
            "{}     {} [{source_note}]",
            style::dim("Repo:"),
            style::cyan(&report.repo)
        ),
    }
    println!(
        "{}     {}",
        style::dim("Path:"),
        report.repo_rel_path.display()
    );
    if let Some(summary) = &report.recipe_summary {
        println!("{}  {summary}", style::dim("Summary:"));
    }

    if !report.launch.is_empty() {
        println!("{}", style::bold("How it opens:"));
        for m in &report.launch {
            println!(
                "  {}  {}",
                style::dim(format!("{}:", m.name)),
                modinfo::describe(m)
            );
        }
    }

    println!("{}", style::bold("Files:"));
    if let Some(f) = &report.layout_file {
        println!("  {}  {}", style::dim("layout: "), f.display());
    }
    for dir in &report.mod_dirs {
        println!("  {}  {}", style::dim("mod:    "), dir.display());
    }
    if let Some(f) = &report.keys_file {
        println!("  {}  {}", style::dim("keys:   "), f.display());
    }
    if let Some(f) = &report.recipe_file {
        println!("  {}  {}", style::dim("recipe: "), f.display());
    }
    if let Some(f) = &report.preview_file {
        println!("  {} {}", style::dim("preview:"), f.display());
    }

    if report.layout_file.is_some() {
        println!("{}", style::bold("Layout mod references:"));
        if report.layout_mod_refs.is_empty() {
            println!("  {}", style::dim("(none)"));
        }
        for r in &report.layout_mod_refs {
            let detail = match (r.source, &r.provided_by) {
                (ModRefSource::Bundled, _) => style::green("bundled with this package"),
                (ModRefSource::Shipped, _) => style::dim("shipped with Herdr"),
                (ModRefSource::Sibling, Some(p)) => {
                    style::yellow(format!("dependency from sibling package '{p}'"))
                }
                (ModRefSource::Sibling, None) => style::yellow("dependency from sibling package"),
                (ModRefSource::External, _) => style::red_bold(
                    "EXTERNAL: not bundled, not shipped, and not found in this repository",
                ),
            };
            println!("  {}: {detail}", style::cyan(&r.name));
        }
    }

    println!("{}", style::bold("Validation:"));
    if report.issues.is_empty() {
        println!("  {}", style::green("no issues"));
    }
    for issue in &report.issues {
        let label = match issue.severity {
            IssueSeverity::Error => style::red_bold("ERROR"),
            IssueSeverity::Warning => style::yellow("warning"),
        };
        println!("  {label}: {}: {}", issue.path.display(), issue.message);
    }
    if report.error_count > 0 {
        println!(
            "  {}",
            style::red_bold(format!(
                "!! {} error(s) found; this package must not be installed until they are fixed.",
                report.error_count
            ))
        );
    }

    if report.capabilities.is_empty() {
        println!(
            "{} {}",
            style::bold("Capabilities:"),
            style::green("none detected")
        );
    } else {
        println!(
            "{} {}",
            style::bold("Capabilities:"),
            style::capabilities(report.capabilities.iter().copied())
        );
        for f in &report.findings {
            let location = match f.line {
                Some(line) => format!("{}:{line}", f.file.display()),
                None => f.file.display().to_string(),
            };
            println!(
                "  [{}] {}: {}",
                style::capability(f.kind),
                style::dim(location),
                f.detail
            );
            if let Some(ev) = &f.evidence {
                println!("      {} {ev}", style::dim("as written:"));
            }
        }
    }
}
