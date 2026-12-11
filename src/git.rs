use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde::Serialize;

use crate::allowlist::{is_local_path, parse_github_repo};
use crate::error::{Result, ShepherdError};
use crate::model::GitProtocol;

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

/// Expand a shorthand remote (`owner/repo` or `herdr.dev/{layouts,mods}/<owner>/<name>`)
/// into a Git clone URL using `github_host` and `protocol`.
///
/// Full Git URLs (`https://...`, `ssh://...`, `git@host:...`, `file://...`) and existing or
/// explicit local filesystem paths are returned intact.
pub fn expand_remote(remote: &str, github_host: &str, protocol: GitProtocol) -> String {
    let trimmed = remote.trim();
    if trimmed.is_empty() || is_local_path(trimmed) {
        return trimmed.to_string();
    }

    let host = github_host
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');

    // Expand `herdr.dev/{layouts,mods}/<owner>/<name>` (with or without scheme) to the Git host.
    if let Some(parsed) = parse_github_repo(trimmed)
        && parsed.host.as_deref() == Some("herdr.dev")
    {
        return format_git_remote(host, &parsed.owner, &parsed.repo, protocol);
    }

    // Leave full URLs (`scheme://...`) and SCP-like SSH remotes (`user@host:path`) intact.
    if trimmed.contains("://") || is_scp_ssh_remote(trimmed) {
        return trimmed.to_string();
    }

    // Expand bare `owner/repo[.git]` shorthand, preserving original case.
    let without_slash = trimmed.trim_end_matches('/');
    let mut parts = without_slash.split('/');
    if let (Some(owner), Some(repo_raw), None) = (parts.next(), parts.next(), parts.next())
        && is_valid_shorthand_segment(owner)
    {
        let repo = strip_dot_git(repo_raw);
        if is_valid_shorthand_segment(repo) {
            return format_git_remote(host, owner, repo, protocol);
        }
    }

    trimmed.to_string()
}

fn format_git_remote(host: &str, owner: &str, repo: &str, protocol: GitProtocol) -> String {
    match protocol {
        GitProtocol::Ssh => format!("git@{host}:{owner}/{repo}.git"),
        GitProtocol::Https => format!("https://{host}/{owner}/{repo}.git"),
    }
}

fn is_scp_ssh_remote(s: &str) -> bool {
    if let Some((left, right)) = s.split_once(':') {
        !left.contains('/')
            && !left.contains('\\')
            && left.contains('@')
            && !right.is_empty()
            && !(left.len() == 1 && left.as_bytes()[0].is_ascii_alphabetic())
    } else {
        false
    }
}

fn strip_dot_git(s: &str) -> &str {
    if s.len() > 4 && s[s.len() - 4..].eq_ignore_ascii_case(".git") {
        &s[..s.len() - 4]
    } else {
        s
    }
}

fn is_valid_shorthand_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Validate a repository alias (`[a-z0-9][a-z0-9-_]*`) so it can safely be used
/// as a single child directory name under the repos cache directory.
pub fn validate_repo_alias(alias: &str) -> Result<()> {
    if alias.is_empty() {
        return Err(ShepherdError::InvalidRepoAlias {
            alias: alias.to_string(),
            reason: "alias cannot be empty".to_string(),
        });
    }
    if alias.contains("..") || alias.contains('/') || alias.contains('\\') {
        return Err(ShepherdError::InvalidRepoAlias {
            alias: alias.to_string(),
            reason: "alias cannot contain path separators or '..'".to_string(),
        });
    }

    let mut chars = alias.chars();
    let Some(first) = chars.next() else {
        unreachable!("checked non-empty above");
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(ShepherdError::InvalidRepoAlias {
            alias: alias.to_string(),
            reason: "alias must start with a lowercase letter or digit".to_string(),
        });
    }

    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err(ShepherdError::InvalidRepoAlias {
            alias: alias.to_string(),
            reason: "alias may only contain lowercase letters, digits, '-' and '_'".to_string(),
        });
    }

    Ok(())
}

