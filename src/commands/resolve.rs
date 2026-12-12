//! Shared package addressing and repository resolution for `inspect` and `install`.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::allowlist;
use crate::commands::repo::is_default_repo;
use crate::commands::repo_init::validate_package_name;
use crate::commands::scratch::ScratchDir;
use crate::discovery::{self, RepoDiscovery};
use crate::error::{Result, ShepherdError};
use crate::gallery;
use crate::git::{self, GitClient};
use crate::model::{Config, DiscoveredPackage, PackageKind, RepoSource};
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
    /// A configured repository alias read from the local cache (or scratch-cloned for `--ref`).
    Configured,
    /// An ad-hoc remote cloned into a temporary directory.
    AdHoc,
}

/// A package located in a repository checkout (cached or temporary scratch clone).
pub(crate) struct ResolvedPackage {
    pub repo: String,
    pub source: RepoSourceKind,
    pub resolved_remote: Option<String>,
    pub tracked_ref: Option<String>,
    pub repo_root: PathBuf,
    pub discovery: RepoDiscovery,
    pub package: DiscoveredPackage,
    /// Keeps a scratch clone alive until the caller finishes using `repo_root`.
    _scratch: Option<ScratchDir>,
}

/// A GitHub web address such as `https://github.com/owner/repo/tree/main/packages/foo`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct GithubTree {
    /// `owner/repo`, expanded later with the user's host and protocol settings.
    remote: String,
    git_ref: String,
    /// Folder inside the repository, when the link points below the root.
    subpath: Option<String>,
}

