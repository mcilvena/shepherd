use std::fs;
use std::path::Path;
use std::str::FromStr;

use crate::error::{Result, ShepardError};
use crate::model::Config;

/// Known top-level configuration keys in `config.toml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKey {
    DefaultRepo,
}

impl ConfigKey {
    /// All supported configuration keys.
    pub const ALL: &'static [Self] = &[Self::DefaultRepo];

    /// Canonical TOML key name.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DefaultRepo => "default_repo",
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
    type Err = ShepardError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim() {
            "default_repo" | "default-repo" => Ok(Self::DefaultRepo),
            other => Err(ShepardError::UnknownConfigKey {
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

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    Ok(())
}

impl Config {
    /// Get the string value of `key`, if set.
    pub fn get_key(&self, key: ConfigKey) -> Option<&str> {
        match key {
            ConfigKey::DefaultRepo => self.default_repo.as_deref(),
        }
    }

    /// Set `key` to `value` after trimming whitespace and validating non-emptiness.
    pub fn set_key(&mut self, key: ConfigKey, value: String) -> Result<()> {
        let trimmed = value.trim().to_string();
        if trimmed.is_empty() {
            return Err(ShepardError::InvalidConfigValue {
                key: key.as_str().to_string(),
                reason: "value cannot be empty".to_string(),
            });
        }

        match key {
            ConfigKey::DefaultRepo => {
                self.default_repo = Some(trimmed);
            }
        }
        Ok(())
    }

    /// Clear `key`.
    pub fn unset_key(&mut self, key: ConfigKey) {
        match key {
            ConfigKey::DefaultRepo => {
                self.default_repo = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::model::RepoSource;

    #[test]
    fn load_missing_file_returns_default() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = load(&dir.path().join("config.toml")).expect("load default");
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn save_creates_parent_dirs_and_round_trips() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("nested").join("shepard").join("config.toml");

        let cfg = Config {
            version: 1,
            default_repo: Some("acme/herdr-packages".to_string()),
            repos: vec![RepoSource {
                alias: "acme".to_string(),
                remote: "acme/herdr-packages".to_string(),
                default_ref: Some("main".to_string()),
            }],
        };

        save(&path, &cfg).expect("save config");
        assert!(path.is_file());

        let loaded = load(&path).expect("reload config");
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn config_key_parses_snake_and_kebab_case() {
        assert_eq!(
            ConfigKey::from_str("default_repo").expect("snake_case"),
            ConfigKey::DefaultRepo
        );
        assert_eq!(
            ConfigKey::from_str("default-repo").expect("kebab-case"),
            ConfigKey::DefaultRepo
        );

        let err = ConfigKey::from_str("unknown_key").expect_err("should reject unknown key");
        assert!(matches!(err, ShepardError::UnknownConfigKey { .. }));
    }

    #[test]
    fn set_and_unset_key_validate_and_mutate() {
        let mut cfg = Config::default();

        let err = cfg
            .set_key(ConfigKey::DefaultRepo, "   ".to_string())
            .expect_err("empty value should fail");
        assert!(matches!(err, ShepardError::InvalidConfigValue { .. }));

        cfg.set_key(ConfigKey::DefaultRepo, "  acme/herdr-packages  ".to_string())
            .expect("valid value");
        assert_eq!(
            cfg.get_key(ConfigKey::DefaultRepo),
            Some("acme/herdr-packages")
        );

        cfg.unset_key(ConfigKey::DefaultRepo);
        assert_eq!(cfg.get_key(ConfigKey::DefaultRepo), None);
    }
}