/// Validate a Git ref (branch name, tag, or commit SHA) and block option injection
/// (such as values starting with `-`).
pub fn validate_git_ref(git_ref: &str) -> Result<()> {
    if git_ref.is_empty() || git_ref.trim() != git_ref {
        return Err(ShepherdError::InvalidGitRef {
            git_ref: git_ref.to_string(),
            reason: "ref cannot be empty or have leading/trailing whitespace".to_string(),
        });
    }
    if git_ref.starts_with('-') {
        return Err(ShepherdError::InvalidGitRef {
            git_ref: git_ref.to_string(),
            reason: "ref cannot start with '-'".to_string(),
        });
    }
    if git_ref.chars().any(|c| c.is_whitespace() || c.is_control())
        || git_ref.contains("..")
        || git_ref.contains("@{")
        || git_ref.contains('\\')
    {
        return Err(ShepherdError::InvalidGitRef {
            git_ref: git_ref.to_string(),
            reason: "ref contains forbidden characters or sequences".to_string(),
        });
    }

    let output = GitClient::run_raw(
        None,
        &["check-ref-format", "--allow-onelevel", git_ref],
        "install git and ensure it is on PATH",
    )?;
    if !output.status.success() {
        return Err(ShepherdError::InvalidGitRef {
            git_ref: git_ref.to_string(),
            reason: "ref is not a valid git reference format".to_string(),
        });
    }

    Ok(())
}

/// Adapter boundary for `git` CLI operations (cloning, fetching, pinning refs).
#[derive(Debug, Default)]
pub struct GitClient;

impl GitClient {
    /// Compute the local cache directory for a repository alias after validating that `alias`
    /// cannot escape `cache_dir`.
    pub fn repo_dir(cache_dir: &Path, alias: &str) -> Result<PathBuf> {
        validate_repo_alias(alias)?;
        Ok(cache_dir.join(alias))
    }

    /// Initialize a new Git repository in `dir`.
    pub fn init(dir: &Path) -> Result<()> {
        Self::run_checked(Some(dir), &["init"], "install git or pass --no-git")?;
        Ok(())
    }

    /// Clone `remote_url` into `dest`, optionally checking out `git_ref` (branch, tag, or commit SHA).
    pub fn clone_repo(remote_url: &str, dest: &Path, git_ref: Option<&str>) -> Result<()> {
        if let Some(target_ref) = git_ref {
            validate_git_ref(target_ref)?;
        }

        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        let dest_str = dest.to_string_lossy();
        Self::run_checked(
            None,
            &["clone", "--", remote_url, dest_str.as_ref()],
            "install git and ensure it is on PATH",
        )?;

        if let Some(target_ref) = git_ref
            && let Err(err) = Self::checkout_ref(dest, target_ref)
        {
            let _ = fs::remove_dir_all(dest);
            return Err(err);
        }

        Ok(())
    }

    /// Fetch latest branches and tags from all remotes in `repo_dir`.
    pub fn fetch_repo(repo_dir: &Path) -> Result<()> {
        Self::run_checked(
            Some(repo_dir),
            &["fetch", "--all", "--tags", "--prune"],
            "install git and ensure it is on PATH",
        )?;
        Ok(())
    }

    /// Check out `git_ref` (branch, tag, or commit SHA) in `repo_dir`.
    ///
    /// If `refs/remotes/origin/<git_ref>` exists, updates/creates local branch `<git_ref>`
    /// to point at `origin/<git_ref>` cleanly.
    pub fn checkout_ref(repo_dir: &Path, git_ref: &str) -> Result<()> {
        validate_git_ref(git_ref)?;
        let remote_branch_ref = format!("refs/remotes/origin/{git_ref}");
        if Self::ref_exists(repo_dir, &remote_branch_ref)? {
            Self::run_checked(
                Some(repo_dir),
                &["checkout", "-B", git_ref, &remote_branch_ref],
                "install git and ensure it is on PATH",
            )?;
        } else {
            Self::run_checked(
                Some(repo_dir),
                &["checkout", git_ref],
                "install git and ensure it is on PATH",
            )?;
        }
        Ok(())
    }

    /// Fetch updates and advance `repo_dir` to `git_ref` (or the tracked remote branch),
    /// returning the updated `HEAD` commit SHA.
    pub fn sync_repo(repo_dir: &Path, git_ref: Option<&str>) -> Result<String> {
        if let Some(target_ref) = git_ref {
            validate_git_ref(target_ref)?;
        }
        Self::fetch_repo(repo_dir)?;

        if let Some(target_ref) = git_ref {
            Self::checkout_ref(repo_dir, target_ref)?;
        } else if let Some(branch) = Self::current_branch(repo_dir)? {
            let remote_ref = format!("refs/remotes/origin/{branch}");
            if Self::ref_exists(repo_dir, &remote_ref)? {
                Self::run_checked(
                    Some(repo_dir),
                    &["reset", "--hard", &remote_ref],
                    "install git and ensure it is on PATH",
                )?;
            } else if let Some(default_branch) = Self::remote_head_branch(repo_dir)? {
                let default_remote_ref = format!("refs/remotes/origin/{default_branch}");
                Self::run_checked(
                    Some(repo_dir),
                    &["checkout", "-B", &default_branch, &default_remote_ref],
                    "install git and ensure it is on PATH",
                )?;
            }
        } else if let Some(default_branch) = Self::remote_head_branch(repo_dir)? {
            let default_remote_ref = format!("refs/remotes/origin/{default_branch}");
            Self::run_checked(
                Some(repo_dir),
                &["checkout", "-B", &default_branch, &default_remote_ref],
                "install git and ensure it is on PATH",
            )?;
        }

        Self::head_sha(repo_dir)
    }

