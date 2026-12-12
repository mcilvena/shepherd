//! `shepherd list`: installed (lockfile) and available (configured repo cache) packages.

use crate::style;
use anstream::println;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::commands::repo::short_sha;
use crate::config;
use crate::discovery::{self, IssueSeverity, RepoDiscovery};
use crate::error::{Result, ShepherdError};
use crate::git::GitClient;
use crate::model::{DiscoveredPackage, InstalledRecord, Lockfile, PackageKind};
use crate::paths::AppPaths;

/// A package recorded in `lock.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledEntry {
    pub name: String,
    pub installed_as: String,
    pub kind: PackageKind,
    pub repo_alias: String,
    pub repo_rel_path: PathBuf,
    pub commit_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracked_ref: Option<String>,
    pub explicit: bool,
}

impl From<&InstalledRecord> for InstalledEntry {
    fn from(rec: &InstalledRecord) -> Self {
        Self {
            name: rec.name.clone(),
            installed_as: rec.installed_as.clone(),
            kind: rec.kind,
            repo_alias: rec.repo_alias.clone(),
            repo_rel_path: rec.repo_rel_path.clone(),
            commit_sha: rec.commit_sha.clone(),
            tracked_ref: rec.tracked_ref.clone(),
            explicit: rec.explicit,
        }
    }
}

/// A package discovered in a cached configured repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AvailablePackage {
    pub repo_alias: String,
    pub name: String,
    pub kind: PackageKind,
    pub repo_rel_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub error_count: usize,
    pub warning_count: usize,
}

/// Cache/discovery state of one configured repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoAvailability {
    pub alias: String,
    pub remote: String,
    pub cached: bool,
    pub cache_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    pub package_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Output of `shepherd list`. Sections not requested are omitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub installed: Option<Vec<InstalledEntry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available: Option<Vec<AvailablePackage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repos: Option<Vec<RepoAvailability>>,
}

/// Execute `shepherd list`.
pub fn run(
    paths: &AppPaths,
    installed: bool,
    available: bool,
    repo: Option<&str>,
    json_output: bool,
) -> Result<()> {
    let out = list_packages(paths, installed, available, repo)?;
    if json_output {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print_human(&out);
    }
    Ok(())
}

/// Build the `list` report. When neither `installed` nor `available` is set, both sections are produced.
pub fn list_packages(
    paths: &AppPaths,
    installed: bool,
    available: bool,
    repo: Option<&str>,
) -> Result<ListOutput> {
    let (show_installed, show_available) = if !installed && !available {
        (true, true)
    } else {
        (installed, available)
    };
    let repo_filter = repo.map(str::trim).filter(|s| !s.is_empty());

    let installed_section = if show_installed {
        let lock = load_lockfile(&paths.lock_file())?;
        Some(
            lock.installed
                .iter()
                .filter(|rec| repo_filter.is_none_or(|alias| rec.repo_alias == alias))
                .map(InstalledEntry::from)
                .collect(),
        )
    } else {
        None
    };

    let (available_section, repos_section) = if show_available {
        let (pkgs, repos) = collect_available(paths, repo_filter)?;
        (Some(pkgs), Some(repos))
    } else {
        (None, None)
    };

    Ok(ListOutput {
        installed: installed_section,
        available: available_section,
        repos: repos_section,
    })
}

/// Load `lock.toml`, returning an empty lockfile when it does not exist.
pub fn load_lockfile(path: &Path) -> Result<Lockfile> {
    crate::lockfile::load(path)
}

/// Issues recorded by discovery that belong to `pkg` (all issues for single-package repos).
pub fn package_issues<'a>(
    discovery: &'a RepoDiscovery,
    pkg: &DiscoveredPackage,
) -> Vec<&'a discovery::ValidationIssue> {
    let rel = pkg.repo_rel_path.as_path();
    let whole_repo = rel.as_os_str().is_empty() || rel == Path::new(".");
    discovery
        .issues
        .iter()
        .filter(|issue| whole_repo || issue.path.starts_with(rel))
        .collect()
}

