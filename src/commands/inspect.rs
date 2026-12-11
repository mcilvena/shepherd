//! `shepherd inspect <package>`: resolve a package and report its files, layout mod
//! references, validation issues, and static capability audit before installing.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::allowlist;
use crate::audit;
use crate::commands::list::package_issues;
use crate::commands::repo::{is_default_repo, short_sha};
use crate::commands::repo_init::validate_package_name;
use crate::commands::scratch::ScratchDir;
use crate::config;
use crate::discovery::{self, IssueSeverity, RepoDiscovery, ValidationIssue};
use crate::error::{Result, ShepherdError};
use crate::git::{self, GitClient};
use crate::herdr::ShippedInventory;
use crate::model::{CapabilityFinding, CapabilityKind, Config, DiscoveredPackage, PackageKind};
use crate::paths::AppPaths;

/// Parsed form of a `<package>` argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PackageSpec {
    /// Bare `<pkg>`: resolved against `default_repo`, then across configured repos.
    Bare { package: String },
    /// `<alias>/<pkg>` where `<alias>` is a configured repository alias.
    Configured { alias: String, package: String },
    /// Ad-hoc `owner/repo[:pkg]`, Git URL, local path, or `herdr.dev/...` reference.
    AdHoc {
        remote: String,
        package: Option<String>,
    },
}

/// How a package's repository was resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoSourceKind {
    /// A configured repository alias read from the local cache.
    Configured,
    /// An ad-hoc remote cloned into a temporary directory.
    AdHoc,
}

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
    pub issues: Vec<ValidationIssue>,
    pub error_count: usize,
    pub warning_count: usize,
    pub capabilities: Vec<CapabilityKind>,
    pub findings: Vec<CapabilityFinding>,
}

/// A package located in a repository checkout (cached or temporary).
struct ResolvedPackage {
    repo: String,
    source: RepoSourceKind,
    resolved_remote: Option<String>,
    repo_root: PathBuf,
    discovery: RepoDiscovery,
    package: DiscoveredPackage,
    /// Keeps an ad-hoc clone alive until the report is built.
    _scratch: Option<ScratchDir>,
}

/// Execute `shepherd inspect <package>`.
pub fn run(paths: &AppPaths, package: &str, json_output: bool) -> Result<()> {
    let report = inspect_package(paths, package)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }
    Ok(())
}

/// Resolve `spec` and build an [`InspectReport`]. Never mutates `config.toml`.
pub fn inspect_package(paths: &AppPaths, spec: &str) -> Result<InspectReport> {
    let cfg = config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;
    let resolved = match parse_package_spec(spec, &cfg)? {
        PackageSpec::Configured { alias, package } => {
            resolve_configured(paths, &cfg, &alias, &package)?
        }
        PackageSpec::Bare { package } => resolve_bare(paths, &cfg, &package)?,
        PackageSpec::AdHoc { remote, package } => {
            let (resolved, found) = clone_ad_hoc(&cfg, &remote)?;
            select_ad_hoc_package(resolved, found, &remote, package.as_deref())?
        }
    };

    let inventory = if paths.installed_json().is_file() {
        Some(ShippedInventory::load(&paths.installed_json())?)
    } else {
        None
    };
    build_report(resolved, inventory.as_ref())
}

/// Parse a `<package>` argument according to the addressing rules in `docs/ARCHITECTURE.md`.
pub fn parse_package_spec(raw: &str, cfg: &Config) -> Result<PackageSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ShepherdError::InvalidPackageName {
            name: raw.to_string(),
            reason: "package identifier cannot be empty".to_string(),
        });
    }

    let is_bare = !trimmed.contains(['/', '\\', ':']) && !matches!(trimmed, "." | ".." | "~");
    if is_bare {
        validate_package_name(trimmed)?;
        return Ok(PackageSpec::Bare {
            package: trimmed.to_string(),
        });
    }

    if !trimmed.contains([':', '\\'])
        && let Some((alias, pkg)) = trimmed.split_once('/')
        && !pkg.contains('/')
        && cfg.repos.iter().any(|r| r.alias == alias)
    {
        validate_package_name(pkg)?;
        return Ok(PackageSpec::Configured {
            alias: alias.to_string(),
            package: pkg.to_string(),
        });
    }

    let (remote, package) = split_package_suffix(trimmed);
    if let Some(pkg) = package {
        validate_package_name(pkg)?;
    }
    Ok(PackageSpec::AdHoc {
        remote: remote.to_string(),
        package: package.map(str::to_string),
    })
}

