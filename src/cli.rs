use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;

/// CLI tool for safely managing and sharing Herdr layouts and mods via GitHub repositories.
#[derive(Debug, Parser)]
#[command(name = "shepard", version, about)]
pub struct Cli {
    /// Path to Herdr's app home directory.
    #[arg(long, global = true, env = "HERDR_APP_HOME", value_name = "PATH")]
    pub herdr_home: Option<PathBuf>,

    /// Path to Shepard's configuration directory.
    #[arg(long, global = true, env = "SHEPARD_CONFIG_DIR", value_name = "PATH")]
    pub config_dir: Option<PathBuf>,

    /// Emit machine-readable JSON output.
    #[arg(long, global = true)]
    pub json: bool,

    /// Increase output verbosity.
    #[arg(short, long, global = true)]
    pub verbose: bool,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Manage Shepard's configuration (`config.toml`).
    Config {
        #[command(subcommand)]
        action: ConfigCommand,
    },
    /// Manage configured GitHub/Git repositories.
    Repo {
        #[command(subcommand)]
        action: RepoCommand,
    },
    /// Bootstrap a convention-compliant Herdr layout/mod repository.
    RepoInit {
        /// Target directory to initialize.
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Repository template kind to scaffold.
        #[arg(long, value_enum, default_value_t = RepoInitKind::Collection)]
        kind: RepoInitKind,
        /// Package or repository name (defaults to directory name).
        #[arg(long)]
        name: Option<String>,
        /// Include an example mod package when initializing a collection repo.
        #[arg(long)]
        with_example: bool,
        /// Skip running `git init`.
        #[arg(long)]
        no_git: bool,
        /// Overwrite existing scaffold files.
        #[arg(long)]
        force: bool,
    },
    /// List installed and/or available layouts and mods.
    List {
        /// Show only locally installed packages.
        #[arg(long)]
        installed: bool,
        /// Show only packages available from configured repositories.
        #[arg(long)]
        available: bool,
        /// Filter by repository alias.
        #[arg(long)]
        repo: Option<String>,
    },
    /// Inspect a package's recipe, files, and capabilities before installing.
    Inspect {
        /// Package identifier (e.g. `name` or `repo/name`).
        package: String,
    },
    /// Install a layout or mod from a configured repository.
    Install {
        /// Package identifier (e.g. `name` or `repo/name`).
        package: String,
        /// Install under a different local name to avoid collisions.
        #[arg(long = "as")]
        install_as: Option<String>,
        /// Pin to a specific Git branch, tag, or commit SHA.
        #[arg(long = "ref")]
        git_ref: Option<String>,
        /// Show what would be installed without modifying files.
        #[arg(long)]
        dry_run: bool,
        /// Skip running `herdr-app check` after installation.
        #[arg(long)]
        skip_check: bool,
        /// Automatically confirm capability warnings and prompts.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Update one or all Shepard-managed layouts and mods.
    Update {
        /// Package name to update.
        package: Option<String>,
        /// Update all Shepard-managed packages.
        #[arg(long)]
        all: bool,
        /// Show what would be updated without modifying files.
        #[arg(long)]
        dry_run: bool,
        /// Skip running `herdr-app check` after updating.
        #[arg(long)]
        skip_check: bool,
    },
    /// Safely remove a Shepard-managed layout or mod.
    Remove {
        /// Installed package name to remove.
        package: String,
        /// Remove even if local modifications are detected.
        #[arg(long)]
        force: bool,
        /// Show what would be removed without modifying files.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show status and local drift of Shepard-managed packages.
    Status,
    /// Check local environment, external tools, and Herdr installation.
    Doctor,
}

/// Template kind for `shepard repo-init`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RepoInitKind {
    /// Multi-package shared repository (recommended for teams/orgs).
    Collection,
    /// Single-layout repository (`layouts/<name>.json` + `mods/`).
    Layout,
    /// Single-mod repository (`mods/<name>/`).
    Mod,
}

#[derive(Debug, Subcommand)]
pub enum RepoCommand {
    /// Add a repository source (`owner/repo` or Git URL).
    Add {
        /// GitHub `owner/repo` shorthand or Git remote URL.
        remote: String,
        /// Local alias for this repository.
        #[arg(long)]
        alias: Option<String>,
        /// Default Git branch, tag, or commit ref to track.
        #[arg(long = "ref")]
        default_ref: Option<String>,
    },
    /// List configured repositories.
    List,
    /// Remove a configured repository.
    Remove {
        /// Repository alias to remove.
        alias: String,
    },
    /// Fetch latest commits for one or all configured repositories.
    Sync {
        /// Optional repository alias (syncs all if omitted).
        alias: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Print the resolved path to `config.toml`.
    Path,
    /// Initialize `config.toml` with optional defaults.
    Init {
        /// Default repository (`owner/repo`, Git URL, or configured alias).
        #[arg(long)]
        default_repo: Option<String>,
        /// Overwrite an existing `config.toml`.
        #[arg(long)]
        force: bool,
    },
    /// Show the effective configuration.
    #[command(visible_alias = "list")]
    Show,
    /// Get a configuration value (e.g. `default_repo`).
    Get {
        /// Configuration key name.
        key: String,
    },
    /// Set a configuration value and save `config.toml`.
    Set {
        /// Configuration key name.
        key: String,
        /// Value to assign.
        value: String,
    },
    /// Clear a configuration value and save `config.toml`.
    Unset {
        /// Configuration key name.
        key: String,
    },
}
