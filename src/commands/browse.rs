//! `shepherd browse`: search the herdr.dev gallery from the terminal (or the Shepherd panel).
//!
//! The gallery has no JSON API, so the page is fetched with `curl`, cached for an hour next to
//! Shepherd's repository cache, and its cards are parsed with [`crate::gallery::parse_cards`].

use crate::style;
use anstream::println;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime};

use clap::ValueEnum;
use serde::Serialize;

use crate::allowlist;
use crate::config;
use crate::error::{Result, ShepherdError};
use crate::gallery::{self, GalleryCard};
use crate::model::Config;
use crate::paths::AppPaths;

const GALLERY_URL: &str = "https://herdr.dev/gallery/";
const CACHE_TTL: Duration = Duration::from_secs(60 * 60);

/// Which kind of gallery entry to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BrowseKind {
    Layout,
    Mod,
}

/// Result ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BrowseSort {
    Stars,
    Updated,
}

#[derive(Debug, Serialize)]
pub struct BrowseReport {
    pub query: String,
    pub total_matches: usize,
    /// Entries left out because the managed allowlist would refuse to install them.
    pub hidden_by_policy: usize,
    pub results: Vec<GalleryCard>,
}

/// Drop gallery entries whose GitHub source the allowlist policy would refuse.
///
/// Returns the allowed cards and how many were hidden. A card with no readable GitHub source is
/// kept only when no policy is active (it could not be checked).
pub fn apply_policy(cards: Vec<GalleryCard>, cfg: &Config) -> (Vec<GalleryCard>, usize) {
    if cfg.allowed_orgs.is_empty() && cfg.allowed_repos.is_empty() {
        return (cards, 0);
    }
    let before = cards.len();
    let kept: Vec<GalleryCard> = cards
        .into_iter()
        .filter(|c| {
            gallery::extract_source(&c.github).is_some_and(|src| {
                allowlist::check_remote_allowed(&format!("{}/{}", src.owner, src.repo), cfg).is_ok()
            })
        })
        .collect();
    let hidden = before - kept.len();
    (kept, hidden)
}

fn cache_file(paths: &AppPaths) -> PathBuf {
    paths
        .cache_dir
        .parent()
        .map_or_else(|| paths.cache_dir.clone(), PathBuf::from)
        .join("gallery.html")
}

fn is_fresh(path: &PathBuf) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age < CACHE_TTL)
}

fn download(dest: &PathBuf) -> bool {
    if let Some(dir) = dest.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let tmp = dest.with_extension("html.part");
    let ok = Command::new("curl")
        .args(["-fsSL", "--max-time", "45", "--proto", "=https", "-o"])
        .arg(&tmp)
        .args(["--", GALLERY_URL])
        .status()
        .is_ok_and(|s| s.success());
    if ok && fs::rename(&tmp, dest).is_ok() {
        true
    } else {
        let _ = fs::remove_file(&tmp);
        false
    }
}

fn load_gallery(paths: &AppPaths, refresh: bool) -> Result<Vec<GalleryCard>> {
    let file = cache_file(paths);
    if refresh || !is_fresh(&file) {
        // A failed refresh falls back to a stale cache when there is one.
        let fetched = download(&file);
        if !fetched && !file.is_file() {
            return Err(ShepherdError::GalleryUnavailable {
                reason: format!(
                    "could not download the herdr.dev gallery ({GALLERY_URL}); check your connection and that `curl` is installed"
                ),
            });
        }
    }
    let html = fs::read_to_string(&file)?;
    let cards = gallery::parse_cards(&html);
    if cards.is_empty() {
        return Err(ShepherdError::GalleryUnavailable {
            reason: "the herdr.dev gallery page had no recognisable entries (its layout may have changed)"
                .to_string(),
        });
    }
    Ok(cards)
}

