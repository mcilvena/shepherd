use std::path::Path;

use crate::error::{Result, ShepherdError};
use crate::model::Config;

/// Normalized GitHub/Git repository identity (`owner/repo`) parsed from a remote string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedRepo {
    /// Hostname if explicitly present in the remote (e.g. `github.com`, `github.acme.com`, `herdr.dev`).
    pub host: Option<String>,
    /// Lowercase organization or user name.
    pub owner: String,
    /// Lowercase repository name (without trailing `.git`).
    pub repo: String,
}

impl NormalizedRepo {
    /// Canonical lowercase `owner/repo` slug.
    pub fn slug(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

/// Returns `true` if `remote` looks like a local filesystem path (or exists on disk).
pub fn is_local_path(remote: &str) -> bool {
    let trimmed = remote.trim();
    if trimmed.is_empty() {
        return false;
    }

    if trimmed.starts_with("file://")
        || trimmed.starts_with('/')
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with("~/")
        || trimmed == "~"
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('\\')
    {
        return true;
    }

    // Windows drive prefix like `C:/...` or `C:\...`
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
    {
        return true;
    }

    Path::new(trimmed).exists()
}

/// Parse and normalize a GitHub `owner/repo` from:
/// - shorthand (`owner/repo`, `owner/repo.git`)
/// - HTTPS/HTTP/SSH/Git URLs (`https://<host>/owner/repo[.git]`, `ssh://git@<host>/owner/repo[.git]`)
/// - SCP-like SSH remotes (`git@<host>:owner/repo[.git]`)
/// - Herdr showcase URLs (`herdr.dev/{layouts,mods}/<owner>/<name>`, with or without scheme)
///
/// Returns `None` for local filesystem paths or unrecognized remote formats.
pub fn parse_github_repo(remote: &str) -> Option<NormalizedRepo> {
    let trimmed = remote.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Check explicit URL schemes first (`https://`, `http://`, `ssh://`, `git://`, `file://`).
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        let scheme_lower = scheme.to_ascii_lowercase();
        if scheme_lower == "file" {
            return None;
        }
        if !matches!(scheme_lower.as_str(), "https" | "http" | "ssh" | "git") {
            return None;
        }
        return parse_host_and_path(rest);
    }

    // Check bare `herdr.dev/{layouts,mods}/<owner>/<name>`.
    if let Some(rest) = strip_prefix_ignore_ascii_case(trimmed, "herdr.dev/") {
        return parse_herdr_dev_path(rest);
    }

    // Check SCP-like SSH remote: `<user>@<host>:<owner>/<repo>[.git]`.
    if let Some((left, right)) = trimmed.split_once(':') {
        // Avoid matching Windows paths (`C:\...`, `C:/...`) or paths containing `/`.
        if !left.contains('/')
            && !left.contains('\\')
            && let Some((_, host)) = left.split_once('@')
            && !host.is_empty()
            && !is_windows_drive(left, right)
        {
            let path = right.trim_start_matches('/').trim_end_matches('/');
            let (owner, repo) = split_owner_repo(path)?;
            return Some(NormalizedRepo {
                host: Some(host.to_ascii_lowercase()),
                owner,
                repo,
            });
        }
    }

    // Local paths must not be treated as `owner/repo` shorthand.
    if is_local_path(trimmed) {
        return None;
    }

    // Bare `owner/repo[.git]` shorthand.
    let (owner, repo) = split_owner_repo(trimmed.trim_end_matches('/'))?;
    Some(NormalizedRepo {
        host: None,
        owner,
        repo,
    })
}

/// Normalize a remote into a canonical lowercase `owner/repo` string, if recognizable.
pub fn normalize_repo_slug(remote: &str) -> Option<String> {
    parse_github_repo(remote).map(|r| r.slug())
}

/// Enforce effective `Config.allowed_orgs` and `Config.allowed_repos` policies against `remote`.
///
/// Rules:
/// - When both allowlists are empty, all remotes (including local paths) are permitted.
/// - When either allowlist is non-empty, local paths and unrecognized remotes are rejected.
/// - When either allowlist is non-empty, explicit hostnames must match
///   `config.effective_github_host()` (case-insensitive, port stripped) or `herdr.dev`;
///   shorthand `owner/repo` remotes (no host) are allowed because they expand to the
///   configured GitHub host.
/// - When `allowed_orgs` is non-empty, the normalized owner must match an entry (case-insensitive).
/// - When `allowed_repos` is non-empty, the normalized `owner/repo` must match an entry (case-insensitive).
pub fn check_remote_allowed(remote: &str, config: &Config) -> Result<()> {
    if config.allowed_orgs.is_empty() && config.allowed_repos.is_empty() {
        return Ok(());
    }

    let trimmed = remote.trim();
    let Some(parsed) = parse_github_repo(trimmed) else {
        let reason = if is_local_path(trimmed) {
            "local filesystem paths are not permitted while allowed_orgs or allowed_repos is configured".to_string()
        } else {
            "unable to determine GitHub owner/repo while allowed_orgs or allowed_repos is configured".to_string()
        };
        return Err(ShepherdError::NotAllowed {
            remote: trimmed.to_string(),
            reason,
        });
    };

    if let Some(ref host) = parsed.host {
        let expected_host = normalize_host(config.effective_github_host());
        if !host.eq_ignore_ascii_case("herdr.dev") && !host.eq_ignore_ascii_case(&expected_host) {
            return Err(ShepherdError::NotAllowed {
                remote: trimmed.to_string(),
                reason: format!(
                    "host '{host}' is not allowed (expected '{expected_host}' or 'herdr.dev')"
                ),
            });
        }
    }

    if !config.allowed_orgs.is_empty() {
        let org_allowed = config
            .allowed_orgs
            .iter()
            .any(|org| org.trim().eq_ignore_ascii_case(&parsed.owner));
        if !org_allowed {
            return Err(ShepherdError::NotAllowed {
                remote: trimmed.to_string(),
                reason: format!(
                    "organization '{}' is not in allowed_orgs ({})",
                    parsed.owner,
                    config.allowed_orgs.join(", ")
                ),
            });
        }
    }

    if !config.allowed_repos.is_empty() {
        let slug = parsed.slug();
        let repo_allowed = config.allowed_repos.iter().any(|allowed| {
            if let Some(normalized_allowed) = normalize_repo_slug(allowed) {
                normalized_allowed == slug
            } else {
                allowed.trim().eq_ignore_ascii_case(&slug)
            }
        });
        if !repo_allowed {
            return Err(ShepherdError::NotAllowed {
                remote: trimmed.to_string(),
                reason: format!(
                    "repository '{slug}' is not in allowed_repos ({})",
                    config.allowed_repos.join(", ")
                ),
            });
        }
    }

    Ok(())
}

fn parse_host_and_path(rest: &str) -> Option<NormalizedRepo> {
    let (authority, path) = rest.split_once('/')?;
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, after_at)| after_at);
    let host = host_port
        .split_once(':')
        .map_or(host_port, |(h, _)| h)
        .trim();

    if host.is_empty() {
        return None;
    }

    if host.eq_ignore_ascii_case("herdr.dev") {
        return parse_herdr_dev_path(path);
    }

    let clean_path = path.trim_matches('/');
    let (owner, repo) = split_owner_repo(clean_path)?;
    Some(NormalizedRepo {
        host: Some(host.to_ascii_lowercase()),
        owner,
        repo,
    })
}