/// Split an optional trailing `:<pkg>` selector off an ad-hoc remote.
///
/// The suffix is only treated as a package selector when it is a plain name (letters, digits,
/// `-`, `_`), so SCP-style remotes (`git@host:owner/repo`), URL ports (`host:22/...`), and
/// Windows drive prefixes (`C:\...`) are left intact.
fn split_package_suffix(raw: &str) -> (&str, Option<&str>) {
    if let Some((left, right)) = raw.rsplit_once(':') {
        let left_is_drive = left.len() == 1 && left.as_bytes()[0].is_ascii_alphabetic();
        let right_is_name = !right.is_empty()
            && right
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
        let left_lacks_path = left.ends_with("//") || !left.contains(['/', '\\', '@']);
        if right_is_name && !left_is_drive && !left.is_empty() && !left_lacks_path {
            return (left, Some(right));
        }
    }
    (raw, None)
}

fn resolve_configured(
    paths: &AppPaths,
    cfg: &Config,
    alias: &str,
    package: &str,
) -> Result<ResolvedPackage> {
    let (repo_root, found) = discover_cached(paths, cfg, alias)?;
    let Some(pkg) = found.packages.iter().find(|p| p.name == package).cloned() else {
        return Err(ShepherdError::PackageNotFound {
            package: package.to_string(),
            repo: format!("repository '{alias}'"),
            available: available_suffix(&found),
        });
    };
    Ok(ResolvedPackage {
        repo: alias.to_string(),
        source: RepoSourceKind::Configured,
        resolved_remote: None,
        repo_root,
        discovery: found,
        package: pkg,
        _scratch: None,
    })
}

fn discover_cached(
    paths: &AppPaths,
    cfg: &Config,
    alias: &str,
) -> Result<(PathBuf, RepoDiscovery)> {
    if !cfg.repos.iter().any(|r| r.alias == alias) {
        return Err(ShepherdError::RepoNotFound {
            alias: alias.to_string(),
        });
    }
    let repo_root = GitClient::repo_dir(paths.repos_cache_dir(), alias)?;
    if !repo_root.join(".git").exists() {
        return Err(ShepherdError::RepoNotCached {
            alias: alias.to_string(),
        });
    }
    let found = discovery::discover_repo(&repo_root)?;
    Ok((repo_root, found))
}

fn resolve_bare(paths: &AppPaths, cfg: &Config, package: &str) -> Result<ResolvedPackage> {
    // Errors from the default repository are deferred so that an unambiguous match in another
    // configured repository can still be used; they surface only if nothing else matches.
    let mut deferred: Option<ShepherdError> = None;
    let default_repo = cfg
        .default_repo
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut searched_alias: Option<String> = None;

    if let Some(default_value) = default_repo {
        if let Some(source) = cfg
            .repos
            .iter()
            .find(|r| is_default_repo(Some(default_value), r))
        {
            searched_alias = Some(source.alias.clone());
            match resolve_configured(paths, cfg, &source.alias, package) {
                Ok(resolved) => return Ok(resolved),
                Err(err) => deferred = Some(err),
            }
        } else {
            match clone_ad_hoc(cfg, default_value) {
                Ok((resolved, found)) => {
                    if let Some(pkg) = found.packages.iter().find(|p| p.name == package).cloned() {
                        return Ok(ResolvedPackage {
                            discovery: found,
                            package: pkg,
                            ..resolved
                        });
                    }
                    deferred = Some(ShepherdError::PackageNotFound {
                        package: package.to_string(),
                        repo: format!("default repository '{default_value}'"),
                        available: available_suffix(&found),
                    });
                }
                Err(err) => deferred = Some(err),
            }
        }
    }

    let mut matches: Vec<(String, PathBuf, RepoDiscovery, DiscoveredPackage)> = Vec::new();
    for source in &cfg.repos {
        if searched_alias.as_deref() == Some(source.alias.as_str()) {
            continue;
        }
        let repo_root = GitClient::repo_dir(paths.repos_cache_dir(), &source.alias)?;
        if !repo_root.join(".git").exists() {
            continue;
        }
        let found = discovery::discover_repo(&repo_root)?;
        if let Some(pkg) = found.packages.iter().find(|p| p.name == package).cloned() {
            matches.push((source.alias.clone(), repo_root, found, pkg));
        }
    }

    match matches.len() {
        0 => Err(deferred.unwrap_or_else(|| ShepherdError::PackageNotFound {
            package: package.to_string(),
            repo: "any synced configured repository".to_string(),
            available: " (run `shepherd repo sync` or `shepherd list --available`)".to_string(),
        })),
        1 => {
            let (alias, repo_root, found, pkg) = matches.remove(0);
            Ok(ResolvedPackage {
                repo: alias,
                source: RepoSourceKind::Configured,
                resolved_remote: None,
                repo_root,
                discovery: found,
                package: pkg,
                _scratch: None,
            })
        }
        _ => {
            let candidates: Vec<String> = matches
                .iter()
                .map(|(alias, _, _, _)| format!("{alias}/{package}"))
                .collect();
            Err(ShepherdError::AmbiguousPackage {
                package: package.to_string(),
                candidates: candidates.join(", "),
            })
        }
    }
}