    /// Return the full commit SHA of `HEAD` in `repo_dir`.
    pub fn head_sha(repo_dir: &Path) -> Result<String> {
        let output = Self::run_checked(
            Some(repo_dir),
            &["rev-parse", "HEAD"],
            "install git and ensure it is on PATH",
        )?;
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    /// Return `true` if `commit_sha` resolves to an existing commit object in `repo_dir`.
    pub fn commit_exists(repo_dir: &Path, commit_sha: &str) -> Result<bool> {
        if validate_git_ref(commit_sha).is_err() {
            return Ok(false);
        }
        let rev = format!("{commit_sha}^{{commit}}");
        Self::ref_exists(repo_dir, &rev)
    }

    /// Return the current local branch name, or `Ok(None)` if `HEAD` is detached.
    pub fn current_branch(repo_dir: &Path) -> Result<Option<String>> {
        let output = Self::run_raw(
            Some(repo_dir),
            &["symbolic-ref", "--quiet", "--short", "HEAD"],
            "install git and ensure it is on PATH",
        )?;

        if output.status.success() {
            let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
            return Ok((!branch.is_empty()).then_some(branch));
        }

        // `git symbolic-ref --quiet` exits with status 1 when HEAD is detached (not a symbolic ref).
        if output.status.code() == Some(1) {
            return Ok(None);
        }

        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(ShepherdError::GitFailed {
            command: "git symbolic-ref --quiet --short HEAD".to_string(),
            stderr,
        })
    }

    fn ref_exists(repo_dir: &Path, full_ref: &str) -> Result<bool> {
        let output = Self::run_raw(
            Some(repo_dir),
            &["rev-parse", "--verify", "--quiet", full_ref],
            "install git and ensure it is on PATH",
        )?;
        Ok(output.status.success())
    }

    fn remote_head_branch(repo_dir: &Path) -> Result<Option<String>> {
        let output = Self::run_raw(
            Some(repo_dir),
            &[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ],
            "install git and ensure it is on PATH",
        )?;
        if !output.status.success() {
            return Ok(None);
        }
        let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok(raw.strip_prefix("origin/").map(ToString::to_string))
    }

    fn run_raw(dir: Option<&Path>, args: &[&str], missing_hint: &'static str) -> Result<Output> {
        let mut cmd = Command::new("git");
        cmd.args(args).env("GIT_TERMINAL_PROMPT", "0");
        if let Some(cwd) = dir {
            cmd.current_dir(cwd);
        }

        cmd.output().map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                ShepherdError::ToolUnavailable {
                    tool: "git",
                    hint: missing_hint,
                }
            } else {
                ShepherdError::Io(err)
            }
        })
    }

    fn run_checked(
        dir: Option<&Path>,
        args: &[&str],
        missing_hint: &'static str,
    ) -> Result<Output> {
        let output = Self::run_raw(dir, args, missing_hint)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(ShepherdError::GitFailed {
                command: format!("git {}", args.join(" ")),
                stderr,
            });
        }
        Ok(output)
    }
}