/// Recognise a browser link to a folder of a repository on the configured GitHub host.
///
/// Deliberately strict: `https` only, the exact configured host (no user info or port), plain
/// `owner/repo` segments, and nothing percent-encoded. The ref is the first segment after
/// `tree/`, so a branch name containing `/` needs `--ref` instead.
fn parse_github_tree_url(raw: &str, cfg: &Config) -> Option<GithubTree> {
    let rest = raw.trim().strip_prefix("https://")?;
    let rest = rest.split(['?', '#']).next()?;
    let mut parts = rest.split('/');
    if parts.next()? != cfg.effective_github_host() {
        return None;
    }
    let segs: Vec<&str> = parts.filter(|p| !p.is_empty()).collect();
    let plain = |s: &str| {
        !s.is_empty()
            && !s.starts_with('.')
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    if segs.len() < 4 || segs[2] != "tree" || !plain(segs[0]) || !plain(segs[1]) {
        return None;
    }
    let git_ref = segs[3];
    if git_ref.contains('%') || git_ref.contains(['\\', ':']) {
        return None;
    }
    let sub = &segs[4..];
    if sub.iter().any(|p| !plain(p)) {
        return None;
    }
    Some(GithubTree {
        remote: format!("{}/{}", segs[0], segs[1]),
        git_ref: git_ref.to_string(),
        subpath: (!sub.is_empty()).then(|| sub.join("/")),
    })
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

    // `herdr.dev/<kind>/<owner>/<repo>--<package>` selects `<package>` inside `<repo>`.
    if allowlist::is_herdr_dev_remote(trimmed) {
        return Ok(PackageSpec::AdHoc {
            remote: trimmed.to_string(),
            package: allowlist::herdr_dev_package_hint(trimmed),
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

/// Resolve `spec` against `cfg` and local caches, optionally pinning to `git_ref`.
///
/// When `enforce_allowlist_on_configured` is `true`, configured repository aliases are
/// re-checked against the current effective allowlist policy before use. Ad-hoc remotes
/// are always checked against the allowlist.
///
/// When `git_ref` is `Some`, a scratch clone is always used so cached repositories under
/// `paths.repos_cache_dir()` are never mutated.
pub(crate) fn resolve_package(
    paths: &AppPaths,
    cfg: &Config,
    spec: &str,
    git_ref: Option<&str>,
    enforce_allowlist_on_configured: bool,
) -> Result<ResolvedPackage> {
    let normalized_ref = match git_ref {
        Some(raw) => {
            let trimmed = raw.trim();
            git::validate_git_ref(trimmed)?;
            Some(trimmed)
        }
        None => None,
    };

    if let Some(tree) = parse_github_tree_url(spec, cfg) {
        // An explicit --ref wins over the ref in the link.
        let link_ref = tree.git_ref.as_str();
        git::validate_git_ref(link_ref)?;
        let git_ref = normalized_ref.unwrap_or(link_ref);
        let (resolved, mut found) = clone_ad_hoc(cfg, &tree.remote, Some(git_ref))?;
        let package = match tree.subpath.as_deref() {
            Some(sub) => {
                let pkg =
                    discovery::add_nested_package(&resolved.repo_root, Path::new(sub), &mut found)?;
                let Some(pkg) = pkg else {
                    return Err(ShepherdError::PackageNotFound {
                        package: sub.to_string(),
                        repo: format!("'{}' at '{git_ref}'", tree.remote),
                        available: available_suffix(&found),
                    });
                };
                Some(pkg.name)
            }
            None => None,
        };
        return select_ad_hoc_package(resolved, found, &tree.remote, package.as_deref());
    }

    match parse_package_spec(spec, cfg)? {
        PackageSpec::Configured { alias, package } => resolve_configured(
            paths,
            cfg,
            &alias,
            &package,
            normalized_ref,
            enforce_allowlist_on_configured,
        ),
        PackageSpec::Bare { package } => resolve_bare(
            paths,
            cfg,
            &package,
            normalized_ref,
            enforce_allowlist_on_configured,
        ),
        PackageSpec::AdHoc { remote, package } => {
            match clone_ad_hoc(cfg, &remote, normalized_ref) {
                Ok((resolved, mut found)) => {
                    let package = nested_gallery_package(
                        &resolved.repo_root,
                        &mut found,
                        allowlist::herdr_dev_nested_subpath(&remote).as_deref(),
                        package,
                    )?;
                    select_ad_hoc_package(resolved, found, &remote, package.as_deref())
                }
                // Gallery slugs that name the package instead of the repo: follow the page's
                // "View on GitHub" link to the real source.
                Err(err) if allowlist::is_herdr_dev_remote(&remote) && package.is_none() => {
                    let Some(src) = gallery::lookup(&remote) else {
                        return Err(err);
                    };
                    let real = format!("{}/{}", src.owner, src.repo);
                    let (resolved, mut found) = clone_ad_hoc(cfg, &real, normalized_ref)?;
                    let package = nested_gallery_package(
                        &resolved.repo_root,
                        &mut found,
                        src.subpath.as_deref().filter(|s| s.contains('/')),
                        src.package.clone(),
                    )?;
                    select_ad_hoc_package(resolved, found, &real, package.as_deref())
                }
                Err(err) => Err(err),
            }
        }
    }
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

fn find_repo_source<'a>(cfg: &'a Config, alias: &str) -> Result<&'a RepoSource> {
    cfg.repos
        .iter()
        .find(|r| r.alias == alias)
        .ok_or_else(|| ShepherdError::RepoNotFound {
            alias: alias.to_string(),
        })
}

fn resolve_configured(
    paths: &AppPaths,
    cfg: &Config,
    alias: &str,
    package: &str,
    git_ref: Option<&str>,
    enforce_allowlist: bool,
) -> Result<ResolvedPackage> {
    let source = find_repo_source(cfg, alias)?;
    if enforce_allowlist {
        allowlist::check_remote_allowed(&source.remote, cfg)?;
    }

    if let Some(target_ref) = git_ref {
        let resolved_remote = git::expand_remote(
            &source.remote,
            cfg.effective_github_host(),
            cfg.effective_git_protocol(),
        );
        let scratch = ScratchDir::new("resolve-ref")?;
        let repo_root = scratch.path().join("repo");
        GitClient::clone_repo(&resolved_remote, &repo_root, Some(target_ref))?;
        let found = discovery::discover_repo(&repo_root)?;
        let Some(pkg) = found.packages.iter().find(|p| p.name == package).cloned() else {
            return Err(ShepherdError::PackageNotFound {
                package: package.to_string(),
                repo: format!("repository '{alias}' at ref '{target_ref}'"),
                available: available_suffix(&found),
            });
        };
        return Ok(ResolvedPackage {
            repo: alias.to_string(),
            source: RepoSourceKind::Configured,
            resolved_remote: Some(resolved_remote),
            tracked_ref: Some(target_ref.to_string()),
            repo_root,
            discovery: found,
            package: pkg,
            _scratch: Some(scratch),
        });
    }

    let repo_root = GitClient::repo_dir(paths.repos_cache_dir(), alias)?;
    if !repo_root.join(".git").exists() {
        return Err(ShepherdError::RepoNotCached {
            alias: alias.to_string(),
        });
    }
    let found = discovery::discover_repo(&repo_root)?;
    let Some(pkg) = found.packages.iter().find(|p| p.name == package).cloned() else {
        return Err(ShepherdError::PackageNotFound {
            package: package.to_string(),
            repo: format!("repository '{alias}'"),
            available: available_suffix(&found),
        });
    };
    let tracked_ref = source
        .default_ref
        .clone()
        .or_else(|| GitClient::current_branch(&repo_root).ok().flatten());

    Ok(ResolvedPackage {
        repo: alias.to_string(),
        source: RepoSourceKind::Configured,
        resolved_remote: None,
        tracked_ref,
        repo_root,
        discovery: found,
        package: pkg,
        _scratch: None,
    })
}

fn resolve_bare(
    paths: &AppPaths,
    cfg: &Config,
    package: &str,
    git_ref: Option<&str>,
    enforce_allowlist: bool,
) -> Result<ResolvedPackage> {
    // Non-fatal lookup errors from the default repository are deferred so an unambiguous
    // match in another configured repository can still succeed; policy/ref errors fail fast.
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
            match resolve_configured(
                paths,
                cfg,
                &source.alias,
                package,
                git_ref,
                enforce_allowlist,
            ) {
                Ok(resolved) => return Ok(resolved),
                Err(err @ ShepherdError::NotAllowed { .. })
                | Err(err @ ShepherdError::InvalidGitRef { .. }) => return Err(err),
                Err(err) => deferred = Some(err),
            }
        } else {
            match clone_ad_hoc(cfg, default_value, git_ref) {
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
                Err(err @ ShepherdError::NotAllowed { .. })
                | Err(err @ ShepherdError::InvalidGitRef { .. }) => return Err(err),
                Err(err) => deferred = Some(err),
            }
        }
    }

    let mut matches: Vec<(&RepoSource, PathBuf, RepoDiscovery, DiscoveredPackage)> = Vec::new();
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
            matches.push((source, repo_root, found, pkg));
        }
    }

    match matches.len() {
        0 => Err(deferred.unwrap_or_else(|| ShepherdError::PackageNotFound {
            package: package.to_string(),
            repo: "any synced configured repository".to_string(),
            available: " (run `shepherd repo sync` or `shepherd list --available`)".to_string(),
        })),
        1 => {
            let (source, repo_root, found, pkg) = matches.remove(0);
            if enforce_allowlist {
                allowlist::check_remote_allowed(&source.remote, cfg)?;
            }
            if git_ref.is_some() {
                return resolve_configured(
                    paths,
                    cfg,
                    &source.alias,
                    package,
                    git_ref,
                    enforce_allowlist,
                );
            }
            let tracked_ref = source
                .default_ref
                .clone()
                .or_else(|| GitClient::current_branch(&repo_root).ok().flatten());
            Ok(ResolvedPackage {
                repo: source.alias.clone(),
                source: RepoSourceKind::Configured,
                resolved_remote: None,
                tracked_ref,
                repo_root,
                discovery: found,
                package: pkg,
                _scratch: None,
            })
        }
        _ => {
            let candidates: Vec<String> = matches
                .iter()
                .map(|(source, _, _, _)| format!("{}/{package}", source.alias))
                .collect();
            Err(ShepherdError::AmbiguousPackage {
                package: package.to_string(),
                candidates: candidates.join(", "),
            })
        }
    }
}

