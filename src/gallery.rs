//! Resolve `herdr.dev` gallery pages to their backing GitHub source.
//!
//! Most gallery slugs encode the repository (`<repo>` or `<repo>--<package>`), which
//! [`crate::allowlist`] handles offline. A few entries (for example
//! `herdr.dev/layouts/herdrdev/pasture`) use the package name as the slug instead; for
//! those the gallery page's "View on GitHub" link is the only record of the real source.

use std::process::Command;

/// Where a gallery entry actually lives on GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GallerySource {
    pub owner: String,
    pub repo: String,
    /// Package folder inside the repository (last path segment of the `tree/` link).
    pub package: Option<String>,
    /// Full folder path inside the repository (`herdr/skillshare`), when there is one.
    pub subpath: Option<String>,
}

/// Extract the first `https://github.com/<owner>/<repo>/tree/<ref>[/<subpath>]` link.
pub fn extract_source(html: &str) -> Option<GallerySource> {
    const PREFIX: &str = "https://github.com/";
    let mut rest = html;
    while let Some(idx) = rest.find(PREFIX) {
        rest = &rest[idx + PREFIX.len()..];
        let end = rest
            .find(['"', '\'', '<', '>', ' ', '\n', '#', '?'])
            .unwrap_or(rest.len());
        let parts: Vec<&str> = rest[..end].split('/').collect();
        if parts.len() >= 4 && parts[2] == "tree" && !parts[0].is_empty() && !parts[1].is_empty() {
            let segments: Vec<&str> = parts[4..]
                .iter()
                .copied()
                .filter(|s| !s.is_empty())
                .collect();
            let package = segments.last().map(|s| (*s).to_string());
            let subpath = (!segments.is_empty()).then(|| segments.join("/"));
            return Some(GallerySource {
                owner: parts[0].to_string(),
                repo: parts[1].to_string(),
                package,
                subpath,
            });
        }
    }
    None
}

/// Fetch a gallery page with `curl` and extract its GitHub source.
///
/// Returns `None` when `curl` is missing, the request fails, or the page has no source link.
pub fn lookup(url: &str) -> Option<GallerySource> {
    let url = if url.contains("://") {
        url.to_string()
    } else {
        format!("https://{url}")
    };
    let output = Command::new("curl")
        .args(["-fsSL", "--max-time", "15", "--proto", "=https", "--", &url])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    extract_source(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_tree_link_with_package() {
        let html = r#"<a href="https://github.com/herdrdev">x</a>
            <a href="https://github.com/herdrdev/herdr-layout-examples/tree/main/pasture">View</a>"#;
        assert_eq!(
            extract_source(html),
            Some(GallerySource {
                owner: "herdrdev".into(),
                repo: "herdr-layout-examples".into(),
                package: Some("pasture".into()),
                subpath: Some("pasture".into()),
            })
        );
    }

    #[test]
    fn extracts_root_package_repo() {
        let html = r#"href="https://github.com/o/r/tree/main""#;
        let src = extract_source(html).unwrap();
        assert_eq!(
            (src.owner.as_str(), src.repo.as_str(), src.package),
            ("o", "r", None)
        );
    }

    #[test]
    fn ignores_pages_without_source_link() {
        assert_eq!(
            extract_source(r#"<a href="https://github.com/herdrdev/herdr">"#),
            None
        );
    }
}
