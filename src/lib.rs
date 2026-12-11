pub mod audit;
pub mod cli;
pub mod commands;
pub mod config;
pub mod discovery;
pub mod error;
pub mod git;
pub mod herdr;
pub mod model;
pub mod paths;

use cli::{Cli, Commands, RepoCommand};
use error::{Result, ShepherdError};
use paths::AppPaths;

/// Execute a parsed CLI invocation.
pub fn run(cli: Cli) -> Result<()> {
    let paths = AppPaths::resolve(
        cli.herdr_home.as_deref(),
        cli.config_dir.as_deref(),
        cli.system_config.as_deref(),
    );

    match cli.command {
        Commands::Config { action } => commands::config::run(&paths, action, cli.json),
        Commands::Doctor => commands::doctor::run(&paths, cli.json),
        Commands::Repo { action } => {
            let command = match action {
                RepoCommand::Add { .. } => "repo add",
                RepoCommand::List => "repo list",
                RepoCommand::Remove { .. } => "repo remove",
                RepoCommand::Sync { .. } => "repo sync",
            };
            Err(ShepherdError::NotImplemented { command })
        }
        Commands::RepoInit {
            path,
            kind,
            name,
            with_example,
            no_git,
            force,
        } => commands::repo_init::run(
            &path,
            kind,
            name.as_deref(),
            with_example,
            no_git,
            force,
            cli.json,
        ),
        Commands::List { .. } => Err(ShepherdError::NotImplemented { command: "list" }),
        Commands::Inspect { .. } => Err(ShepherdError::NotImplemented { command: "inspect" }),
        Commands::Install { .. } => Err(ShepherdError::NotImplemented { command: "install" }),
        Commands::Update { .. } => Err(ShepherdError::NotImplemented { command: "update" }),
        Commands::Rollback { .. } => Err(ShepherdError::NotImplemented {
            command: "rollback",
        }),
        Commands::Remove { .. } => Err(ShepherdError::NotImplemented { command: "remove" }),
        Commands::Status => Err(ShepherdError::NotImplemented { command: "status" }),
        Commands::Diff { .. } => Err(ShepherdError::NotImplemented { command: "diff" }),
        Commands::Export { .. } => Err(ShepherdError::NotImplemented { command: "export" }),
        Commands::Validate { .. } => Err(ShepherdError::NotImplemented {
            command: "validate",
        }),
    }
}
