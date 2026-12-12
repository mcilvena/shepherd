use crate::style;
use anstream::println;
use std::path::Path;
use std::str::FromStr;

use serde::Serialize;

use crate::cli::ConfigCommand;
use crate::config::{self, ConfigKey};
use crate::error::{Result, ShepherdError};
use crate::model::Config;
use crate::paths::AppPaths;

#[derive(Serialize)]
struct PathOutput<'a> {
    path: &'a Path,
    exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_config_path: Option<&'a Path>,
    system_config_exists: bool,
}

#[derive(Serialize)]
struct ConfigOutput<'a> {
    path: &'a Path,
    exists: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_config_path: Option<&'a Path>,
    system_config_exists: bool,
    config: &'a Config,
}

#[derive(Serialize)]
struct KeyValueOutput<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a Path>,
    key: &'static str,
    value: Option<String>,
}

/// Execute `shepherd config <subcommand>`.
pub fn run(paths: &AppPaths, action: ConfigCommand, json_output: bool) -> Result<()> {
    let config_path = paths.config_file();
    let sys_path = paths.system_config_path.as_deref();
    let sys_exists = sys_path.is_some_and(Path::is_file);

    match action {
        ConfigCommand::Path => {
            if json_output {
                let out = PathOutput {
                    path: &config_path,
                    exists: config_path.is_file(),
                    system_config_path: sys_path,
                    system_config_exists: sys_exists,
                };
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!("{}", config_path.display());
            }
        }
        ConfigCommand::Init {
            default_repo,
            force,
        } => {
            if config_path.exists() && !force {
                return Err(ShepherdError::ConfigAlreadyExists(config_path));
            }
            let mut cfg = Config::default();
            if let Some(repo) = default_repo {
                cfg.set_key(ConfigKey::DefaultRepo, repo)?;
            }
            config::save(&config_path, &cfg)?;

            if json_output {
                let out = ConfigOutput {
                    path: &config_path,
                    exists: true,
                    system_config_path: sys_path,
                    system_config_exists: sys_exists,
                    config: &cfg,
                };
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!(
                    "{} config at {}",
                    style::green(style::bold("Initialized")),
                    style::cyan(config_path.display())
                );
            }
        }
        ConfigCommand::Show { user } => {
            let exists = config_path.is_file();
            let cfg = if user {
                config::load(&config_path)?
            } else {
                config::load_effective(sys_path, &config_path)?
            };
            if json_output {
                let out = ConfigOutput {
                    path: &config_path,
                    exists,
                    system_config_path: sys_path,
                    system_config_exists: sys_exists,
                    config: &cfg,
                };
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                print!("{}", toml::to_string_pretty(&cfg)?);
            }
        }
        ConfigCommand::Get { key } => {
            let parsed_key = ConfigKey::from_str(&key)?;
            let cfg = config::load_effective(sys_path, &config_path)?;
            let value = cfg.get_key(parsed_key);
            if json_output {
                let out = KeyValueOutput {
                    path: None,
                    key: parsed_key.as_str(),
                    value,
                };
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else if let Some(val) = value {
                println!("{val}");
            }
        }
        ConfigCommand::Set { key, value } => {
            let parsed_key = ConfigKey::from_str(&key)?;
            let mut cfg = config::load(&config_path)?;
            cfg.set_key(parsed_key, value)?;
            config::save(&config_path, &cfg)?;

            let updated = cfg.get_key(parsed_key);
            if json_output {
                let out = KeyValueOutput {
                    path: Some(&config_path),
                    key: parsed_key.as_str(),
                    value: updated,
                };
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else if let Some(val) = updated {
                println!(
                    "Set {} = {val} in {}",
                    parsed_key.as_str(),
                    config_path.display()
                );
            }
        }
        ConfigCommand::Unset { key } => {
            let parsed_key = ConfigKey::from_str(&key)?;
            let mut cfg = config::load(&config_path)?;
            cfg.unset_key(parsed_key);
            config::save(&config_path, &cfg)?;

            if json_output {
                let out = KeyValueOutput {
                    path: Some(&config_path),
                    key: parsed_key.as_str(),
                    value: None,
                };
                println!("{}", serde_json::to_string_pretty(&out)?);
            } else {
                println!("Unset {} in {}", parsed_key.as_str(), config_path.display());
            }
        }
    }

    Ok(())
}