fn parse_herdr_dev_path(path: &str) -> Option<NormalizedRepo> {
    let segments: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segments.len() != 3 {
        return None;
    }

    let kind = segments[0];
    if !kind.eq_ignore_ascii_case("layouts") && !kind.eq_ignore_ascii_case("mods") {
        return None;
    }

    let owner = validate_segment(segments[1])?;
    let (repo_raw, _) = split_gallery_slug(strip_dot_git(segments[2]));
    let repo = validate_segment(repo_raw)?;

    Some(NormalizedRepo {
        host: Some("herdr.dev".to_string()),
        owner: owner.to_ascii_lowercase(),
        repo: repo.to_ascii_lowercase(),
    })
}

/// Split a herdr.dev gallery slug into `(repo, package)`.
///
/// Collection repositories are published as `<repo>--<package>`
/// (e.g. `herdr-layouts--orrery` is the `orrery` package in `herdr-layouts`).
fn split_gallery_slug(slug: &str) -> (&str, Option<&str>) {
    match slug.split_once("--") {
        Some((repo, pkg)) if !repo.is_empty() && !pkg.is_empty() => (repo, Some(pkg)),
        _ => (slug, None),
    }
}

/// Whether `remote` is a herdr.dev gallery reference (`herdr.dev/{layouts,mods}/<owner>/<slug>`).
pub fn is_herdr_dev_remote(remote: &str) -> bool {
    parse_github_repo(remote).is_some_and(|r| r.host.as_deref() == Some("herdr.dev"))
}