/// Enforce the allowlist and clone `remote` into a scratch directory.
fn clone_ad_hoc(
    cfg: &Config,
    remote: &str,
    git_ref: Option<&str>,
) -> Result<(ResolvedPackage, RepoDiscovery)> {
    allowlist::check_remote_allowed(remote, cfg)?;
    // Gallery entries are public: default to HTTPS so a fresh machine without GitHub SSH
    // keys can install them, unless the user chose a protocol explicitly.
    let protocol = match cfg.git_protocol {
        Some(p) => p,
        None if allowlist::is_herdr_dev_remote(remote) => crate::model::GitProtocol::Https,
        None => cfg.effective_git_protocol(),
    };
    let resolved_remote = git::expand_remote(remote, cfg.effective_github_host(), protocol);
    let scratch = ScratchDir::new("resolve")?;
    let repo_root = scratch.path().join("repo");
    GitClient::clone_repo(&resolved_remote, &repo_root, git_ref)?;
    let found = discovery::discover_repo(&repo_root)?;
    let tracked_ref = git_ref
        .map(str::to_string)
        .or_else(|| GitClient::current_branch(&repo_root).ok().flatten());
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
            tracked_ref,
            repo_root,
            discovery: found.clone(),
            package: placeholder,
            _scratch: Some(scratch),
        },
        found,
    ))
}