/// Enforce the allowlist and clone `remote` into a scratch directory.
///
/// Returns a [`ResolvedPackage`] whose `package` is a placeholder (first discovered package,
/// or a default) alongside the full discovery result; callers select the real package.
fn clone_ad_hoc(cfg: &Config, remote: &str) -> Result<(ResolvedPackage, RepoDiscovery)> {
    allowlist::check_remote_allowed(remote, cfg)?;
    let resolved_remote = git::expand_remote(
        remote,
        cfg.effective_github_host(),
        cfg.effective_git_protocol(),
    );
    let scratch = ScratchDir::new("inspect")?;
    let repo_root = scratch.path().join("repo");
    GitClient::clone_repo(&resolved_remote, &repo_root, None)?;
    let found = discovery::discover_repo(&repo_root)?;
    let placeholder = found
        .packages
        .first()
        .cloned()
        .unwrap_or(DiscoveredPackage {
            name: String::new(),
            kind: PackageKind::Mod,
            repo_rel_path: PathBuf::from("."),
            layout_file: None,
            mod_dirs: Vec::new(),
            keys_file: None,
            recipe_file: None,
            preview_file: None,
        });
    Ok((
        ResolvedPackage {
            repo: remote.to_string(),
            source: RepoSourceKind::AdHoc,
            resolved_remote: Some(resolved_remote),
            repo_root,
            discovery: found.clone(),
            package: placeholder,
            _scratch: Some(scratch),
        },
        found,
    ))
}

fn select_ad_hoc_package(
    resolved: ResolvedPackage,
    found: RepoDiscovery,
    remote: &str,
    package: Option<&str>,
) -> Result<ResolvedPackage> {
    let pkg = match package {
        Some(name) => found
            .packages
            .iter()
            .find(|p| p.name == name)
            .cloned()
            .ok_or_else(|| ShepherdError::PackageNotFound {
                package: name.to_string(),
                repo: format!("'{remote}'"),
                available: available_suffix(&found),
            })?,
        None => match found.packages.len() {
            0 => {
                return Err(ShepherdError::ValidationFailed {
                    target: remote.to_string(),
                    details: "no Herdr layout or mod packages were discovered".to_string(),
                });
            }
            1 => found.packages[0].clone(),
            _ => {
                return Err(ShepherdError::PackageRequired {
                    repo: remote.to_string(),
                    available: package_names(&found).join(", "),
                });
            }
        },
    };
    Ok(ResolvedPackage {
        discovery: found,
        package: pkg,
        ..resolved
    })
}

fn package_names(found: &RepoDiscovery) -> Vec<String> {
    found.packages.iter().map(|p| p.name.clone()).collect()
}

fn available_suffix(found: &RepoDiscovery) -> String {
    let names = package_names(found);
    if names.is_empty() {
        " (repository contains no packages)".to_string()
    } else {
        format!(" (available: {})", names.join(", "))
    }
}

