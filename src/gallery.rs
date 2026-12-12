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

/// One entry on the herdr.dev gallery.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct GalleryCard {
    pub name: String,
    /// `layout` or `mod`.
    pub kind: String,
    pub owner: String,
    pub stars: u64,
    pub updated: String,
    pub blurb: String,
    /// Identifier accepted by `shepherd inspect` / `install` (a herdr.dev gallery path).
    pub spec: String,
    /// GitHub source of the package, as published on the gallery.
    pub github: String,
    /// Lowercased searchable text (not serialized).
    #[serde(skip)]
    pub haystack: String,
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let needle = format!(" {name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')?;
    Some(unescape(&tag[start..start + end]))
}

/// Parse every gallery card (`<div class="card" data-...>`) out of the gallery page.
///
/// Cards missing a name, a page path or a recognised type are skipped.
pub fn parse_cards(html: &str) -> Vec<GalleryCard> {
    const OPEN: &str = "<div class=\"card\"";
    let mut cards = Vec::new();
    let mut rest = html;
    while let Some(idx) = rest.find(OPEN) {
        rest = &rest[idx..];
        let end = rest.find('>').unwrap_or(rest.len());
        let tag = &rest[..end];
        rest = &rest[end..];

        let kind = match attr(tag, "data-type").as_deref() {
            Some("layouts") => "layout",
            Some("mods") => "mod",
            _ => continue,
        };
        let (Some(name), Some(page)) = (attr(tag, "data-name"), attr(tag, "data-page")) else {
            continue;
        };
        let page = page.trim_matches('/');
        if page.is_empty() || page.contains("..") {
            continue;
        }
        let owner = attr(tag, "data-owner").unwrap_or_default();
        let blurb = attr(tag, "data-blurb").unwrap_or_default();
        cards.push(GalleryCard {
            haystack: format!(
                "{} {} {}",
                name,
                owner,
                attr(tag, "data-text").unwrap_or_default()
            )
            .to_lowercase(),
            name,
            kind: kind.to_string(),
            owner,
            stars: attr(tag, "data-stars")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            updated: attr(tag, "data-updated").unwrap_or_default(),
            blurb,
            spec: format!("herdr.dev/{page}"),
            github: attr(tag, "data-gh").unwrap_or_default(),
        });
    }
    cards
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

    #[test]
    fn parses_cards_and_unescapes() {
        let html = r#"<div class="card" role="button" data-type="layouts" data-text="the pasture sheep herdrdev" data-stars="42" data-updated="2026-12-05T17:47:57Z" data-name="Pasture &amp; Co" data-blurb="It&#39;s calm" data-owner="herdrdev" data-gh="https://github.com/herdrdev/herdr-layout-examples/tree/main/pasture" data-page="/layouts/herdrdev/pasture/"> <div>x</div>
        <div class="card" data-type="mods" data-name="Bad" data-page="/mods/a/../b/"></div>
        <div class="card" data-type="other" data-name="Skip" data-page="/x/y/"></div>
        <div class="card" data-type="mods" data-name="Tmux" data-stars="notanumber" data-page="/mods/herdrdev/tmux-prefix/">"#;
        let cards = parse_cards(html);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].name, "Pasture & Co");
        assert_eq!(cards[0].kind, "layout");
        assert_eq!(cards[0].stars, 42);
        assert_eq!(cards[0].blurb, "It's calm");
        assert_eq!(cards[0].spec, "herdr.dev/layouts/herdrdev/pasture");
        assert!(cards[0].haystack.contains("sheep"));
        assert_eq!(cards[1].kind, "mod");
        assert_eq!(cards[1].stars, 0);
        assert_eq!(cards[1].spec, "herdr.dev/mods/herdrdev/tmux-prefix");
    }
}
