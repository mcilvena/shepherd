pub mod allowlist;
pub mod audit;
pub mod backup;
pub mod cli;
pub mod commands;
pub mod config;
pub mod discovery;
pub mod drift;
pub mod error;
pub mod explain;
pub mod gallery;
pub mod git;
pub mod herdr;
pub mod keys;
pub mod lockfile;
pub mod model;
pub mod modinfo;
pub mod paths;
pub mod rewrite;
pub mod staging;
pub mod style;

use cli::{Cli, Commands};
use error::Result;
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
        Commands::Repo { action } => commands::repo::run(&paths, action, cli.json),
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
        Commands::List {
            installed,
            available,
            repo,
        } => commands::list::run(&paths, installed, available, repo.as_deref(), cli.json),
        Commands::Browse {
            query,
            kind,
            sort,
            limit,
            refresh,
        } => commands::browse::run(
            &paths,
            query.as_deref(),
            kind,
            sort,
            limit,
            refresh,
            cli.json,
        ),
        Commands::Inspect {
            package,
            explain,
            explain_context,
        } => commands::inspect::run(
            &paths,
            &package,
            cli.json,
            commands::inspect::ExplainOpts {
                enabled: explain,
                context: explain_context,
            },
        ),
        Commands::Install {
            package,
            install_as,
            git_ref,
            activate,
            no_keys,
            dry_run,
            skip_check,
            yes,
        } => commands::install::run(
            &paths,
            &package,
            commands::install::InstallOptions {
                install_as: install_as.as_deref(),
                git_ref: git_ref.as_deref(),
                activate,
                no_keys,
                dry_run,
                skip_check,
                yes,
                json_output: cli.json,
            },
        ),
        Commands::Update {
            package,
            all,
            force,
            dry_run,
            skip_check,
            yes,
        } => commands::update::run(
            &paths,
            commands::update::UpdateOptions {
                package: package.as_deref(),
                all,
                force,
                dry_run,
                skip_check,
                yes,
                json_output: cli.json,
            },
        ),
        Commands::Rollback { package, dry_run } => {
            commands::rollback::run(&paths, &package, dry_run, cli.json)
        }
        Commands::Remove {
            package,
            force,
            dry_run,
        } => commands::remove::run(
            &paths,
            &package,
            commands::remove::RemoveOptions {
                force,
                dry_run,
                json_output: cli.json,
            },
        ),
        Commands::Status => commands::status::run(&paths, cli.json),
        Commands::Diff { package } => commands::diff::run(&paths, &package, cli.json),
        Commands::Export {
            name,
            dest,
            skip_check,
            force,
        } => commands::export::run(&paths, &name, &dest, skip_check, force, cli.json),
        Commands::Validate { path, skip_check } => {
            commands::validate::run(&path, skip_check, cli.json)
        }
    }
}