/// Filter, sort and truncate gallery cards.
pub fn select(
    mut cards: Vec<GalleryCard>,
    query: &str,
    kind: Option<BrowseKind>,
    sort: BrowseSort,
    limit: usize,
) -> BrowseReport {
    let terms: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    cards.retain(|c| {
        let kind_ok = match kind {
            Some(BrowseKind::Layout) => c.kind == "layout",
            Some(BrowseKind::Mod) => c.kind == "mod",
            None => true,
        };
        kind_ok && terms.iter().all(|t| c.haystack.contains(t))
    });
    match sort {
        BrowseSort::Stars => cards.sort_by(|a, b| b.stars.cmp(&a.stars).then(a.name.cmp(&b.name))),
        BrowseSort::Updated => {
            cards.sort_by(|a, b| b.updated.cmp(&a.updated).then(a.name.cmp(&b.name)));
        }
    }
    let total_matches = cards.len();
    cards.truncate(limit);
    BrowseReport {
        query: query.to_string(),
        total_matches,
        hidden_by_policy: 0,
        results: cards,
    }
}

pub fn run(
    paths: &AppPaths,
    query: Option<&str>,
    kind: Option<BrowseKind>,
    sort: BrowseSort,
    limit: usize,
    refresh: bool,
    json: bool,
) -> Result<()> {
    let cards = load_gallery(paths, refresh)?;
    let cfg = config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;
    let (cards, hidden) = apply_policy(cards, &cfg);
    let mut report = select(cards, query.unwrap_or(""), kind, sort, limit);
    report.hidden_by_policy = hidden;

    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if report.results.is_empty() {
        println!("No gallery entries match.");
        return Ok(());
    }
    for c in &report.results {
        println!(
            "{} {} {} {}",
            style::name(&c.name),
            style::magenta(format!("[{}]", c.kind)),
            style::yellow(format!("★ {}", c.stars)),
            style::dim(format!("by {}", c.owner)),
        );
        if !c.blurb.is_empty() {
            let blurb: String = c.blurb.chars().take(110).collect();
            println!("  {blurb}");
        }
        println!("  {} {}", style::dim("inspect:"), c.spec);
    }
    if report.hidden_by_policy > 0 {
        println!(
            "{}",
            style::dim(format!(
                "{} gallery entries hidden by your organization's allowlist.",
                report.hidden_by_policy
            ))
        );
    }
    if report.total_matches > report.results.len() {
        println!(
            "{}",
            style::dim(format!(
                "Showing {} of {} matches; narrow it with a query or raise --limit.",
                report.results.len(),
                report.total_matches
            ))
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str, kind: &str, stars: u64, text: &str) -> GalleryCard {
        GalleryCard {
            name: name.into(),
            kind: kind.into(),
            owner: "o".into(),
            stars,
            updated: format!("2026-01-{stars:02}"),
            blurb: String::new(),
            spec: format!("herdr.dev/{kind}s/o/{name}"),
            github: String::new(),
            haystack: format!("{name} {text}").to_lowercase(),
        }
    }

    #[test]
    fn filters_sorts_and_limits() {
        let cards = vec![
            card("a", "mod", 5, "git panel"),
            card("b", "layout", 50, "git cockpit"),
            card("c", "mod", 20, "tmux"),
        ];
        let r = select(cards.clone(), "GIT", None, BrowseSort::Stars, 10);
        assert_eq!(r.total_matches, 2);
        assert_eq!(r.results[0].name, "b");
        let r = select(
            cards.clone(),
            "",
            Some(BrowseKind::Mod),
            BrowseSort::Stars,
            1,
        );
        assert_eq!((r.total_matches, r.results.len()), (2, 1));
        assert_eq!(r.results[0].name, "c");
        let r = select(cards, "git panel", None, BrowseSort::Updated, 10);
        assert_eq!(r.results.len(), 1);
    }
    #[test]
    fn policy_hides_disallowed_sources() {
        let mut ok = card("ok", "mod", 1, "x");
        ok.github = "https://github.com/acme/tools/tree/main/ok".into();
        let mut bad = card("bad", "mod", 2, "x");
        bad.github = "https://github.com/evil/tools/tree/main/bad".into();
        let mut unknown = card("unknown", "mod", 3, "x");
        unknown.github = String::new();
        let all = vec![ok, bad, unknown];

        let open = Config::default();
        assert_eq!(apply_policy(all.clone(), &open).1, 0);

        let cfg = Config {
            allowed_orgs: vec!["acme".into()],
            ..Config::default()
        };
        let (kept, hidden) = apply_policy(all, &cfg);
        assert_eq!(hidden, 2);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].name, "ok");
    }
}