fn build_report(
    resolved: ResolvedPackage,
    inventory: Option<&ShippedInventory>,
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
        issues,
        error_count,
        warning_count,
        capabilities,
        findings,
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
    println!("Package:  {} ({})", report.name, report.kind);
    match &report.commit_sha {
        Some(sha) => println!(
            "Repo:     {} [{source_note}] @ {}",
            report.repo,
            short_sha(sha)
        ),
        None => println!("Repo:     {} [{source_note}]", report.repo),
    }
    println!("Path:     {}", report.repo_rel_path.display());
    if let Some(summary) = &report.recipe_summary {
        println!("Summary:  {summary}");
    }

    println!("Files:");
    if let Some(f) = &report.layout_file {
        println!("  layout:  {}", f.display());
    }
    for dir in &report.mod_dirs {
        println!("  mod:     {}", dir.display());
    }
    if let Some(f) = &report.keys_file {
        println!("  keys:    {}", f.display());
    }
    if let Some(f) = &report.recipe_file {
        println!("  recipe:  {}", f.display());
    }
    if let Some(f) = &report.preview_file {
        println!("  preview: {}", f.display());
    }

    if report.layout_file.is_some() {
        println!("Layout mod references:");
        if report.layout_mod_refs.is_empty() {
            println!("  (none)");
        }
        for r in &report.layout_mod_refs {
            let detail = match (r.source, &r.provided_by) {
                (ModRefSource::Bundled, _) => "bundled with this package".to_string(),
                (ModRefSource::Shipped, _) => "shipped with Herdr".to_string(),
                (ModRefSource::Sibling, Some(p)) => {
                    format!("dependency from sibling package '{p}'")
                }
                (ModRefSource::Sibling, None) => "dependency from sibling package".to_string(),
                (ModRefSource::External, _) => {
                    "EXTERNAL: not bundled, not shipped, and not found in this repository"
                        .to_string()
                }
            };
            println!("  {}: {detail}", r.name);
        }
    }

    println!("Validation:");
    if report.issues.is_empty() {
        println!("  no issues");
    }
    for issue in &report.issues {
        let label = match issue.severity {
            IssueSeverity::Error => "ERROR",
            IssueSeverity::Warning => "warning",
        };
        println!("  {label}: {}: {}", issue.path.display(), issue.message);
    }
    if report.error_count > 0 {
        println!(
            "  !! {} error(s) found; this package must not be installed until they are fixed.",
            report.error_count
        );
    }

    if report.capabilities.is_empty() {
        println!("Capabilities: none detected");
    } else {
        let labels: Vec<&str> = report
            .capabilities
            .iter()
            .map(|k| capability_label(*k))
            .collect();
        println!("Capabilities: {}", labels.join(", "));
        for f in &report.findings {
            let location = match f.line {
                Some(line) => format!("{}:{line}", f.file.display()),
                None => f.file.display().to_string(),
            };
            println!("  [{}] {location}: {}", capability_label(f.kind), f.detail);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RepoSource;

    fn cfg_with_alias(alias: &str) -> Config {
        Config {
            repos: vec![RepoSource {
                alias: alias.to_string(),
                remote: "acme/herdr-packages".to_string(),
                default_ref: None,
            }],
            ..Config::default()
        }
    }

    #[test]
    fn parses_bare_package() {
        let cfg = Config::default();
        assert_eq!(
            parse_package_spec("pr-sidebar", &cfg).unwrap(),
            PackageSpec::Bare {
                package: "pr-sidebar".to_string()
            }
        );
        assert!(parse_package_spec("Bad Name", &cfg).is_err());
        assert!(parse_package_spec("", &cfg).is_err());
    }

    #[test]
    fn parses_configured_alias_before_owner_repo() {
        let cfg = cfg_with_alias("acme");
        assert_eq!(
            parse_package_spec("acme/pr-sidebar", &cfg).unwrap(),
            PackageSpec::Configured {
                alias: "acme".to_string(),
                package: "pr-sidebar".to_string()
            }
        );
        assert_eq!(
            parse_package_spec("other/repo", &cfg).unwrap(),
            PackageSpec::AdHoc {
                remote: "other/repo".to_string(),
                package: None
            }
        );
    }

    #[test]
    fn parses_ad_hoc_forms_and_package_suffix() {
        let cfg = Config::default();
        let cases = [
            ("owner/repo:pkg", "owner/repo", Some("pkg")),
            ("owner/repo", "owner/repo", None),
            (
                "https://github.com/owner/repo.git:pkg",
                "https://github.com/owner/repo.git",
                Some("pkg"),
            ),
            (
                "git@github.com:owner/repo.git",
                "git@github.com:owner/repo.git",
                None,
            ),
            (
                "git@github.com:owner/repo.git:pkg",
                "git@github.com:owner/repo.git",
                Some("pkg"),
            ),
            (
                "ssh://git@host:2222/owner/repo",
                "ssh://git@host:2222/owner/repo",
                None,
            ),
            (
                "herdr.dev/layouts/owner/name",
                "herdr.dev/layouts/owner/name",
                None,
            ),
            ("/tmp/some/repo:pkg", "/tmp/some/repo", Some("pkg")),
            ("C:\\repos\\herdr", "C:\\repos\\herdr", None),
            ("./local-repo", "./local-repo", None),
        ];
        for (input, remote, pkg) in cases {
            assert_eq!(
                parse_package_spec(input, &cfg).unwrap(),
                PackageSpec::AdHoc {
                    remote: remote.to_string(),
                    package: pkg.map(str::to_string)
                },
                "input: {input}"
            );
        }
    }

    #[test]
    fn rejects_invalid_package_selector() {
        let cfg = Config::default();
        assert!(parse_package_spec("owner/repo:Bad_Name", &cfg).is_err());
    }
}
