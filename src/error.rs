use std::path::PathBuf;

use thiserror::Error;

/// Domain and infrastructure errors for `shepherd`.
#[derive(Debug, Error)]
pub enum ShepherdError {
    /// Herdr configuration directory was not found at the expected path.
    #[error("herdr home directory not found: {0}")]
    HerdrHomeNotFound(PathBuf),

    /// Attempted to overwrite or remove a Herdr-shipped layout or mod.
    #[error("cannot modify Herdr-shipped {kind} '{name}'")]
    ShippedAssetProtected { kind: String, name: String },

    /// Target layout or mod name already exists locally.
    #[error(
        "{kind} '{name}' already exists locally (use --as <new-name> to install under a different name)"
    )]
    Collision { kind: String, name: String },

    /// Local files differ from the recorded lockfile checksums.
    #[error("local modifications detected in '{name}': {paths:?}")]
    LocalModifications { name: String, paths: Vec<PathBuf> },

    /// Validation such as `herdr-app check` or schema checks failed.
    #[error("validation failed for {target}: {details}")]
    ValidationFailed { target: String, details: String },

    /// Required or requested external CLI tool is unavailable.
    #[error("required tool '{tool}' is unavailable: {hint}")]
    ToolUnavailable {
        tool: &'static str,
        hint: &'static str,
    },

    /// A `git` subprocess exited with a non-zero status.
    #[error("git command failed ({command}): {stderr}")]
    GitFailed { command: String, stderr: String },

    /// Config file already exists when running `config init` without `--force`.
    #[error("config file already exists at {0} (use --force to overwrite)")]
    ConfigAlreadyExists(PathBuf),

    /// Unknown configuration key requested via `config get|set|unset`.
    #[error("unknown config key '{key}' (valid keys: {valid_keys})")]
    UnknownConfigKey { key: String, valid_keys: String },

    /// Invalid value supplied for a configuration key.
    #[error("invalid value for config key '{key}': {reason}")]
    InvalidConfigValue { key: String, reason: String },

    /// Target file already exists when scaffolding without `--force`.
    #[error("target file already exists: {0} (use --force to overwrite)")]
    TargetExists(PathBuf),

    /// Invalid package or repository name.
    #[error("invalid package name '{name}': {reason}")]
    InvalidPackageName { name: String, reason: String },

    /// Repository remote is disallowed by configured `allowed_orgs` / `allowed_repos` policy.
    #[error("repository '{remote}' is not allowed: {reason}")]
    NotAllowed { remote: String, reason: String },

    /// Invalid repository alias.
    #[error("invalid repository alias '{alias}': {reason}")]
    InvalidRepoAlias { alias: String, reason: String },

    /// Invalid Git reference name (branch, tag, or commit SHA).
    #[error("invalid git ref '{git_ref}': {reason}")]
    InvalidGitRef { git_ref: String, reason: String },

    /// Invalid or empty repository remote specification.
    #[error("invalid repository remote '{remote}': {reason}")]
    InvalidRemote { remote: String, reason: String },

    /// Repository alias is already configured.
    #[error("repository alias '{alias}' already exists")]
    RepoAlreadyExists { alias: String },

    /// Repository alias was not found in configuration.
    #[error("repository alias '{alias}' not found")]
    RepoNotFound { alias: String },

    /// Configured repository has not been cloned into the local cache yet.
    #[error("repository '{alias}' is not synced locally (run `shepherd repo sync {alias}` first)")]
    RepoNotCached { alias: String },

    /// Requested package does not exist in the resolved repository (or repositories).
    #[error("package '{package}' not found in {repo}{available}")]
    PackageNotFound {
        package: String,
        repo: String,
        /// Pre-formatted suffix listing available packages (may be empty).
        available: String,
    },

    /// A bare package name matched packages in more than one configured repository.
    #[error("package '{package}' is ambiguous; specify one of: {candidates}")]
    AmbiguousPackage { package: String, candidates: String },

    /// A multi-package repository was referenced without selecting a package.
    #[error(
        "repository '{repo}' contains multiple packages; select one with '{repo}:<pkg>' (available: {available})"
    )]
    PackageRequired { repo: String, available: String },

    /// Interactive confirmation is required (capabilities or `keys.json` merge) but cannot be obtained.
    #[error("{reason}")]
    ConfirmationRequired { reason: String },

    /// User declined an interactive confirmation prompt.
    #[error("operation cancelled: {reason}")]
    Cancelled { reason: String },

    /// No local layout or mod with this name exists in Herdr home.
    #[error("no local layout or mod named '{name}' in Herdr home")]
    LocalNotFound { name: String },

    /// Requested installed package was not found in `lock.toml`.
    #[error("package '{package}' is not installed")]
    PackageNotInstalled { package: String },

    /// Package cannot be removed because other installed packages depend on it.
    #[error("cannot remove '{package}': still required by {}", dependents.join(", "))]
    StillRequired {
        package: String,
        dependents: Vec<String>,
    },

    /// No backup snapshot exists for the requested package rollback.
    #[error("no backup snapshot found for '{package}'")]
    NoBackupFound { package: String },

    /// Bare installed package name matched both a layout and a mod in `lock.toml`.
    #[error("installed package '{package}' is ambiguous; specify one of: {candidates}")]
    AmbiguousInstalledPackage { package: String, candidates: String },

    /// The herdr.dev gallery could not be downloaded or understood.
    #[error("{reason}")]
    GalleryUnavailable { reason: String },

    /// `inspect --explain` is off, not configured, or the local agent failed.
    #[error("{reason}")]
    ExplainUnavailable { reason: String },

    /// Filesystem I/O failure.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON parsing or serialization failure.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// TOML deserialization failure.
    #[error("TOML parse error: {0}")]
    TomlDe(#[from] toml::de::Error),

    /// TOML serialization failure.
    #[error("TOML serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),
}

/// Convenience result type for `shepherd`.
pub type Result<T> = std::result::Result<T, ShepherdError>;
