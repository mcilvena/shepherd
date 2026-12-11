use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use serde::Serialize;

use crate::error::{Result, ShepherdError};

/// Availability and version string of an external CLI dependency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolStatus {
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// Probe an external binary by running `<program> --version`.
pub fn probe_tool(program: &str) -> ToolStatus {
    match Command::new(program).arg("--version").output() {
        Ok(output) if output.status.success() => {
            let stdout = String::from_utf8_lossy(&output.stdout);
            let first_line = stdout.lines().next().map(|s| s.trim().to_string());
            ToolStatus {
                available: true,
                version: first_line.filter(|s| !s.is_empty()),
            }
        }
        _ => ToolStatus {
            available: false,
            version: None,
        },
    }
}

/// Adapter boundary for `git` CLI operations (cloning, fetching, pinning refs).
#[derive(Debug, Default)]
pub struct GitClient;

impl GitClient {
    /// Initialize a new Git repository in `dir`.
    pub fn init(dir: &Path) -> Result<()> {
        let output = Command::new("git")
            .arg("init")
            .current_dir(dir)
            .output()
            .map_err(|err| {
                if err.kind() == ErrorKind::NotFound {
                    ShepherdError::ToolUnavailable {
                        tool: "git",
                        hint: "install git or pass --no-git",
                    }
                } else {
                    ShepherdError::Io(err)
                }
            })?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(ShepherdError::GitFailed {
                command: "git init".to_string(),
                stderr,
            });
        }

        Ok(())
    }
}

/// Adapter boundary for optional `gh` CLI operations (org discovery, PR workflows).
#[derive(Debug, Default)]
pub struct GhClient;