fn collect_available(
    paths: &AppPaths,
    repo_filter: Option<&str>,
) -> Result<(Vec<AvailablePackage>, Vec<RepoAvailability>)> {
    let cfg = config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;

    if let Some(alias) = repo_filter
        && !cfg.repos.iter().any(|r| r.alias == alias)
    {
        return Err(ShepherdError::RepoNotFound {
            alias: alias.to_string(),
        });
    }

    let mut packages = Vec::new();
    let mut repos = Vec::new();
    for source in cfg
        .repos
        .iter()
        .filter(|r| repo_filter.is_none_or(|alias| r.alias == alias))
    {
        let cache_path = GitClient::repo_dir(paths.repos_cache_dir(), &source.alias)?;
        let cached = cache_path.join(".git").exists();
        let mut entry = RepoAvailability {
            alias: source.alias.clone(),
            remote: source.remote.clone(),
            cached,
            cache_path: cache_path.clone(),
            head_sha: None,
            package_count: 0,
            error: None,
        };

        if cached {
            entry.head_sha = GitClient::head_sha(&cache_path).ok();
            match discovery::discover_repo(&cache_path) {
                Ok(found) => {
                    for pkg in &found.packages {
                        let issues = package_issues(&found, pkg);
                        packages.push(AvailablePackage {
                            repo_alias: source.alias.clone(),
                            name: pkg.name.clone(),
                            kind: pkg.kind,
                            repo_rel_path: pkg.repo_rel_path.clone(),
                            summary: pkg
                                .recipe_file
                                .as_ref()
                                .and_then(|f| discovery::read_recipe_summary(&cache_path.join(f))),
                            error_count: issues
                                .iter()
                                .filter(|i| i.severity == IssueSeverity::Error)
                                .count(),
                            warning_count: issues
                                .iter()
                                .filter(|i| i.severity == IssueSeverity::Warning)
                                .count(),
                        });
                    }
                    entry.package_count = found.packages.len();
                }
                Err(err) => entry.error = Some(err.to_string()),
            }
        }
        repos.push(entry);
    }

    Ok((packages, repos))
}

fn print_human(out: &ListOutput) {
    let mut printed_section = false;

    if let Some(installed) = &out.installed {
        println!("{}", style::bold("Installed:"));
        if installed.is_empty() {
            println!("  {}", style::dim("(none)"));
        }
        for rec in installed {
            let alias_note = if rec.installed_as != rec.name {
                format!(" as '{}'", rec.installed_as)
            } else {
                String::new()
            };
            let dep_note = if rec.explicit { "" } else { " (dependency)" };
            println!(
                "  {}{alias_note} {}  {} @ {}{}",
                style::name(&rec.name),
                style::magenta(format!("[{}]", rec.kind)),
                style::dim(format!(
                    "{}:{}",
                    rec.repo_alias,
                    rec.repo_rel_path.display()
                )),
                style::dim(short_sha(&rec.commit_sha)),
                style::yellow(dep_note)
            );
        }
        printed_section = true;
    }

    if let (Some(available), Some(repos)) = (&out.available, &out.repos) {
        if printed_section {
            println!();
        }
        println!("{}", style::bold("Available:"));
        if repos.is_empty() {
            println!("  No repositories configured. Run 'shepherd repo add <remote>' to add one.");
        }
        for pkg in available {
            let mut line = format!(
                "  {}/{} {}",
                style::dim(&pkg.repo_alias),
                style::name(&pkg.name),
                style::magenta(format!("[{}]", pkg.kind))
            );
            if pkg.error_count > 0 {
                line.push_str(&format!(
                    " {}",
                    style::red_bold(format!("(INVALID: {} error(s))", pkg.error_count))
                ));
            }
            if let Some(summary) = &pkg.summary {
                line.push_str("  ");
                line.push_str(&style::dim(summary));
            }
            println!("{line}");
        }
        for repo in repos {
            if !repo.cached {
                println!(
                    "  repo '{}' is not synced yet (run `shepherd repo sync {}`)",
                    repo.alias, repo.alias
                );
            } else if let Some(err) = &repo.error {
                println!("  repo '{}' could not be scanned: {err}", repo.alias);
            } else if repo.package_count == 0 {
                println!("  repo '{}' contains no packages", repo.alias);
            }
        }
    }
}