/// Gallery entries can live in a folder deeper than discovery scans (`herdr/skillshare`).
///
/// When `subpath` names such a folder in the checkout, add it to `found` and return the package
/// name to select (the folder's last segment). Otherwise return `package` unchanged, so ordinary
/// entries behave exactly as before. Nothing is installed here; this only reads the checkout.
fn nested_gallery_package(
    repo_root: &Path,
    found: &mut RepoDiscovery,
    subpath: Option<&str>,
    package: Option<String>,
) -> Result<Option<String>> {
    let Some(subpath) = subpath else {
        return Ok(package);
    };
    // Only look deeper when the normal lookup did not already find the package.
    if let Some(name) = package.as_deref()
        && found.packages.iter().any(|p| p.name == name)
    {
        return Ok(package);
    }
    match discovery::add_nested_package(repo_root, Path::new(subpath), found)? {
        Some(pkg) => Ok(Some(pkg.name)),
        None => Ok(package),
    }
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

    #[test]
    fn parses_github_tree_links_strictly() {
        let cfg = Config::default();
        let t = parse_github_tree_url(
            "https://github.com/stefanoginella/herdr-powertools/tree/main/packages/agent-usage/",
            &cfg,
        )
        .unwrap();
        assert_eq!(t.remote, "stefanoginella/herdr-powertools");
        assert_eq!(t.git_ref, "main");
        assert_eq!(t.subpath.as_deref(), Some("packages/agent-usage"));

        let root =
            parse_github_tree_url("https://github.com/o/r/tree/v1.2.0?tab=x#y", &cfg).unwrap();
        assert_eq!((root.git_ref.as_str(), root.subpath), ("v1.2.0", None));

        for bad in [
            "http://github.com/o/r/tree/main/x",
            "https://github.com@evil.example/o/r/tree/main/x",
            "https://github.com:8443/o/r/tree/main/x",
            "https://evil.example/o/r/tree/main/x",
            "https://github.com/o/r/blob/main/x",
            "https://github.com/o/r/tree/main/../x",
            "https://github.com/o/r/tree/main/%2e%2e/x",
            "https://github.com/o/r/tree",
            "https://github.com/o/r",
            "https://github.com/../r/tree/main",
        ] {
            assert!(parse_github_tree_url(bad, &cfg).is_none(), "{bad}");
        }
    }

    #[test]
    fn tree_links_follow_the_configured_github_host() {
        let cfg = Config {
            github_host: Some("github.acme.com".to_string()),
            ..Config::default()
        };
        assert!(parse_github_tree_url("https://github.acme.com/o/r/tree/main/x", &cfg).is_some());
        assert!(parse_github_tree_url("https://github.com/o/r/tree/main/x", &cfg).is_none());
    }
}
