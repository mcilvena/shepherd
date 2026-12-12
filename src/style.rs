//! Terminal styling for human-readable output.
//!
//! Helpers return plain `String`s with ANSI escapes embedded. Print them with
//! `anstream::println!` (the command modules shadow `println!` with it): it strips the
//! escapes when output is not a terminal, or when `NO_COLOR` is set, and honours
//! `CLICOLOR_FORCE`, so pipes, files and `--json` stay clean.

use std::fmt::Display;

use anstyle::{AnsiColor, Effects, Style};

use crate::commands::inspect::capability_label;
use crate::model::CapabilityKind;

fn paint(style: Style, text: impl Display) -> String {
    format!("{}{text}{}", style.render(), style.render_reset())
}

fn fg(color: AnsiColor) -> Style {
    Style::new().fg_color(Some(color.into()))
}

/// Bold, for headings and package names.
pub fn bold(text: impl Display) -> String {
    paint(Style::new().effects(Effects::BOLD), text)
}

/// Dim, for field labels and secondary detail.
pub fn dim(text: impl Display) -> String {
    paint(Style::new().effects(Effects::DIMMED), text)
}

/// Green: success, clean, up to date.
pub fn green(text: impl Display) -> String {
    paint(fg(AnsiColor::Green), text)
}

/// Yellow: needs attention (updates, warnings, edits).
pub fn yellow(text: impl Display) -> String {
    paint(fg(AnsiColor::Yellow), text)
}

/// Red: errors, drift, risky capabilities.
pub fn red(text: impl Display) -> String {
    paint(fg(AnsiColor::Red), text)
}

/// Bold red, for hard errors.
pub fn red_bold(text: impl Display) -> String {
    paint(fg(AnsiColor::Red).effects(Effects::BOLD), text)
}

/// Cyan: package, repository and file names worth spotting.
pub fn cyan(text: impl Display) -> String {
    paint(fg(AnsiColor::Cyan), text)
}

/// Bold cyan, for the package a command acts on.
pub fn name(text: impl Display) -> String {
    paint(fg(AnsiColor::Cyan).effects(Effects::BOLD), text)
}

/// Magenta: kinds such as `[layout]` and `[mod]`.
pub fn magenta(text: impl Display) -> String {
    paint(fg(AnsiColor::Magenta), text)
}

/// A capability label colored by how much trust it asks for.
///
/// `exec` and `herdr_core` can run arbitrary programs (red); network and filesystem access
/// need a look (yellow); helper scripts are called out (magenta).
pub fn capability(kind: CapabilityKind) -> String {
    let label = capability_label(kind);
    match kind {
        CapabilityKind::Exec | CapabilityKind::HerdrCore => red(label),
        CapabilityKind::NetworkFetch | CapabilityKind::Filesystem => yellow(label),
        CapabilityKind::HelperScript => magenta(label),
    }
}

/// Comma-separated colored capability labels.
pub fn capabilities<I: IntoIterator<Item = CapabilityKind>>(kinds: I) -> String {
    kinds
        .into_iter()
        .map(capability)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_wrap_text_in_escapes_and_reset() {
        let s = green("ok");
        assert!(s.starts_with("\u{1b}["));
        assert!(s.contains("ok"));
        assert!(s.ends_with("\u{1b}[0m"));
    }

    #[test]
    fn capability_colors_follow_risk() {
        assert_ne!(
            capability(CapabilityKind::Exec),
            capability(CapabilityKind::Filesystem)
        );
        assert!(capability(CapabilityKind::Exec).contains("exec"));
    }
}