/// The package selector encoded in a gallery slug (`<repo>--<package>`), if any.
/// For a gallery slug like `skillshare--herdr--skillshare`, the folder path inside the repository
/// when the package is nested (`herdr/skillshare`). `None` for ordinary slugs.
///
/// The gallery joins path segments with `--`, so this is a guess that callers must confirm
/// against the checkout.
pub fn herdr_dev_nested_subpath(remote: &str) -> Option<String> {
    let hint = herdr_dev_package_hint(remote)?;
    hint.contains("--").then(|| hint.replace("--", "/"))
}

pub fn herdr_dev_package_hint(remote: &str) -> Option<String> {
    let trimmed = remote.trim();
    let rest = trimmed
        .split_once("://")
        .map_or(trimmed, |(_, after)| after);
    let path = strip_prefix_ignore_ascii_case(rest, "herdr.dev/")?;
    let segments: Vec<&str> = path.trim_matches('/').split('/').collect();
    if segments.len() != 3 {
        return None;
    }
    split_gallery_slug(strip_dot_git(segments[2]))
        .1
        .map(str::to_string)
}

fn split_owner_repo(path: &str) -> Option<(String, String)> {
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() != 2 {
        return None;
    }
    let owner = validate_segment(segments[0])?;
    let repo_raw = strip_dot_git(segments[1]);
    let repo = validate_segment(repo_raw)?;
    Some((owner.to_ascii_lowercase(), repo.to_ascii_lowercase()))
}

fn strip_dot_git(s: &str) -> &str {
    if s.len() > 4 && s[s.len() - 4..].eq_ignore_ascii_case(".git") {
        &s[..s.len() - 4]
    } else {
        s
    }
}

fn validate_segment(seg: &str) -> Option<&str> {
    if seg.is_empty() || seg == "." || seg == ".." {
        return None;
    }
    if seg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        Some(seg)
    } else {
        None
    }
}

fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = trimmed.split_once("://").map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split_once('/')
        .map_or(without_scheme, |(auth, _)| auth);
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, after_at)| after_at);
    let host = host_port
        .split_once(':')
        .map_or(host_port, |(h, _)| h)
        .trim();
    host.to_ascii_lowercase()
}

fn is_windows_drive(left: &str, right: &str) -> bool {
    left.len() == 1
        && left.as_bytes()[0].is_ascii_alphabetic()
        && (right.starts_with('/') || right.starts_with('\\'))
}

#[cfg(test)]
mod tests {
    #[test]
    fn gallery_slug_with_double_dash_selects_package_in_repo() {
        let r = parse_github_repo("herdr.dev/layouts/isaacin42/herdr-layouts--orrery").unwrap();
        assert_eq!(
            (r.owner.as_str(), r.repo.as_str()),
            ("isaacin42", "herdr-layouts")
        );
        assert_eq!(
            herdr_dev_package_hint("https://herdr.dev/layouts/isaacin42/herdr-layouts--orrery/"),
            Some("orrery".to_string())
        );
        assert_eq!(herdr_dev_package_hint("herdr.dev/mods/acme/pr-panel"), None);
        assert!(is_herdr_dev_remote("herdr.dev/mods/acme/pr-panel"));
        assert!(!is_herdr_dev_remote("acme/pr-panel"));
    }

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn parses_shorthand_https_ssh_and_herdr_dev_remotes() {
        assert_eq!(
            parse_github_repo("acme/herdr-packages"),
            Some(NormalizedRepo {
                host: None,
                owner: "acme".to_string(),
                repo: "herdr-packages".to_string(),
            })
        );
        assert_eq!(
            parse_github_repo("Acme/Herdr-Packages.git"),
            Some(NormalizedRepo {
                host: None,
                owner: "acme".to_string(),
                repo: "herdr-packages".to_string(),
            })
        );
        assert_eq!(
            parse_github_repo("https://github.com/acme/herdr-packages.git"),
            Some(NormalizedRepo {
                host: Some("github.com".to_string()),
                owner: "acme".to_string(),
                repo: "herdr-packages".to_string(),
            })
        );
        assert_eq!(
            parse_github_repo("https://github.acme.com/Acme/Team-Herdr/"),
            Some(NormalizedRepo {
                host: Some("github.acme.com".to_string()),
                owner: "acme".to_string(),
                repo: "team-herdr".to_string(),
            })
        );
        assert_eq!(
            parse_github_repo("git@github.com:acme/herdr-packages.git"),
            Some(NormalizedRepo {
                host: Some("github.com".to_string()),
                owner: "acme".to_string(),
                repo: "herdr-packages".to_string(),
            })
        );
        assert_eq!(
            parse_github_repo("git@github.acme.com:acme/herdr-packages"),
            Some(NormalizedRepo {
                host: Some("github.acme.com".to_string()),
                owner: "acme".to_string(),
                repo: "herdr-packages".to_string(),
            })
        );
        assert_eq!(
            parse_github_repo("ssh://git@github.acme.com:2222/acme/herdr-packages.git"),
            Some(NormalizedRepo {
                host: Some("github.acme.com".to_string()),
                owner: "acme".to_string(),
                repo: "herdr-packages".to_string(),
            })
        );
        assert_eq!(
            parse_github_repo("herdr.dev/layouts/acme/dev-cockpit"),
            Some(NormalizedRepo {
                host: Some("herdr.dev".to_string()),
                owner: "acme".to_string(),
                repo: "dev-cockpit".to_string(),
            })
        );
        assert_eq!(
            parse_github_repo("https://herdr.dev/mods/Acme/PR-Sidebar/"),
            Some(NormalizedRepo {
                host: Some("herdr.dev".to_string()),
                owner: "acme".to_string(),
                repo: "pr-sidebar".to_string(),
            })
        );
    }