/// Adapter boundary for optional `gh` CLI operations (org discovery, PR workflows).
#[derive(Debug, Default)]
pub struct GhClient;

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    fn git_run(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn init_sample_repo() -> (TempDir, PathBuf, String) {
        let tmp = TempDir::new().expect("tempdir");
        let repo = tmp.path().join("upstream");
        fs::create_dir_all(&repo).expect("mkdir upstream");

        git_run(&repo, &["init", "-b", "main"]);
        git_run(&repo, &["config", "user.name", "Shepherd Test"]);
        git_run(&repo, &["config", "user.email", "test@example.com"]);

        fs::write(repo.join("README.md"), "# v1\n").expect("write readme");
        git_run(&repo, &["add", "."]);
        git_run(&repo, &["commit", "-m", "initial commit"]);
        git_run(&repo, &["tag", "v1.0.0"]);

        let sha1 = git_run(&repo, &["rev-parse", "HEAD"]);
        (tmp, repo, sha1)
    }

    #[test]
    fn expand_remote_expands_shorthand_and_preserves_urls_and_local_paths() {
        assert_eq!(
            expand_remote("acme/herdr-packages", "github.com", GitProtocol::Ssh),
            "git@github.com:acme/herdr-packages.git"
        );
        assert_eq!(
            expand_remote("acme/herdr-packages", "github.com", GitProtocol::Https),
            "https://github.com/acme/herdr-packages.git"
        );
        assert_eq!(
            expand_remote(
                "acme/herdr-packages.git",
                "github.acme.com",
                GitProtocol::Ssh
            ),
            "git@github.acme.com:acme/herdr-packages.git"
        );
        assert_eq!(
            expand_remote("acme/herdr-packages", "github.acme.com", GitProtocol::Https),
            "https://github.acme.com/acme/herdr-packages.git"
        );
        assert_eq!(
            expand_remote(
                "herdr.dev/mods/acme/pr-panel",
                "github.com",
                GitProtocol::Ssh
            ),
            "git@github.com:acme/pr-panel.git"
        );
        assert_eq!(
            expand_remote(
                "https://herdr.dev/layouts/acme/dev-cockpit",
                "github.acme.com",
                GitProtocol::Https
            ),
            "https://github.acme.com/acme/dev-cockpit.git"
        );

        // Full Git URLs remain intact
        assert_eq!(
            expand_remote(
                "https://github.com/acme/herdr-packages.git",
                "github.acme.com",
                GitProtocol::Ssh
            ),
            "https://github.com/acme/herdr-packages.git"
        );
        assert_eq!(
            expand_remote(
                "git@github.com:acme/herdr-packages.git",
                "github.acme.com",
                GitProtocol::Https
            ),
            "git@github.com:acme/herdr-packages.git"
        );
        assert_eq!(
            expand_remote(
                "ssh://git@github.acme.com:2222/acme/herdr.git",
                "github.com",
                GitProtocol::Https
            ),
            "ssh://git@github.acme.com:2222/acme/herdr.git"
        );
        assert_eq!(
            expand_remote("file:///tmp/my-repo", "github.com", GitProtocol::Ssh),
            "file:///tmp/my-repo"
        );

        // Existing and explicit local paths remain intact
        let tmp = TempDir::new().expect("tempdir");
        let local_str = tmp.path().to_str().expect("utf8 path");
        assert_eq!(
            expand_remote(local_str, "github.com", GitProtocol::Ssh),
            local_str
        );
        assert_eq!(
            expand_remote("./relative/local-repo", "github.com", GitProtocol::Ssh),
            "./relative/local-repo"
        );
    }

    #[test]
    fn repo_dir_joins_cache_dir_and_validates_alias() {
        let dir = GitClient::repo_dir(Path::new("/cache/repos"), "acme").expect("valid alias");
        assert_eq!(dir, PathBuf::from("/cache/repos/acme"));

        for bad in ["..", "../backups", "/tmp/evil", "a/b", "", "BadAlias"] {
            let err = GitClient::repo_dir(Path::new("/cache/repos"), bad)
                .expect_err(&format!("unsafe alias must be rejected: {bad}"));
            assert!(matches!(err, ShepherdError::InvalidRepoAlias { .. }));
        }
    }

    #[test]
    fn validate_git_ref_blocks_option_injection_and_malformed_refs() {
        for good in [
            "main",
            "release/v1.0",
            "v1.0.0-rc.1",
            "0123456",
            "0123456789abcdef0123456789abcdef01234567",
            "refs/tags/v1.0.0",
        ] {
            assert!(validate_git_ref(good).is_ok(), "expected valid ref: {good}");
        }

        for bad in [
            "", "-b", "--orphan", "--force", "--detach", "bad ref", "a..b", "main@{0}",
        ] {
            assert!(
                matches!(
                    validate_git_ref(bad),
                    Err(ShepherdError::InvalidGitRef { .. })
                ),
                "expected invalid ref to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn clone_fetch_checkout_and_sync_work_against_local_repo() {
        let (tmp, upstream, sha1) = init_sample_repo();
        let cache = tmp.path().join("cache");
        let clone_dir = GitClient::repo_dir(&cache, "sample").expect("valid alias");

        // Clone default branch
        GitClient::clone_repo(upstream.to_str().expect("utf8"), &clone_dir, None)
            .expect("clone default");
        assert_eq!(GitClient::head_sha(&clone_dir).expect("sha1"), sha1);
        assert_eq!(
            GitClient::current_branch(&clone_dir).expect("branch"),
            Some("main".to_string())
        );

        // Push a new commit and a feature branch to upstream
        fs::write(upstream.join("README.md"), "# v2\n").expect("write v2");
        git_run(&upstream, &["add", "."]);
        git_run(&upstream, &["commit", "-m", "second commit"]);
        let sha2 = git_run(&upstream, &["rev-parse", "HEAD"]);

        git_run(&upstream, &["checkout", "-b", "release"]);
        fs::write(upstream.join("README.md"), "# release\n").expect("write release");
        git_run(&upstream, &["add", "."]);
        git_run(&upstream, &["commit", "-m", "release commit"]);
        let release_sha = git_run(&upstream, &["rev-parse", "HEAD"]);
        git_run(&upstream, &["checkout", "main"]);

        // Sync default branch picks up sha2
        let synced_sha = GitClient::sync_repo(&clone_dir, None).expect("sync main");
        assert_eq!(synced_sha, sha2);
        assert_eq!(
            GitClient::current_branch(&clone_dir).expect("branch after sync"),
            Some("main".to_string())
        );

        // Sync to remote branch `release`
        let synced_release =
            GitClient::sync_repo(&clone_dir, Some("release")).expect("sync release");
        assert_eq!(synced_release, release_sha);
        assert_eq!(
            GitClient::current_branch(&clone_dir).expect("release branch"),
            Some("release".to_string())
        );

        // Checkout tag `v1.0.0` detaches HEAD at sha1
        GitClient::checkout_ref(&clone_dir, "v1.0.0").expect("checkout tag");
        assert_eq!(GitClient::head_sha(&clone_dir).expect("tag sha"), sha1);
        assert_eq!(
            GitClient::current_branch(&clone_dir).expect("detached branch"),
            None
        );

        // Option injection via leading '-' is rejected before git checkout/clone/sync runs
        assert!(matches!(
            GitClient::checkout_ref(&clone_dir, "--orphan"),
            Err(ShepherdError::InvalidGitRef { .. })
        ));
        assert!(matches!(
            GitClient::sync_repo(&clone_dir, Some("--force")),
            Err(ShepherdError::InvalidGitRef { .. })
        ));
        let inject_dir = GitClient::repo_dir(&cache, "inject-test").expect("valid alias");
        assert!(matches!(
            GitClient::clone_repo(
                upstream.to_str().expect("utf8"),
                &inject_dir,
                Some("--orphan"),
            ),
            Err(ShepherdError::InvalidGitRef { .. })
        ));
        assert!(!inject_dir.exists());

        // Clone pinned directly to commit SHA
        let pinned_dir = GitClient::repo_dir(&cache, "pinned").expect("valid alias");
        GitClient::clone_repo(upstream.to_str().expect("utf8"), &pinned_dir, Some(&sha1))
            .expect("clone pinned sha");
        assert_eq!(GitClient::head_sha(&pinned_dir).expect("pinned sha"), sha1);
        assert_eq!(
            GitClient::current_branch(&pinned_dir).expect("pinned detached"),
            None
        );

        // Cloning with an invalid ref cleans up destination directory
        let bad_dir = GitClient::repo_dir(&cache, "bad-ref").expect("valid alias");
        let err = GitClient::clone_repo(
            upstream.to_str().expect("utf8"),
            &bad_dir,
            Some("nonexistent-ref"),
        )
        .expect_err("invalid ref must fail");
        assert!(matches!(err, ShepherdError::GitFailed { .. }));
        assert!(!bad_dir.exists());

        // Direct fetch_repo succeeds on valid clone
        GitClient::fetch_repo(&clone_dir).expect("direct fetch");

        // Sync from detached HEAD without explicit ref returns to origin default branch
        let resynced = GitClient::sync_repo(&clone_dir, None).expect("sync from detached HEAD");
        assert_eq!(resynced, sha2);
        assert_eq!(
            GitClient::current_branch(&clone_dir).expect("branch restored"),
            Some("main".to_string())
        );

        // current_branch on a non-git directory returns GitFailed, not Ok(None)
        let non_git = tmp.path().join("not-a-repo");
        fs::create_dir_all(&non_git).expect("mkdir non-git");
        let branch_err = GitClient::current_branch(&non_git)
            .expect_err("non-git dir must error on current_branch");
        assert!(matches!(branch_err, ShepherdError::GitFailed { .. }));
    }
}
