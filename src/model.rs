use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Result, ShepherdError};

fn default_schema_version() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

/// Kind of Herdr package managed by Shepherd.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageKind {
    Layout,
    Mod,
}

impl fmt::Display for PackageKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout => write!(f, "layout"),
            Self::Mod => write!(f, "mod"),
        }
    }
}

/// Git transport protocol used when expanding `owner/repo` shorthand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitProtocol {
    Ssh,
    Https,
}

impl fmt::Display for GitProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ssh => write!(f, "ssh"),
            Self::Https => write!(f, "https"),
        }
    }
}

impl FromStr for GitProtocol {
    type Err = ShepherdError;

    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "ssh" => Ok(Self::Ssh),
            "https" => Ok(Self::Https),
            other => Err(ShepherdError::InvalidConfigValue {
                key: "git_protocol".to_string(),
                reason: format!("expected 'ssh' or 'https', got '{other}'"),
            }),
        }
    }
}

/// Configured GitHub or Git repository source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSource {
    pub alias: String,
    pub remote: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_ref: Option<String>,
}

/// Top-level `config.toml` persisted by Shepherd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    /// Default repository used when no repo qualifier is specified (alias or `owner/repo` / Git URL).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_repo: Option<String>,
    /// GitHub hostname (defaults to `github.com`; override for GitHub Enterprise Server).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_host: Option<String>,
    /// Preferred Git transport protocol (`ssh` or `https`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_protocol: Option<GitProtocol>,
    /// Optional org allowlist; when non-empty, only repos from these orgs are permitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_orgs: Vec<String>,
    /// Optional repo allowlist (`owner/repo`); when non-empty, only these repos are permitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_repos: Vec<String>,
    /// Opt-in: a local agent command used by `inspect --explain` (e.g. `claude -p --tools ""`).
    /// Whitespace-separated, run without a shell. `{prompt}` in an argument is replaced by the
    /// prompt; otherwise the prompt is written to the command's stdin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explain_command: Option<String>,
    /// Policy switch for administrators: `false` in the managed system file turns `--explain`
    /// off, whatever the user configures. Unset means allowed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explain_allowed: Option<bool>,
    #[serde(default)]
    pub repos: Vec<RepoSource>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: default_schema_version(),
            default_repo: None,
            github_host: None,
            git_protocol: None,
            allowed_orgs: Vec::new(),
            allowed_repos: Vec::new(),
            explain_command: None,
            explain_allowed: None,
            repos: Vec::new(),
        }
    }
}

impl Config {
    /// Effective GitHub host (`github.com` when unset).
    pub fn effective_github_host(&self) -> &str {
        self.github_host.as_deref().unwrap_or("github.com")
    }

    /// Effective Git transport protocol (`ssh` when unset).
    pub fn effective_git_protocol(&self) -> GitProtocol {
        self.git_protocol.unwrap_or(GitProtocol::Ssh)
    }
}

/// A layout or mod discovered inside a convention-based Herdr repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredPackage {
    pub name: String,
    pub kind: PackageKind,
    pub repo_rel_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_file: Option<PathBuf>,
    #[serde(default)]
    pub mod_dirs: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_file: Option<PathBuf>,
}

/// Potentially privileged capability detected during static audit of a mod.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    Exec,
    HerdrCore,
    NetworkFetch,
    Filesystem,
    HelperScript,
}

/// Individual capability finding reported by `inspect` or pre-install audit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityFinding {
    pub kind: CapabilityKind,
    pub file: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub detail: String,
    /// The call as written in the source, arguments included (`exec("git", ["status"])`), when it
    /// can be read statically. Untrusted text from the package: sanitised and length-capped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// Tracked file and its SHA-256 digest for local drift detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedFile {
    pub relative_path: PathBuf,
    pub sha256: String,
}

/// Keybinding entry merged into Herdr's `keys.json` for a managed package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedKeyBinding {
    pub section: String,
    pub key: String,
    pub action: String,
}

/// Lockfile record for an installed layout or mod.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledRecord {
    pub name: String,
    pub installed_as: String,
    pub kind: PackageKind,
    pub repo_alias: String,
    pub repo_rel_path: PathBuf,
    pub commit_sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracked_ref: Option<String>,
    #[serde(default = "default_true")]
    pub explicit: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audited_capabilities: Vec<CapabilityKind>,
    #[serde(default)]
    pub files: Vec<ManagedFile>,
    #[serde(default)]
    pub key_bindings: Vec<ManagedKeyBinding>,
}

/// Lockfile (`lock.toml`) tracking all Shepherd-managed assets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lockfile {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    #[serde(default)]
    pub installed: Vec<InstalledRecord>,
}

impl Default for Lockfile {
    fn default() -> Self {
        Self {
            version: default_schema_version(),
            installed: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_toml_round_trip() {
        let cfg = Config {
            version: 1,
            default_repo: Some("acme/herdr-packages".to_string()),
            github_host: Some("github.acme.com".to_string()),
            git_protocol: Some(GitProtocol::Https),
            allowed_orgs: vec!["acme".to_string()],
            allowed_repos: vec!["acme/herdr-packages".to_string()],
            repos: vec![RepoSource {
                alias: "acme-herdr".to_string(),
                remote: "acme/herdr-packages".to_string(),
                default_ref: Some("main".to_string()),
            }],
            explain_command: None,
            explain_allowed: None,
        };

        let encoded = toml::to_string_pretty(&cfg).expect("serialize config");
        let decoded: Config = toml::from_str(&encoded).expect("deserialize config");
        assert_eq!(decoded, cfg);
        assert_eq!(decoded.effective_github_host(), "github.acme.com");
        assert_eq!(decoded.effective_git_protocol(), GitProtocol::Https);
    }

    #[test]
    fn lockfile_toml_round_trip() {
        let lock = Lockfile {
            version: 1,
            installed: vec![InstalledRecord {
                name: "pr-sidebar".to_string(),
                installed_as: "pr-sidebar".to_string(),
                kind: PackageKind::Mod,
                repo_alias: "acme-herdr".to_string(),
                repo_rel_path: PathBuf::from("mods/pr-sidebar"),
                commit_sha: "0123456789abcdef".to_string(),
                tracked_ref: Some("main".to_string()),
                explicit: true,
                dependencies: vec!["shared-icons".to_string()],
                audited_capabilities: vec![CapabilityKind::Exec, CapabilityKind::NetworkFetch],
                files: vec![ManagedFile {
                    relative_path: PathBuf::from("mods/pr-sidebar/main.js"),
                    sha256: "e3b0c44298fc1c149afbf4c8996fb924".to_string(),
                }],
                key_bindings: vec![ManagedKeyBinding {
                    section: "global".to_string(),
                    key: "ctrl-shift-p".to_string(),
                    action: "pr-sidebar.toggle".to_string(),
                }],
            }],
        };

        let encoded = toml::to_string_pretty(&lock).expect("serialize lockfile");
        let decoded: Lockfile = toml::from_str(&encoded).expect("deserialize lockfile");
        assert_eq!(decoded, lock);
    }
}
