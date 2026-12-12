use crate::style;
use anstream::println;
use std::fs;
use std::path::PathBuf;

use serde::Serialize;

use crate::allowlist::{self, normalize_repo_slug};
use crate::cli::RepoCommand;
use crate::config;
use crate::error::{Result, ShepherdError};
pub use crate::git::validate_repo_alias;
use crate::git::{self, GitClient};
use crate::model::RepoSource;
use crate::paths::AppPaths;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoAddOutput {
    pub alias: String,
    pub remote: String,
    pub resolved_remote: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_ref: Option<String>,
    pub cache_path: PathBuf,
    pub head_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoListEntry {
    pub alias: String,
    pub remote: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_ref: Option<String>,
    pub is_default: bool,
    pub cached: bool,
    pub cache_path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_sha: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoListOutput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_repo: Option<String>,
    pub repos: Vec<RepoListEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoRemoveOutput {
    pub alias: String,
    pub remote: String,
    pub cache_path: PathBuf,
    pub cache_removed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoSyncEntry {
    pub alias: String,
    pub remote: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_ref: Option<String>,
    pub cache_path: PathBuf,
    pub cloned: bool,
    pub updated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_sha: Option<String>,
    pub head_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoSyncOutput {
    pub synced: Vec<RepoSyncEntry>,
}

/// Execute `shepherd repo <subcommand>`.
pub fn run(paths: &AppPaths, action: RepoCommand, json_output: bool) -> Result<()> {
    match action {
        RepoCommand::Add {
            remote,
            alias,
            default_ref,
        } => {
            let out = add_repo(paths, &remote, alias.as_deref(), default_ref.as_deref())?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!(
                    "{} repo '{}' {}",
                    style::green(style::bold("Added")),
                    style::name(&out.alias),
                    style::dim(format!("({})", out.remote))
                );
                println!("  {} {}", style::dim("cache:"), out.cache_path.display());
                if let Some(ref r) = out.default_ref {
                    println!("  ref:   {r}");
                }
                if let Some(ref b) = out.branch {
                    println!("  head:  {} ({b})", short_sha(&out.head_sha));
                } else {
                    println!("  head:  {}", short_sha(&out.head_sha));
                }
            }
        }
        RepoCommand::List => {
            let out = list_repos(paths)?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else if out.repos.is_empty() {
                println!(
                    "No repositories configured. Run 'shepherd repo add <remote>' to add one."
                );
            } else {
                for repo in &out.repos {
                    let default_badge = if repo.is_default { " (default)" } else { "" };
                    let ref_info = repo
                        .default_ref
                        .as_deref()
                        .map(|r| format!(" ref={r}"))
                        .unwrap_or_default();
                    let cache_info = match (&repo.head_sha, repo.cached) {
                        (Some(sha), true) => format!(" cached @ {}", short_sha(sha)),
                        (None, true) => " cached".to_string(),
                        (_, false) => " not cached".to_string(),
                    };
                    println!(
                        "{}{}\t{}{}{}",
                        style::name(&repo.alias),
                        style::green(default_badge),
                        repo.remote,
                        style::dim(ref_info),
                        if repo.cached {
                            style::dim(cache_info)
                        } else {
                            style::yellow(cache_info)
                        }
                    );
                }
            }
        }
        RepoCommand::Remove { alias } => {
            let out = remove_repo(paths, &alias)?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!(
                    "{} repo '{}' {}",
                    style::green(style::bold("Removed")),
                    style::name(&out.alias),
                    style::dim(format!("({})", out.remote))
                );
                if out.cache_removed {
                    println!("  removed cache: {}", out.cache_path.display());
                }
            }
        }
        RepoCommand::Sync { alias } => {
            let out = sync_repos(paths, alias.as_deref())?;
            if json_output {
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else if out.synced.is_empty() {
                println!("No repositories configured to sync.");
            } else {
                for entry in &out.synced {
                    let status = if entry.cloned {
                        style::green("cloned")
                    } else if entry.updated {
                        style::yellow("updated")
                    } else {
                        style::dim("up to date")
                    };
                    println!(
                        "{}\t{status}\t{}",
                        style::name(&entry.alias),
                        style::dim(short_sha(&entry.head_sha))
                    );
                }
            }
        }
    }

    Ok(())
}

/// Add a repository source: enforce allowlist, validate alias, clone into cache, and persist in user `config.toml`.
pub fn add_repo(
    paths: &AppPaths,
    remote: &str,
    alias: Option<&str>,
    default_ref: Option<&str>,
) -> Result<RepoAddOutput> {
    let trimmed_remote = remote.trim();
    if trimmed_remote.is_empty() {
        return Err(ShepherdError::InvalidRemote {
            remote: remote.to_string(),
            reason: "remote cannot be empty".to_string(),
        });
    }

    let config_path = paths.config_file();
    let effective_cfg = config::load_effective(paths.system_config_path.as_deref(), &config_path)?;
    allowlist::check_remote_allowed(trimmed_remote, &effective_cfg)?;

    let resolved_alias = match alias {
        Some(explicit) => {
            let trimmed_alias = explicit.trim();
            validate_repo_alias(trimmed_alias)?;
            trimmed_alias.to_string()
        }
        None => derive_default_alias(trimmed_remote)?,
    };

    if effective_cfg
        .repos
        .iter()
        .any(|r| r.alias == resolved_alias)
    {
        return Err(ShepherdError::RepoAlreadyExists {
            alias: resolved_alias,
        });
    }

    let normalized_ref = default_ref
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if let Some(ref target_ref) = normalized_ref {
        git::validate_git_ref(target_ref)?;
    }

    let resolved_remote = git::expand_remote(
        trimmed_remote,
        effective_cfg.effective_github_host(),
        effective_cfg.effective_git_protocol(),
    );
    let cache_path = GitClient::repo_dir(paths.repos_cache_dir(), &resolved_alias)?;

    if cache_path.exists() {
        fs::remove_dir_all(&cache_path)?;
    }

    GitClient::clone_repo(&resolved_remote, &cache_path, normalized_ref.as_deref())?;
    let head_sha = GitClient::head_sha(&cache_path)?;
    let branch = GitClient::current_branch(&cache_path)?;

    let mut user_cfg = config::load(&config_path)?;
    user_cfg.repos.push(RepoSource {
        alias: resolved_alias.clone(),
        remote: trimmed_remote.to_string(),
        default_ref: normalized_ref.clone(),
    });
    if let Err(err) = config::save(&config_path, &user_cfg) {
        let _ = fs::remove_dir_all(&cache_path);
        return Err(err);
    }

    Ok(RepoAddOutput {
        alias: resolved_alias,
        remote: trimmed_remote.to_string(),
        resolved_remote,
        default_ref: normalized_ref,
        cache_path,
        head_sha,
        branch,
    })
}

/// List all repositories from effective config along with local cache and HEAD metadata.
pub fn list_repos(paths: &AppPaths) -> Result<RepoListOutput> {
    let effective_cfg =
        config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;

    let mut entries = Vec::with_capacity(effective_cfg.repos.len());
    for repo in &effective_cfg.repos {
        let cache_path = GitClient::repo_dir(paths.repos_cache_dir(), &repo.alias)?;
        let cached = cache_path.join(".git").exists();
        let head_sha = if cached {
            GitClient::head_sha(&cache_path).ok()
        } else {
            None
        };
        let branch = if cached {
            GitClient::current_branch(&cache_path).ok().flatten()
        } else {
            None
        };

        entries.push(RepoListEntry {
            alias: repo.alias.clone(),
            remote: repo.remote.clone(),
            default_ref: repo.default_ref.clone(),
            is_default: is_default_repo(effective_cfg.default_repo.as_deref(), repo),
            cached,
            cache_path,
            head_sha,
            branch,
        });
    }

    Ok(RepoListOutput {
        default_repo: effective_cfg.default_repo,
        repos: entries,
    })
}

/// Remove a repository alias from user `config.toml` and delete its cached clone directory if present.
pub fn remove_repo(paths: &AppPaths, alias: &str) -> Result<RepoRemoveOutput> {
    let cache_path = GitClient::repo_dir(paths.repos_cache_dir(), alias)?;
    let config_path = paths.config_file();
    let mut user_cfg = config::load(&config_path)?;

    let Some(pos) = user_cfg.repos.iter().position(|r| r.alias == alias) else {
        return Err(ShepherdError::RepoNotFound {
            alias: alias.to_string(),
        });
    };

    let removed = user_cfg.repos.remove(pos);
    config::save(&config_path, &user_cfg)?;

    let cache_removed = if cache_path.exists() {
        fs::remove_dir_all(&cache_path)?;
        true
    } else {
        false
    };

    Ok(RepoRemoveOutput {
        alias: removed.alias,
        remote: removed.remote,
        cache_path,
        cache_removed,
    })
}

/// Fetch and update one configured repository (or all configured repositories when `alias` is `None`).
/// If a configured repository is not yet cloned locally, clones it into the cache.
pub fn sync_repos(paths: &AppPaths, alias: Option<&str>) -> Result<RepoSyncOutput> {
    let effective_cfg =
        config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;

    let targets: Vec<RepoSource> = match alias {
        Some(target_alias) => {
            let repo = effective_cfg
                .repos
                .iter()
                .find(|r| r.alias == target_alias)
                .cloned()
                .ok_or_else(|| ShepherdError::RepoNotFound {
                    alias: target_alias.to_string(),
                })?;
            vec![repo]
        }
        None => effective_cfg.repos.clone(),
    };

    let mut synced = Vec::with_capacity(targets.len());
    for repo in targets {
        allowlist::check_remote_allowed(&repo.remote, &effective_cfg)?;

        let cache_path = GitClient::repo_dir(paths.repos_cache_dir(), &repo.alias)?;
        let resolved_remote = git::expand_remote(
            &repo.remote,
            effective_cfg.effective_github_host(),
            effective_cfg.effective_git_protocol(),
        );

        let (cloned, previous_sha, head_sha, updated) = if !cache_path.join(".git").exists() {
            if cache_path.exists() {
                fs::remove_dir_all(&cache_path)?;
            }
            GitClient::clone_repo(&resolved_remote, &cache_path, repo.default_ref.as_deref())?;
            let sha = GitClient::head_sha(&cache_path)?;
            (true, None, sha, true)
        } else {
            let prev = GitClient::head_sha(&cache_path).ok();
            let sha = GitClient::sync_repo(&cache_path, repo.default_ref.as_deref())?;
            let changed = prev.as_deref() != Some(sha.as_str());
            (false, prev, sha, changed)
        };

        let branch = GitClient::current_branch(&cache_path)?;
        synced.push(RepoSyncEntry {
            alias: repo.alias,
            remote: repo.remote,
            default_ref: repo.default_ref,
            cache_path,
            cloned,
            updated,
            previous_sha,
            head_sha,
            branch,
        });
    }

    Ok(RepoSyncOutput { synced })
}

/// Derive a safe default repository alias from a remote URL, shorthand, or local path.
pub fn derive_default_alias(remote: &str) -> Result<String> {
    let trimmed = remote.trim();
    let raw_name = if let Some(parsed) = allowlist::parse_github_repo(trimmed) {
        parsed.repo
    } else {
        let stripped = trimmed
            .strip_prefix("file://")
            .unwrap_or(trimmed)
            .trim_end_matches(['/', '\\']);
        let last_segment = stripped.rsplit(['/', '\\', ':']).next().unwrap_or_default();
        strip_dot_git(last_segment).to_string()
    };

    let sanitized: String = raw_name
        .chars()
        .map(|c| {
            let lower = c.to_ascii_lowercase();
            if lower.is_ascii_lowercase() || lower.is_ascii_digit() || lower == '-' || lower == '_'
            {
                lower
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = sanitized.trim_matches(['-', '_']).to_string();

    if cleaned.is_empty() {
        return Err(ShepherdError::InvalidRemote {
            remote: remote.to_string(),
            reason: "unable to derive a valid alias from remote; specify --alias explicitly"
                .to_string(),
        });
    }

    validate_repo_alias(&cleaned)?;
    Ok(cleaned)
}

pub(crate) fn is_default_repo(default_repo: Option<&str>, repo: &RepoSource) -> bool {
    let Some(default_val) = default_repo.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };

    if default_val == repo.alias || default_val == repo.remote {
        return true;
    }

    match (
        normalize_repo_slug(default_val),
        normalize_repo_slug(&repo.remote),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

fn strip_dot_git(s: &str) -> &str {
    if s.len() > 4 && s[s.len() - 4..].eq_ignore_ascii_case(".git") {
        &s[..s.len() - 4]
    } else {
        s
    }
}

pub(crate) fn short_sha(sha: &str) -> &str {
    if sha.len() >= 7 { &sha[..7] } else { sha }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;
    use crate::model::Config;

    fn git_run(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn create_local_repo(root: &Path, name: &str) -> (PathBuf, String) {
        let repo_dir = root.join(name);
        fs::create_dir_all(&repo_dir).expect("mkdir repo");
        git_run(&repo_dir, &["init", "-b", "main"]);
        git_run(&repo_dir, &["config", "user.name", "Shepherd Test"]);
        git_run(&repo_dir, &["config", "user.email", "test@example.com"]);
        fs::write(repo_dir.join("README.md"), format!("# {name}\n")).expect("write readme");
        git_run(&repo_dir, &["add", "."]);
        git_run(&repo_dir, &["commit", "-m", "initial commit"]);
        git_run(&repo_dir, &["tag", "v1.0.0"]);
        let sha = git_run(&repo_dir, &["rev-parse", "HEAD"]);
        (repo_dir, sha)
    }

    fn test_paths(tmp: &TempDir) -> AppPaths {
        let herdr_home = tmp.path().join("herdr-home");
        let config_dir = tmp.path().join("shepherd-config");
        let system_config = tmp.path().join("system-config.toml");
        AppPaths::resolve(Some(&herdr_home), Some(&config_dir), Some(&system_config))
    }

    #[test]
    fn alias_derivation_and_validation() {
        assert_eq!(
            derive_default_alias("acme/herdr-packages").expect("shorthand"),
            "herdr-packages"
        );
        assert_eq!(
            derive_default_alias("https://github.com/acme/Team.Herdr.git").expect("https"),
            "team-herdr"
        );
        assert_eq!(
            derive_default_alias("herdr.dev/mods/acme/pr-panel").expect("herdr.dev"),
            "pr-panel"
        );
        assert_eq!(
            derive_default_alias("/tmp/my-local-repo").expect("local path"),
            "my-local-repo"
        );

        assert!(validate_repo_alias("acme-herdr_1").is_ok());
        assert!(matches!(
            validate_repo_alias(""),
            Err(ShepherdError::InvalidRepoAlias { .. })
        ));
        assert!(matches!(
            validate_repo_alias("../evil"),
            Err(ShepherdError::InvalidRepoAlias { .. })
        ));
        assert!(matches!(
            validate_repo_alias("a/b"),
            Err(ShepherdError::InvalidRepoAlias { .. })
        ));
        assert!(matches!(
            validate_repo_alias("UpperCase"),
            Err(ShepherdError::InvalidRepoAlias { .. })
        ));
    }

    #[test]
    fn repo_add_list_sync_remove_lifecycle_works_offline() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = test_paths(&tmp);
        let (upstream, sha1) = create_local_repo(tmp.path(), "corp-herdr");
        let upstream_str = upstream.to_str().expect("utf8 path");

        // Add repo with default derived alias
        let added = add_repo(&paths, upstream_str, None, None).expect("repo add");
        assert_eq!(added.alias, "corp-herdr");
        assert_eq!(added.remote, upstream_str);
        assert_eq!(added.head_sha, sha1);
        assert_eq!(added.branch.as_deref(), Some("main"));
        assert!(added.cache_path.join(".git").exists());

        // Duplicate alias is rejected
        let dup = add_repo(&paths, upstream_str, Some("corp-herdr"), None)
            .expect_err("duplicate alias must fail");
        assert!(matches!(dup, ShepherdError::RepoAlreadyExists { .. }));

        // Mark default_repo in config and verify repo list reports it
        let mut user_cfg = config::load(&paths.config_file()).expect("load user config");
        user_cfg.default_repo = Some("corp-herdr".to_string());
        config::save(&paths.config_file(), &user_cfg).expect("save user config");

        let listed = list_repos(&paths).expect("repo list");
        assert_eq!(listed.repos.len(), 1);
        assert_eq!(listed.repos[0].alias, "corp-herdr");
        assert!(listed.repos[0].is_default);
        assert!(listed.repos[0].cached);
        assert_eq!(listed.repos[0].head_sha.as_deref(), Some(sha1.as_str()));

        // Push a new commit upstream and sync
        fs::write(upstream.join("README.md"), "# updated\n").expect("update readme");
        git_run(&upstream, &["add", "."]);
        git_run(&upstream, &["commit", "-m", "second commit"]);
        let sha2 = git_run(&upstream, &["rev-parse", "HEAD"]);

        let synced = sync_repos(&paths, Some("corp-herdr")).expect("repo sync");
        assert_eq!(synced.synced.len(), 1);
        assert!(!synced.synced[0].cloned);
        assert!(synced.synced[0].updated);
        assert_eq!(
            synced.synced[0].previous_sha.as_deref(),
            Some(sha1.as_str())
        );
        assert_eq!(synced.synced[0].head_sha, sha2);

        // Sync again with no new commits reports updated = false
        let synced_again = sync_repos(&paths, None).expect("repo sync all");
        assert_eq!(synced_again.synced.len(), 1);
        assert!(!synced_again.synced[0].updated);
        assert_eq!(synced_again.synced[0].head_sha, sha2);

        // Remove repo deletes config entry and cache dir
        let removed = remove_repo(&paths, "corp-herdr").expect("repo remove");
        assert_eq!(removed.alias, "corp-herdr");
        assert!(removed.cache_removed);
        assert!(!added.cache_path.exists());

        let after_remove = list_repos(&paths).expect("list after remove");
        assert!(after_remove.repos.is_empty());

        // Removing missing alias fails clearly
        let missing = remove_repo(&paths, "corp-herdr").expect_err("missing alias must fail");
        assert!(matches!(missing, ShepherdError::RepoNotFound { .. }));
    }

    #[test]
    fn repo_add_with_ref_and_sync_clones_uncached_system_repo() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = test_paths(&tmp);
        let (upstream, sha1) = create_local_repo(tmp.path(), "team-mods");

        // Advance upstream beyond v1.0.0 tag
        fs::write(upstream.join("README.md"), "# v2\n").expect("write v2");
        git_run(&upstream, &["add", "."]);
        git_run(&upstream, &["commit", "-m", "v2 commit"]);
        let sha2 = git_run(&upstream, &["rev-parse", "HEAD"]);

        // Add pinned to tag v1.0.0 with explicit alias
        let added = add_repo(
            &paths,
            upstream.to_str().expect("utf8"),
            Some("pinned-team"),
            Some("v1.0.0"),
        )
        .expect("add pinned");
        assert_eq!(added.alias, "pinned-team");
        assert_eq!(added.default_ref.as_deref(), Some("v1.0.0"));
        assert_eq!(added.head_sha, sha1);
        assert_eq!(added.branch, None);

        // Configure an uncached repo via system config
        let sys_cfg = Config {
            repos: vec![RepoSource {
                alias: "sys-team".to_string(),
                remote: upstream.to_str().expect("utf8").to_string(),
                default_ref: Some("main".to_string()),
            }],
            ..Config::default()
        };
        config::save(
            paths.system_config_path.as_deref().expect("sys path"),
            &sys_cfg,
        )
        .expect("save sys config");

        // List shows both repos, with sys-team not yet cached
        let listed = list_repos(&paths).expect("list");
        assert_eq!(listed.repos.len(), 2);
        let sys_entry = listed
            .repos
            .iter()
            .find(|r| r.alias == "sys-team")
            .expect("sys-team present");
        assert!(!sys_entry.cached);
        assert_eq!(sys_entry.head_sha, None);

        // Cannot remove system-only repo from user config
        assert!(matches!(
            remove_repo(&paths, "sys-team"),
            Err(ShepherdError::RepoNotFound { .. })
        ));

        // Syncing sys-team clones it into cache at latest main (sha2)
        let synced = sync_repos(&paths, Some("sys-team")).expect("sync clones uncached");
        assert_eq!(synced.synced.len(), 1);
        assert!(synced.synced[0].cloned);
        assert_eq!(synced.synced[0].head_sha, sha2);

        // Syncing unknown alias fails
        assert!(matches!(
            sync_repos(&paths, Some("unknown")),
            Err(ShepherdError::RepoNotFound { .. })
        ));
    }

    #[test]
    fn repo_add_enforces_effective_system_allowlist() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = test_paths(&tmp);
        let (upstream, _) = create_local_repo(tmp.path(), "local-repo");

        // System config restricts allowed_orgs to ["acme"]
        let sys_cfg = Config {
            allowed_orgs: vec!["acme".to_string()],
            ..Config::default()
        };
        config::save(
            paths.system_config_path.as_deref().expect("sys path"),
            &sys_cfg,
        )
        .expect("save sys config");

        // User tries to loosen allowed_orgs in user config (must not bypass system policy)
        let user_cfg = Config {
            allowed_orgs: vec!["untrusted".to_string()],
            ..Config::default()
        };
        config::save(&paths.config_file(), &user_cfg).expect("save user config");

        let err_org = add_repo(&paths, "untrusted/herdr-packages", None, None)
            .expect_err("untrusted org must be blocked");
        assert!(matches!(err_org, ShepherdError::NotAllowed { .. }));

        let err_local = add_repo(&paths, upstream.to_str().expect("utf8"), None, None)
            .expect_err("local path must be blocked while allowlist is active");
        assert!(matches!(err_local, ShepherdError::NotAllowed { .. }));
    }

    #[test]
    fn remove_repo_succeeds_even_if_cache_dir_missing_and_run_handles_json_and_human() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = test_paths(&tmp);
        let (upstream, _) = create_local_repo(tmp.path(), "my-repo");
        let upstream_str = upstream.to_str().expect("utf8").to_string();

        // Exercise top-level `run` in both JSON and human modes
        run(
            &paths,
            RepoCommand::Add {
                remote: upstream_str.clone(),
                alias: Some("my-alias".to_string()),
                default_ref: None,
            },
            true,
        )
        .expect("run add json");

        run(&paths, RepoCommand::List, true).expect("run list json");
        run(&paths, RepoCommand::List, false).expect("run list human");
        run(
            &paths,
            RepoCommand::Sync {
                alias: Some("my-alias".to_string()),
            },
            true,
        )
        .expect("run sync json");
        run(&paths, RepoCommand::Sync { alias: None }, false).expect("run sync human");

        // Manually delete cache dir before `remove_repo`
        let cache_dir = GitClient::repo_dir(paths.repos_cache_dir(), "my-alias").expect("alias");
        fs::remove_dir_all(&cache_dir).expect("delete cache dir");
        let removed = remove_repo(&paths, "my-alias").expect("remove without cache");
        assert!(!removed.cache_removed);

        // Verify normalized default_repo matching across URL variants
        let source = RepoSource {
            alias: "corp".to_string(),
            remote: "https://github.com/acme/herdr-packages.git".to_string(),
            default_ref: None,
        };
        assert!(is_default_repo(Some("corp"), &source));
        assert!(is_default_repo(Some("acme/herdr-packages"), &source));
        assert!(!is_default_repo(Some("acme/other"), &source));
    }

    #[test]
    fn unsafe_aliases_in_config_cannot_delete_outside_cache() {
        let tmp = TempDir::new().expect("tempdir");
        let paths = test_paths(&tmp);
        let (upstream, _) = create_local_repo(tmp.path(), "upstream-repo");
        let upstream_str = upstream.to_str().expect("utf8").to_string();

        // Create directories outside `paths.repos_cache_dir()` that a path traversal or absolute alias would hit.
        fs::create_dir_all(paths.repos_cache_dir()).expect("create repos cache dir");
        let cache_parent = paths
            .repos_cache_dir()
            .parent()
            .expect("cache parent")
            .to_path_buf();
        let sibling_victim = cache_parent.join("victim");
        fs::create_dir_all(&sibling_victim).expect("create sibling victim");
        let sibling_sentinel = sibling_victim.join("keep.txt");
        fs::write(&sibling_sentinel, "do not delete").expect("write sibling sentinel");

        let abs_victim = tmp.path().join("absolute-victim");
        fs::create_dir_all(&abs_victim).expect("create abs victim");
        let abs_sentinel = abs_victim.join("keep.txt");
        fs::write(&abs_sentinel, "do not delete").expect("write abs sentinel");

        let abs_alias = abs_victim.to_str().expect("utf8").to_string();
        for bad_alias in ["..", "../victim", abs_alias.as_str()] {
            let cfg = Config {
                repos: vec![RepoSource {
                    alias: bad_alias.to_string(),
                    remote: upstream_str.clone(),
                    default_ref: None,
                }],
                ..Config::default()
            };
            config::save(&paths.config_file(), &cfg).expect("save hand-edited config");

            assert!(matches!(
                remove_repo(&paths, bad_alias),
                Err(ShepherdError::InvalidRepoAlias { .. })
            ));
            assert!(matches!(
                sync_repos(&paths, Some(bad_alias)),
                Err(ShepherdError::InvalidRepoAlias { .. })
            ));
            assert!(matches!(
                sync_repos(&paths, None),
                Err(ShepherdError::InvalidRepoAlias { .. })
            ));
            assert!(matches!(
                list_repos(&paths),
                Err(ShepherdError::InvalidRepoAlias { .. })
            ));

            assert!(
                sibling_sentinel.is_file(),
                "sibling victim deleted for alias '{bad_alias}'"
            );
            assert!(
                abs_sentinel.is_file(),
                "absolute victim deleted for alias '{bad_alias}'"
            );
            assert!(
                cache_parent.is_dir(),
                "cache parent deleted for alias '{bad_alias}'"
            );
        }
    }
}
