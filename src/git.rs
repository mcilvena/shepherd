use std::process::Command;

use serde::Serialize;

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

/// Adapter boundary for optional `gh` CLI operations (org discovery, PR workflows).
#[derive(Debug, Default)]
pub struct GhClient;
