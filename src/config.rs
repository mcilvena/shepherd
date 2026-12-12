use std::fs;
use std::path::Path;
use std::str::FromStr;

use crate::error::{Result, ShepherdError};
use crate::model::{Config, GitProtocol, RepoSource};

/// Known top-level configuration keys in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKey {
    DefaultRepo,
    GithubHost,
    GitProtocol,
    AllowedOrgs,
    AllowedRepos,
    ExplainCommand,
}

impl ConfigKey {
    /// All supported configuration keys.
    pub const ALL: &'static [Self] = &[
        Self::DefaultRepo,
        Self::GithubHost,
        Self::GitProtocol,
        Self::AllowedOrgs,
        Self::AllowedRepos,
        Self::ExplainCommand,
    ];

    /// Canonical TOML key name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DefaultRepo => "default_repo",
            Self::GithubHost => "github_host",
            Self::GitProtocol => "git_protocol",
            Self::AllowedOrgs => "allowed_orgs",
            Self::AllowedRepos => "allowed_repos",
            Self::ExplainCommand => "explain_command",
        }
    }

    /// Comma-separated list of valid key names for error messages.
    pub fn valid_keys_list() -> String {
        Self::ALL
            .iter()
            .map(Self::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl FromStr for ConfigKey {
    type Err = ShepherdError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim() {
            "default_repo" | "default-repo" => Ok(Self::DefaultRepo),
            "github_host" | "github-host" => Ok(Self::GithubHost),
            "git_protocol" | "git-protocol" => Ok(Self::GitProtocol),
            "allowed_orgs" | "allowed-orgs" => Ok(Self::AllowedOrgs),
            "allowed_repos" | "allowed-repos" => Ok(Self::AllowedRepos),
            "explain_command" | "explain-command" => Ok(Self::ExplainCommand),
            other => Err(ShepherdError::UnknownConfigKey {
                key: other.to_string(),
                valid_keys: Self::valid_keys_list(),
            }),
        }
    }
}

/// Load `config.toml` from `path`, returning `Config::default()` if the file does not exist.
pub fn load(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let raw = fs::read_to_string(path)?;
    let cfg: Config = toml::from_str(&raw)?;
    Ok(cfg)
}

/// Load effective configuration by layering user `config.toml` over optional system defaults.
///
/// Merge rules:
/// - `default_repo`, `github_host`, `git_protocol`: user overrides system if `Some`, else system.
/// - `allowed_orgs` and `allowed_repos`: if system defines a non-empty allowlist, system policy wins
///   and cannot be loosened by user config; otherwise user allowlist applies.
/// - `repos`: system repos combined with user repos (matching `alias` is overridden by user).
///
/// The OS-default managed file (`/etc/shepherd/config.toml` and friends) is always applied when it
/// exists, even if `--system-config` / `SHEPHERD_SYSTEM_CONFIG` point somewhere else, and it wins
/// over that override. Otherwise a user could drop IT policy by passing an empty file. A managed
/// file that exists but cannot be read or parsed is an error (fail closed), not silently ignored.
pub fn load_effective(system_path: Option<&Path>, user_path: &Path) -> Result<Config> {
    load_effective_with_managed(
        Some(&crate::paths::default_system_config_path()),
        system_path,
        user_path,
    )
}

/// Like [`load_effective`], with the always-enforced managed file given explicitly.
pub fn load_effective_with_managed(
    managed_path: Option<&Path>,
    system_path: Option<&Path>,
    user_path: &Path,
) -> Result<Config> {
    let load_if_exists = |path: Option<&Path>| -> Result<Config> {
        match path {
            Some(p) if p.exists() => load(p),
            _ => Ok(Config::default()),
        }
    };
    let override_cfg = load_if_exists(system_path)?;
    // Skip the managed layer when it is the same file (the normal, un-overridden case).
    let managed_cfg = if managed_path == system_path {
        Config::default()
    } else {
        load_if_exists(managed_path)?
    };
    let system_cfg = merge_managed(override_cfg, managed_cfg);
    let user_cfg = load(user_path)?;

    Ok(merge_configs(system_cfg, user_cfg))
}

/// Layer the always-enforced managed config over an overridden system config: managed values and
/// non-empty allowlists win; repositories are combined (managed wins on alias).
fn merge_managed(base: Config, managed: Config) -> Config {
    let mut repos = base.repos;
    for repo in managed.repos {
        if let Some(existing) = repos.iter_mut().find(|r| r.alias == repo.alias) {
            *existing = repo;
        } else {
            repos.push(repo);
        }
    }
    Config {
        version: base.version.max(managed.version),
        default_repo: managed.default_repo.or(base.default_repo),
        github_host: managed.github_host.or(base.github_host),
        git_protocol: managed.git_protocol.or(base.git_protocol),
        allowed_orgs: if managed.allowed_orgs.is_empty() {
            base.allowed_orgs
        } else {
            managed.allowed_orgs
        },
        allowed_repos: if managed.allowed_repos.is_empty() {
            base.allowed_repos
        } else {
            managed.allowed_repos
        },
        explain_command: managed.explain_command.or(base.explain_command),
        explain_allowed: managed.explain_allowed.or(base.explain_allowed),
        repos,
    }
}

fn merge_configs(system: Config, user: Config) -> Config {
    let mut repos: Vec<RepoSource> = system.repos;
    for user_repo in user.repos {
        if let Some(existing) = repos.iter_mut().find(|r| r.alias == user_repo.alias) {
            *existing = user_repo;
        } else {
            repos.push(user_repo);
        }
    }

    let allowed_orgs = if system.allowed_orgs.is_empty() {
        user.allowed_orgs
    } else {
        system.allowed_orgs
    };

    let allowed_repos = if system.allowed_repos.is_empty() {
        user.allowed_repos
    } else {
        system.allowed_repos
    };

    Config {
        version: user.version.max(system.version),
        default_repo: user.default_repo.or(system.default_repo),
        github_host: user.github_host.or(system.github_host),
        git_protocol: user.git_protocol.or(system.git_protocol),
        allowed_orgs,
        allowed_repos,
        explain_command: user.explain_command.or(system.explain_command),
        // A system-level `false` cannot be switched back on by the user.
        explain_allowed: match system.explain_allowed {
            Some(false) => Some(false),
            _ => user.explain_allowed.or(system.explain_allowed),
        },
        repos,
    }
}

/// Persist `config` to `path`, creating parent directories and writing atomically.
pub fn save(path: &Path, config: &Config) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let serialized = toml::to_string_pretty(config)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let tmp_path = path.with_file_name(format!("{file_name}.tmp.{}", std::process::id()));

    if let Err(err) = fs::write(&tmp_path, serialized) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    #[cfg(windows)]
    if path.exists() {
        let _ = fs::remove_file(path);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

fn parse_csv_list(key: ConfigKey, raw: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for item in raw.split(',') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            return Err(ShepherdError::InvalidConfigValue {
                key: key.as_str().to_string(),
                reason: "comma-separated list cannot contain empty entries".to_string(),
            });
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

impl Config {
    /// Get the string representation of `key`, if set (lists are comma-joined).
    pub fn get_key(&self, key: ConfigKey) -> Option<String> {
        match key {
            ConfigKey::DefaultRepo => self.default_repo.clone(),
            ConfigKey::GithubHost => self.github_host.clone(),
            ConfigKey::GitProtocol => self.git_protocol.map(|p| p.to_string()),
            ConfigKey::AllowedOrgs => {
                (!self.allowed_orgs.is_empty()).then(|| self.allowed_orgs.join(","))
            }
            ConfigKey::AllowedRepos => {
                (!self.allowed_repos.is_empty()).then(|| self.allowed_repos.join(","))
            }
            ConfigKey::ExplainCommand => self.explain_command.clone(),
        }
    }

    /// Set `key` to `value` after trimming whitespace and validating.
    pub fn set_key(&mut self, key: ConfigKey, value: String) -> Result<()> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(ShepherdError::InvalidConfigValue {
                key: key.as_str().to_string(),
                reason: "value cannot be empty".to_string(),
            });
        }

        match key {
            ConfigKey::DefaultRepo => {
                self.default_repo = Some(trimmed.to_string());
            }
            ConfigKey::GithubHost => {
                self.github_host = Some(trimmed.to_string());
            }
            ConfigKey::GitProtocol => {
                self.git_protocol = Some(GitProtocol::from_str(trimmed)?);
            }
            ConfigKey::AllowedOrgs => {
                self.allowed_orgs = parse_csv_list(key, trimmed)?;
            }
            ConfigKey::AllowedRepos => {
                self.allowed_repos = parse_csv_list(key, trimmed)?;
            }
            ConfigKey::ExplainCommand => {
                self.explain_command = Some(trimmed.to_string());
            }
        }
        Ok(())
    }

    /// Clear `key`.
    pub fn unset_key(&mut self, key: ConfigKey) {
        match key {
            ConfigKey::DefaultRepo => self.default_repo = None,
            ConfigKey::GithubHost => self.github_host = None,
            ConfigKey::GitProtocol => self.git_protocol = None,
            ConfigKey::AllowedOrgs => self.allowed_orgs.clear(),
            ConfigKey::AllowedRepos => self.allowed_repos.clear(),
            ConfigKey::ExplainCommand => self.explain_command = None,
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn load_missing_file_returns_default() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = load(&dir.path().join("config.toml")).expect("load default");
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn save_creates_parent_dirs_and_round_trips() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir
            .path()
            .join("nested")
            .join("shepherd")
            .join("config.toml");

        let cfg = Config {
            version: 1,
            default_repo: Some("acme/herdr-packages".to_string()),
            github_host: Some("github.acme.com".to_string()),
            git_protocol: Some(GitProtocol::Https),
            allowed_orgs: vec!["acme".to_string()],
            allowed_repos: vec!["acme/herdr-packages".to_string()],
            repos: vec![RepoSource {
                alias: "acme".to_string(),
                remote: "acme/herdr-packages".to_string(),
                default_ref: Some("main".to_string()),
            }],
            explain_command: None,
            explain_allowed: None,
        };

        save(&path, &cfg).expect("save config");
        assert!(path.is_file());

        let loaded = load(&path).expect("reload config");
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn config_key_parses_all_variants() {
        for (raw, expected) in [
            ("default_repo", ConfigKey::DefaultRepo),
            ("default-repo", ConfigKey::DefaultRepo),
            ("github_host", ConfigKey::GithubHost),
            ("github-host", ConfigKey::GithubHost),
            ("git_protocol", ConfigKey::GitProtocol),
            ("git-protocol", ConfigKey::GitProtocol),
            ("allowed_orgs", ConfigKey::AllowedOrgs),
            ("allowed-orgs", ConfigKey::AllowedOrgs),
            ("allowed_repos", ConfigKey::AllowedRepos),
            ("allowed-repos", ConfigKey::AllowedRepos),
            ("explain_command", ConfigKey::ExplainCommand),
            ("explain-command", ConfigKey::ExplainCommand),
        ] {
            assert_eq!(ConfigKey::from_str(raw).expect("valid key"), expected);
        }

        let err = ConfigKey::from_str("unknown_key").expect_err("should reject unknown key");
        assert!(matches!(err, ShepherdError::UnknownConfigKey { .. }));
    }

    #[test]
    fn set_and_unset_key_validate_and_mutate_all_fields() {
        let mut cfg = Config::default();

        assert!(matches!(
            cfg.set_key(ConfigKey::DefaultRepo, "   ".to_string()),
            Err(ShepherdError::InvalidConfigValue { .. })
        ));
        assert!(matches!(
            cfg.set_key(ConfigKey::GitProtocol, "ftp".to_string()),
            Err(ShepherdError::InvalidConfigValue { .. })
        ));
        assert!(matches!(
            cfg.set_key(ConfigKey::AllowedOrgs, "acme, ".to_string()),
            Err(ShepherdError::InvalidConfigValue { .. })
        ));

        cfg.set_key(ConfigKey::DefaultRepo, "acme/herdr-packages".to_string())
            .expect("default_repo");
        cfg.set_key(ConfigKey::GithubHost, "github.acme.com".to_string())
            .expect("github_host");
        cfg.set_key(ConfigKey::GitProtocol, "https".to_string())
            .expect("git_protocol");
        cfg.set_key(ConfigKey::AllowedOrgs, "acme, acme-eng, acme".to_string())
            .expect("allowed_orgs");
        cfg.set_key(ConfigKey::AllowedRepos, "acme/herdr-packages".to_string())
            .expect("allowed_repos");

        assert_eq!(
            cfg.get_key(ConfigKey::DefaultRepo).as_deref(),
            Some("acme/herdr-packages")
        );
        assert_eq!(
            cfg.get_key(ConfigKey::GithubHost).as_deref(),
            Some("github.acme.com")
        );
        assert_eq!(
            cfg.get_key(ConfigKey::GitProtocol).as_deref(),
            Some("https")
        );
        assert_eq!(
            cfg.get_key(ConfigKey::AllowedOrgs).as_deref(),
            Some("acme,acme-eng")
        );
        assert_eq!(
            cfg.get_key(ConfigKey::AllowedRepos).as_deref(),
            Some("acme/herdr-packages")
        );

        for &key in ConfigKey::ALL {
            cfg.unset_key(key);
            assert_eq!(cfg.get_key(key), None);
        }
    }

    #[test]
    fn load_effective_merges_system_and_user_policies() {
        let dir = TempDir::new().expect("tempdir");
        let system_path = dir.path().join("system.toml");
        let user_path = dir.path().join("user.toml");

        let system_cfg = Config {
            version: 1,
            default_repo: Some("acme/corp-herdr".to_string()),
            github_host: Some("github.acme.com".to_string()),
            git_protocol: Some(GitProtocol::Https),
            allowed_orgs: vec!["acme".to_string()],
            allowed_repos: Vec::new(),
            repos: vec![RepoSource {
                alias: "corp".to_string(),
                remote: "acme/corp-herdr".to_string(),
                default_ref: Some("main".to_string()),
            }],
            explain_command: None,
            explain_allowed: None,
        };
        save(&system_path, &system_cfg).expect("save system");

        let user_cfg = Config {
            version: 1,
            default_repo: Some("acme/team-herdr".to_string()),
            github_host: None,
            git_protocol: None,
            allowed_orgs: vec!["untrusted-org".to_string()],
            allowed_repos: vec!["acme/team-herdr".to_string()],
            repos: vec![
                RepoSource {
                    alias: "corp".to_string(),
                    remote: "acme/corp-herdr".to_string(),
                    default_ref: Some("v2".to_string()),
                },
                RepoSource {
                    alias: "team".to_string(),
                    remote: "acme/team-herdr".to_string(),
                    default_ref: None,
                },
            ],
            explain_command: None,
            explain_allowed: None,
        };
        save(&user_path, &user_cfg).expect("save user");

        let effective = load_effective(Some(&system_path), &user_path).expect("merge");
        assert_eq!(effective.default_repo.as_deref(), Some("acme/team-herdr"));
        assert_eq!(effective.github_host.as_deref(), Some("github.acme.com"));
        assert_eq!(effective.git_protocol, Some(GitProtocol::Https));
        // System non-empty allowlist cannot be bypassed by user config
        assert_eq!(effective.allowed_orgs, vec!["acme".to_string()]);
        // System had empty allowed_repos, so user's applies
        assert_eq!(effective.allowed_repos, vec!["acme/team-herdr".to_string()]);
        // Repos merged with user overriding matching alias
        assert_eq!(effective.repos.len(), 2);
        assert_eq!(effective.repos[0].alias, "corp");
        assert_eq!(effective.repos[0].default_ref.as_deref(), Some("v2"));
        assert_eq!(effective.repos[1].alias, "team");
    }
    #[test]
    fn managed_policy_cannot_be_dropped_by_overriding_system_config() {
        let dir = tempfile::tempdir().expect("tempdir");
        let managed = dir.path().join("managed.toml");
        let empty = dir.path().join("empty.toml");
        let user = dir.path().join("user.toml");
        fs::write(&managed, "version = 1\nallowed_orgs = [\"acme\"]\n").unwrap();
        fs::write(&empty, "version = 1\n").unwrap();
        fs::write(&user, "version = 1\nallowed_orgs = [\"evil\"]\n").unwrap();

        // Override points at an empty file and the user config tries to loosen: managed still wins.
        let cfg = load_effective_with_managed(Some(&managed), Some(&empty), &user).unwrap();
        assert_eq!(cfg.allowed_orgs, vec!["acme".to_string()]);

        // Even an override that sets its own allowlist cannot replace the managed one.
        let loose = dir.path().join("loose.toml");
        fs::write(&loose, "version = 1\nallowed_orgs = [\"evil\"]\n").unwrap();
        let cfg = load_effective_with_managed(Some(&managed), Some(&loose), &user).unwrap();
        assert_eq!(cfg.allowed_orgs, vec!["acme".to_string()]);

        // No managed file: the override behaves as before.
        let missing = dir.path().join("missing.toml");
        let cfg = load_effective_with_managed(Some(&missing), Some(&loose), &user).unwrap();
        assert_eq!(cfg.allowed_orgs, vec!["evil".to_string()]);
    }

    #[test]
    fn unparseable_managed_policy_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let managed = dir.path().join("managed.toml");
        let user = dir.path().join("user.toml");
        fs::write(&managed, "this is = not [valid toml").unwrap();
        fs::write(&user, "version = 1\n").unwrap();
        assert!(load_effective_with_managed(Some(&managed), None, &user).is_err());
    }

    #[test]
    fn explain_policy_cannot_be_reenabled_by_the_user() {
        let system = Config {
            explain_allowed: Some(false),
            ..Config::default()
        };
        let user = Config {
            explain_allowed: Some(true),
            explain_command: Some("claude -p".to_string()),
            ..Config::default()
        };
        let merged = merge_configs(system, user);
        assert_eq!(merged.explain_allowed, Some(false));
        assert_eq!(merged.explain_command.as_deref(), Some("claude -p"));

        let managed = Config {
            explain_command: Some("managed-agent".to_string()),
            ..Config::default()
        };
        let base = Config {
            explain_command: Some("mine".to_string()),
            ..Config::default()
        };
        assert_eq!(
            merge_managed(base, managed).explain_command.as_deref(),
            Some("managed-agent")
        );
    }
}