    #[test]
    fn rejects_local_paths_and_malformed_remotes_from_github_parser() {
        let dir = TempDir::new().expect("tempdir");
        let existing_path = dir.path().to_str().expect("utf8 path");

        assert_eq!(parse_github_repo(existing_path), None);
        assert_eq!(parse_github_repo("/tmp/nonexistent-repo"), None);
        assert_eq!(parse_github_repo("./local/repo"), None);
        assert_eq!(parse_github_repo("../parent/repo"), None);
        assert_eq!(parse_github_repo("file:///tmp/repo"), None);
        assert_eq!(parse_github_repo("C:\\Users\\alice\\repo"), None);
        assert_eq!(parse_github_repo("herdr.dev/unknown/acme/foo"), None);
        assert_eq!(parse_github_repo("only-one-segment"), None);
        assert_eq!(parse_github_repo("a/b/c"), None);
        assert_eq!(parse_github_repo("owner/.."), None);
        assert_eq!(parse_github_repo(""), None);
    }

    #[test]
    fn empty_allowlists_permit_remote_and_local_paths() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = Config::default();

        assert!(check_remote_allowed("acme/herdr-packages", &cfg).is_ok());
        assert!(check_remote_allowed("https://github.com/other/repo.git", &cfg).is_ok());
        assert!(check_remote_allowed(dir.path().to_str().expect("utf8 path"), &cfg).is_ok());
        assert!(check_remote_allowed("/tmp/some-local-repo", &cfg).is_ok());
    }

    #[test]
    fn allowed_orgs_enforces_org_and_rejects_local_paths() {
        let dir = TempDir::new().expect("tempdir");
        let cfg = Config {
            allowed_orgs: vec!["acme".to_string(), "acme-eng".to_string()],
            ..Config::default()
        };

        assert!(check_remote_allowed("acme/herdr-packages", &cfg).is_ok());
        assert!(check_remote_allowed("ACME-ENG/Tools", &cfg).is_ok());
        assert!(check_remote_allowed("git@github.com:acme/layouts.git", &cfg).is_ok());
        assert!(check_remote_allowed("https://github.com/acme/layouts.git", &cfg).is_ok());
        assert!(check_remote_allowed("herdr.dev/mods/acme/pr-panel", &cfg).is_ok());

        let err = check_remote_allowed("untrusted/herdr-packages", &cfg)
            .expect_err("disallowed org should fail");
        assert!(matches!(err, ShepherdError::NotAllowed { .. }));
        assert!(err.to_string().contains("allowed_orgs"));

        let local_err = check_remote_allowed(dir.path().to_str().expect("utf8 path"), &cfg)
            .expect_err("local path must be rejected when allowlist is active");
        assert!(matches!(local_err, ShepherdError::NotAllowed { .. }));
        assert!(local_err.to_string().contains("local filesystem paths"));
    }

    #[test]
    fn allowlist_blocks_untrusted_hosts_and_respects_github_host() {
        let default_host_cfg = Config {
            allowed_orgs: vec!["acme".to_string()],
            ..Config::default()
        };

        // Untrusted hosts must be rejected even when owner matches allowed_orgs
        for bypass in [
            "https://evil.example/acme/x",
            "git@evil.example:acme/x",
            "https://github.com@evil.example/acme/x",
            "ssh://git@evil.example:2222/acme/x.git",
            "git@github.acme.com:acme/layouts.git",
        ] {
            let err = check_remote_allowed(bypass, &default_host_cfg)
                .expect_err(&format!("untrusted host must be rejected: {bypass}"));
            assert!(matches!(err, ShepherdError::NotAllowed { .. }));
            assert!(err.to_string().contains("host"));
        }

        // Configured GHES host is permitted (case-insensitive, port stripped), while github.com is rejected
        let ghes_cfg = Config {
            github_host: Some("GitHub.Acme.com:8443".to_string()),
            allowed_orgs: vec!["acme".to_string()],
            ..Config::default()
        };
        assert!(check_remote_allowed("acme/layouts", &ghes_cfg).is_ok());
        assert!(check_remote_allowed("herdr.dev/mods/acme/panel", &ghes_cfg).is_ok());
        assert!(
            check_remote_allowed("https://github.acme.com/acme/layouts.git", &ghes_cfg).is_ok()
        );
        assert!(check_remote_allowed("git@github.acme.com:acme/layouts.git", &ghes_cfg).is_ok());
        assert!(matches!(
            check_remote_allowed("https://github.com/acme/layouts.git", &ghes_cfg),
            Err(ShepherdError::NotAllowed { .. })
        ));
        assert!(matches!(
            check_remote_allowed("https://github.acme.com@evil.example/acme/x", &ghes_cfg),
            Err(ShepherdError::NotAllowed { .. })
        ));
    }

    #[test]
    fn allowed_repos_enforces_exact_repo_across_url_forms() {
        let cfg = Config {
            allowed_repos: vec!["Acme/Herdr-Packages".to_string()],
            ..Config::default()
        };

        assert!(check_remote_allowed("acme/herdr-packages", &cfg).is_ok());
        assert!(check_remote_allowed("https://github.com/acme/herdr-packages.git", &cfg).is_ok());
        assert!(check_remote_allowed("git@github.com:acme/herdr-packages.git", &cfg).is_ok());
        assert!(check_remote_allowed("herdr.dev/layouts/acme/herdr-packages", &cfg).is_ok());

        let err = check_remote_allowed("acme/other-repo", &cfg)
            .expect_err("disallowed repo in same org should fail");
        assert!(matches!(err, ShepherdError::NotAllowed { .. }));
        assert!(err.to_string().contains("allowed_repos"));

        let local_err = check_remote_allowed("/tmp/herdr-packages", &cfg)
            .expect_err("local path must be rejected when allowed_repos is active");
        assert!(matches!(local_err, ShepherdError::NotAllowed { .. }));
    }

    #[test]
    fn combined_allowed_orgs_and_allowed_repos_require_both() {
        let cfg = Config {
            allowed_orgs: vec!["acme".to_string()],
            allowed_repos: vec!["acme/approved".to_string(), "evil/sneaky".to_string()],
            ..Config::default()
        };

        assert!(check_remote_allowed("acme/approved", &cfg).is_ok());
        assert!(matches!(
            check_remote_allowed("acme/unapproved", &cfg),
            Err(ShepherdError::NotAllowed { .. })
        ));
        // Even if listed in allowed_repos, an org outside allowed_orgs cannot bypass org policy
        assert!(matches!(
            check_remote_allowed("evil/sneaky", &cfg),
            Err(ShepherdError::NotAllowed { .. })
        ));
    }
    #[test]
    fn nested_subpath_comes_from_extra_double_dash_segments() {
        assert_eq!(
            herdr_dev_nested_subpath("herdr.dev/layouts/runkids/skillshare--herdr--skillshare"),
            Some("herdr/skillshare".to_string())
        );
        assert_eq!(
            herdr_dev_nested_subpath(
                "herdr.dev/mods/stefanoginella/herdr-powertools--packages--file-explorer"
            ),
            Some("packages/file-explorer".to_string())
        );
        assert_eq!(
            herdr_dev_nested_subpath("herdr.dev/mods/kryptamine/herdr-auto-title--mod"),
            None
        );
        assert_eq!(
            herdr_dev_nested_subpath("herdr.dev/layouts/herdrdev/pasture"),
            None
        );
    }
}
