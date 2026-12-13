use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};
use serde::Serialize;

/// CLI tool for safely managing and sharing Herdr layouts and mods via GitHub repositories.
#[derive(Debug, Parser)]
#[command(name = "shepherd", version, about)]
pub struct Cli {
    /// Path to Herdr's app home directory.
    #[arg(long, global = true, env = "HERDR_APP_HOME", value_name = "PATH")]
    pub herdr_home: Option<PathBuf>,

    /// Path to Shepherd's user configuration directory.
    #[arg(long, global = true, env = "SHEPHERD_CONFIG_DIR", value_name = "PATH")]
    pub config_dir: Option<PathBuf>,

    /// Path to optional system-wide defaults config file.
    #[arg(
        long,
        global = true,
        env = "SHEPHERD_SYSTEM_CONFIG",
        value_name = "PATH"
    )]
    pub system_config: Option<PathBuf>,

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
    /// Manage Shepherd's configuration (`config.toml`).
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
    /// Search the herdr.dev gallery for layouts and mods.
    Browse {
        /// Words to match against names, descriptions and authors.
        query: Option<String>,
        /// Show only layouts or only mods.
        #[arg(long, value_enum)]
        kind: Option<crate::commands::browse::BrowseKind>,
        /// Result ordering.
        #[arg(long, value_enum, default_value = "stars")]
        sort: crate::commands::browse::BrowseSort,
        /// Maximum number of results.
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Re-download the gallery instead of using the one-hour cache.
        #[arg(long)]
        refresh: bool,
    },
    /// Inspect a package's recipe, files, and capabilities before installing.
    Inspect {
        /// Package identifier (e.g. `name`, `alias/name`, or `owner/repo:name`).
        package: String,
        /// Also ask your local agent (the `explain_command` config) to explain the findings in
        /// plain language. Opt-in: nothing is sent anywhere unless you pass this and have set it.
        #[arg(long)]
        explain: bool,
        /// With --explain, also tell the agent your OS and which Herdr mods and layouts you have,
        /// so its advice can relate to this machine.
        #[arg(long, requires = "explain")]
        explain_context: bool,
    },
    /// Install a layout or mod from a repository.
    Install {
        /// Package identifier (e.g. `name`, `alias/name`, or `owner/repo:name`).
        package: String,
        /// Install under a different local name to avoid collisions.
        #[arg(long = "as")]
        install_as: Option<String>,
        /// Pin to a specific Git branch, tag, or commit SHA.
        #[arg(long = "ref")]
        git_ref: Option<String>,
        /// Activate an installed layout immediately in Herdr.
        #[arg(long)]
        activate: bool,
        /// Skip merging the package's `keys.json`.
        #[arg(long)]
        no_keys: bool,
        /// Show what would be installed without modifying files.
        #[arg(long)]
        dry_run: bool,
        /// Skip running `herdr-app check` after staging.
        #[arg(long)]
        skip_check: bool,
        /// Automatically confirm capability warnings and prompts.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Update one or all Shepherd-managed layouts and mods.
    Update {
        /// Package name to update.
        package: Option<String>,
        /// Update all Shepherd-managed packages.
        #[arg(long)]
        all: bool,
        /// Overwrite local edits (a backup snapshot is still saved).
        #[arg(long)]
        force: bool,
        /// Show what would be updated without modifying files.
        #[arg(long)]
        dry_run: bool,
        /// Skip running `herdr-app check` before applying.
        #[arg(long)]
        skip_check: bool,
        /// Automatically confirm capability warnings and prompts.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Restore a package to its previous backup snapshot.
    Rollback {
        /// Installed package name to roll back.
        package: String,
        /// Show what would be restored without modifying files.
        #[arg(long)]
        dry_run: bool,
    },
    /// Safely remove a Shepherd-managed layout or mod.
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
    /// Show status and local drift of Shepherd-managed packages.
    Status,
    /// Show local modifications for an installed package against its lockfile state.
    Diff {
        /// Installed package name to diff.
        package: String,
    },
    /// Export a local layout or mod from Herdr home into a shareable convention folder.
    Export {
        /// Local layout or mod name in Herdr home.
        name: String,
        /// Destination directory for the exported package.
        dest: PathBuf,
        /// Skip running `herdr-app check` during export.
        #[arg(long)]
        skip_check: bool,
        /// Overwrite existing files in destination.
        #[arg(long)]
        force: bool,
    },
    /// Validate a layout/mod repository against Herdr conventions (for local & CI checks).
    Validate {
        /// Path to repository or package directory to validate.
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Skip running `herdr-app check` on mods.
        #[arg(long)]
        skip_check: bool,
    },
    /// Check local environment, external tools, and Herdr installation.
    Doctor,
}

/// Template kind for `shepherd repo-init`.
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
    /// Show the effective configuration (or user-only with `--user`).
    #[command(visible_alias = "list")]
    Show {
        /// Show only user `config.toml` without merging system defaults.
        #[arg(long)]
        user: bool,
    },
    /// Get a configuration value (e.g. `default_repo`, `github_host`, `git_protocol`).
    Get {
        /// Configuration key name.
        key: String,
    },
    /// Set a configuration value and save user `config.toml`.
    Set {
        /// Configuration key name.
        key: String,
        /// Value to assign.
        value: String,
    },
    /// Clear a configuration value and save user `config.toml`.
    Unset {
        /// Configuration key name.
        key: String,
    },
}
