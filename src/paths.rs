use std::path::{Path, PathBuf};

use directories::BaseDirs;
use serde::Serialize;

/// Resolved filesystem paths for Herdr and Shepherd state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppPaths {
    /// Path to Herdr's app home (`~/.config/herdr-app` or `HERDR_APP_HOME`).
    pub herdr_home: PathBuf,
    /// Path to Shepherd's user config directory (`config.toml`, `lock.toml`).
    pub config_dir: PathBuf,
    /// Optional system-wide defaults config file (for MDM/IT-managed rollouts).
    pub system_config_path: Option<PathBuf>,
    /// Path to Shepherd's cached Git repositories.
    pub cache_dir: PathBuf,
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// OS-default location of the IT-managed policy file.
pub fn default_system_config_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/shepherd/config.toml")
    } else if cfg!(target_os = "windows") {
        let program_data = std::env::var_os("PROGRAMDATA")
            .unwrap_or_else(|| std::ffi::OsString::from(r"C:\ProgramData"));
        PathBuf::from(program_data)
            .join("shepherd")
            .join("config.toml")
    } else {
        PathBuf::from("/etc/shepherd/config.toml")
    }
}

impl AppPaths {
    /// Resolve `AppPaths` from optional CLI overrides, environment variables, and defaults.
    ///
    /// Precedence:
    /// - `herdr_home`: `--herdr-home` > `HERDR_APP_HOME` > `$HOME/.config/herdr-app`
    /// - `config_dir`: `--config-dir` > `SHEPHERD_CONFIG_DIR` > `$XDG_CONFIG_HOME/shepherd` > `$HOME/.config/shepherd`
    /// - `system_config_path`: `--system-config` > `SHEPHERD_SYSTEM_CONFIG` > OS default (`/etc/shepherd/config.toml` or `/Library/Application Support/shepherd/config.toml`)
    /// - `cache_dir`: `<config_dir>/cache/repos` when `config_dir` is overridden, else `$XDG_CACHE_HOME/shepherd/repos` > `$HOME/.cache/shepherd/repos`
    pub fn resolve(
        herdr_home_override: Option<&Path>,
        config_dir_override: Option<&Path>,
        system_config_override: Option<&Path>,
    ) -> Self {
        let home_dir = BaseDirs::new()
            .map(|b| b.home_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."));

        Self::resolve_with_env(
            herdr_home_override,
            config_dir_override,
            system_config_override,
            &home_dir,
            non_empty_env("HERDR_APP_HOME"),
            non_empty_env("SHEPHERD_CONFIG_DIR"),
            non_empty_env("SHEPHERD_SYSTEM_CONFIG"),
            non_empty_env("XDG_CONFIG_HOME"),
            non_empty_env("XDG_CACHE_HOME"),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_with_env(
        herdr_home_override: Option<&Path>,
        config_dir_override: Option<&Path>,
        system_config_override: Option<&Path>,
        home_dir: &Path,
        env_herdr_home: Option<PathBuf>,
        env_config_dir: Option<PathBuf>,
        env_system_config: Option<PathBuf>,
        env_xdg_config: Option<PathBuf>,
        env_xdg_cache: Option<PathBuf>,
    ) -> Self {
        let herdr_home = herdr_home_override
            .map(Path::to_path_buf)
            .or(env_herdr_home)
            .unwrap_or_else(|| home_dir.join(".config").join("herdr-app"));

        let explicit_config = config_dir_override
            .map(Path::to_path_buf)
            .or(env_config_dir);

        let (config_dir, cache_dir) = match explicit_config {
            Some(dir) => {
                let cache = dir.join("cache").join("repos");
                (dir, cache)
            }
            None => {
                let cfg = env_xdg_config
                    .map(|xdg| xdg.join("shepherd"))
                    .unwrap_or_else(|| home_dir.join(".config").join("shepherd"));
                let cache = env_xdg_cache
                    .map(|xdg| xdg.join("shepherd").join("repos"))
                    .unwrap_or_else(|| home_dir.join(".cache").join("shepherd").join("repos"));
                (cfg, cache)
            }
        };

        let system_config_path = Some(
            system_config_override
                .map(Path::to_path_buf)
                .or(env_system_config)
                .unwrap_or_else(default_system_config_path),
        );

        Self {
            herdr_home,
            config_dir,
            system_config_path,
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

    /// Shepherd's user `config.toml` file.
    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    /// Shepherd's `lock.toml` file.
    pub fn lock_file(&self) -> PathBuf {
        self.config_dir.join("lock.toml")
    }

    /// Directory where cloned Git repositories are cached.
    pub fn repos_cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Directory where pre-update/pre-force backup snapshots are stored.
    pub fn backups_dir(&self) -> PathBuf {
        self.cache_dir
            .parent()
            .map(|p| p.join("backups"))
            .unwrap_or_else(|| self.config_dir.join("backups"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_paths_use_dot_config_shepherd() {
        let home = Path::new("/home/alice");
        let paths =
            AppPaths::resolve_with_env(None, None, None, home, None, None, None, None, None);

        assert_eq!(paths.herdr_home, home.join(".config").join("herdr-app"));
        assert_eq!(paths.config_dir, home.join(".config").join("shepherd"));
        assert_eq!(
            paths.config_file(),
            home.join(".config").join("shepherd").join("config.toml")
        );
        assert_eq!(
            paths.cache_dir,
            home.join(".cache").join("shepherd").join("repos")
        );
        assert_eq!(
            paths.backups_dir(),
            home.join(".cache").join("shepherd").join("backups")
        );
        assert_eq!(paths.system_config_path, Some(default_system_config_path()));
    }

    #[test]
    fn xdg_env_is_respected_when_no_explicit_override() {
        let home = Path::new("/home/alice");
        let paths = AppPaths::resolve_with_env(
            None,
            None,
            None,
            home,
            None,
            None,
            None,
            Some(PathBuf::from("/xdg/cfg")),
            Some(PathBuf::from("/xdg/cache")),
        );

        assert_eq!(paths.config_dir, Path::new("/xdg/cfg").join("shepherd"));
        assert_eq!(
            paths.cache_dir,
            Path::new("/xdg/cache").join("shepherd").join("repos")
        );
        assert_eq!(
            paths.backups_dir(),
            Path::new("/xdg/cache").join("shepherd").join("backups")
        );
    }

    #[test]
    fn explicit_overrides_isolate_all_paths() {
        let herdr = Path::new("/tmp/custom-herdr");
        let cfg = Path::new("/tmp/custom-shepherd");
        let sys = Path::new("/tmp/system-shepherd.toml");
        let paths = AppPaths::resolve_with_env(
            Some(herdr),
            Some(cfg),
            Some(sys),
            Path::new("/home/alice"),
            None,
            None,
            None,
            Some(PathBuf::from("/xdg/cfg")),
            Some(PathBuf::from("/xdg/cache")),
        );

        assert_eq!(paths.herdr_home, herdr);
        assert_eq!(paths.config_dir, cfg);
        assert_eq!(paths.system_config_path, Some(sys.to_path_buf()));
        assert_eq!(paths.cache_dir, cfg.join("cache").join("repos"));
        assert_eq!(paths.backups_dir(), cfg.join("cache").join("backups"));
        assert_eq!(paths.layouts_dir(), herdr.join("layouts"));
        assert_eq!(paths.mods_dir(), herdr.join("mods"));
        assert_eq!(paths.installed_json(), herdr.join("installed.json"));
        assert_eq!(paths.keys_json(), herdr.join("keys.json"));
        assert_eq!(paths.config_file(), cfg.join("config.toml"));
        assert_eq!(paths.lock_file(), cfg.join("lock.toml"));
        assert_eq!(paths.repos_cache_dir(), cfg.join("cache").join("repos"));
    }
}
