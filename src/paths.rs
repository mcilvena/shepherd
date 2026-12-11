use std::path::{Path, PathBuf};

use directories::{BaseDirs, ProjectDirs};
use serde::Serialize;

/// Resolved filesystem paths for Herdr and Shepard state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppPaths {
    /// Path to Herdr's app home (`~/.config/herdr-app` or `HERDR_APP_HOME`).
    pub herdr_home: PathBuf,
    /// Path to Shepard's config directory (`config.toml`, `lock.toml`).
    pub config_dir: PathBuf,
    /// Path to Shepard's cached Git repositories.
    pub cache_dir: PathBuf,
}

impl AppPaths {
    /// Resolve `AppPaths` from optional CLI overrides, environment variables, and OS defaults.
    ///
    /// Precedence:
    /// - `herdr_home`: explicit `--herdr-home` (or `HERDR_APP_HOME` via clap) > `$HOME/.config/herdr-app`
    /// - `config_dir`: explicit `--config-dir` (or `SHEPARD_CONFIG_DIR` via clap) > `ProjectDirs` config dir > `$HOME/.config/shepard`
    /// - `cache_dir`: `<config_dir>/cache/repos` when `config_dir` is overridden, else `ProjectDirs` cache dir `/repos`
    pub fn resolve(herdr_home_override: Option<&Path>, config_dir_override: Option<&Path>) -> Self {
        let home_dir = BaseDirs::new()
            .map(|b| b.home_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));

        let herdr_home = herdr_home_override
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("HERDR_APP_HOME").map(PathBuf::from))
            .unwrap_or_else(|| home_dir.join(".config").join("herdr-app"));

        let explicit_config = config_dir_override
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("SHEPARD_CONFIG_DIR").map(PathBuf::from));

        let project_dirs = ProjectDirs::from("", "", "shepard");

        let (config_dir, cache_dir) = match explicit_config {
            Some(dir) => {
                let cache = dir.join("cache").join("repos");
                (dir, cache)
            }
            None => {
                let cfg = project_dirs
                    .as_ref()
                    .map(|p| p.config_dir().to_path_buf())
                    .unwrap_or_else(|| home_dir.join(".config").join("shepard"));
                let cache = project_dirs
                    .as_ref()
                    .map(|p| p.cache_dir().join("repos"))
                    .unwrap_or_else(|| home_dir.join(".cache").join("shepard").join("repos"));
                (cfg, cache)
            }
        };

        Self {
            herdr_home,
            config_dir,
            cache_dir,
        }
    }

    /// Herdr's `layouts/` directory.
    pub fn layouts_dir(&self) -> PathBuf {
        self.herdr_home.join("layouts")
    }

    /// Herdr's `mods/` directory.
    pub fn mods_dir(&self) -> PathBuf {
        self.herdr_home.join("mods")
    }

    /// Herdr's `installed.json` inventory file.
    pub fn installed_json(&self) -> PathBuf {
        self.herdr_home.join("installed.json")
    }

    /// Herdr's `keys.json` keybindings file.
    pub fn keys_json(&self) -> PathBuf {
        self.herdr_home.join("keys.json")
    }

    /// Shepard's `config.toml` file.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    /// Shepard's `lock.toml` file.
    pub fn lock_file(&self) -> PathBuf {
        self.config_dir.join("lock.toml")
    }

    /// Directory where cloned Git repositories are cached.
    pub fn repos_cache_dir(&self) -> &Path {
        &self.cache_dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_overrides_isolate_all_paths() {
        let herdr = Path::new("/tmp/custom-herdr");
        let cfg = Path::new("/tmp/custom-shepard");
        let paths = AppPaths::resolve(Some(herdr), Some(cfg));

        assert_eq!(paths.herdr_home, herdr);
        assert_eq!(paths.config_dir, cfg);
        assert_eq!(paths.cache_dir, cfg.join("cache").join("repos"));
        assert_eq!(paths.layouts_dir(), herdr.join("layouts"));
        assert_eq!(paths.mods_dir(), herdr.join("mods"));
        assert_eq!(paths.installed_json(), herdr.join("installed.json"));
        assert_eq!(paths.keys_json(), herdr.join("keys.json"));
        assert_eq!(paths.config_file(), cfg.join("config.toml"));
        assert_eq!(paths.lock_file(), cfg.join("lock.toml"));
        assert_eq!(paths.repos_cache_dir(), cfg.join("cache").join("repos"));
    }
}
