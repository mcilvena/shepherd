//! `--as` rename planning and reference rewriting for Herdr layouts and mods.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::commands::repo_init::validate_package_name;
use crate::error::{Result, ShepherdError};
use crate::herdr::ShippedInventory;
use crate::model::{DiscoveredPackage, PackageKind};

/// Planned layout and bundled-mod renames for an install operation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenamePlan {
    /// `(original_layout_name, target_layout_name)` if the layout is being renamed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_rename: Option<(String, String)>,
    /// Mapping of `original_mod_name -> target_mod_name` for every renamed mod.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mod_renames: BTreeMap<String, String>,
}

impl RenamePlan {
    /// Resolve the target layout name for `orig`.
    pub fn target_layout_name<'a>(&'a self, orig: &'a str) -> &'a str {
        match &self.layout_rename {
            Some((old, new)) if old == orig => new.as_str(),
            _ => orig,
        }
    }

    /// Resolve the target mod directory name for `orig`.
    pub fn target_mod_name<'a>(&'a self, orig: &'a str) -> &'a str {
        self.mod_renames.get(orig).map_or(orig, String::as_str)
    }

    /// Returns `true` if no layout or mod is being renamed.
    pub fn is_empty(&self) -> bool {
        self.layout_rename.is_none() && self.mod_renames.is_empty()
    }
}

/// Compute a validated [`RenamePlan`] for installing `pkg`, checking shipped-asset
/// protection and local collisions.
pub fn plan_renames(
    pkg: &DiscoveredPackage,
    install_as: Option<&str>,
    shipped: &ShippedInventory,
    existing_layouts: &BTreeSet<String>,
    existing_mods: &BTreeSet<String>,
) -> Result<RenamePlan> {
    if let Some(as_name) = install_as {
        validate_package_name(as_name)?;
    }

    match pkg.kind {
        PackageKind::Mod => plan_mod_renames(pkg, install_as, shipped, existing_mods),
        PackageKind::Layout => {
            plan_layout_renames(pkg, install_as, shipped, existing_layouts, existing_mods)
        }
    }
}

fn plan_mod_renames(
    pkg: &DiscoveredPackage,
    install_as: Option<&str>,
    shipped: &ShippedInventory,
    existing_mods: &BTreeSet<String>,
) -> Result<RenamePlan> {
    if pkg.mod_dirs.len() != 1 {
        return Err(ShepherdError::ValidationFailed {
            target: pkg.name.clone(),
            details: format!(
                "mod package must contain exactly 1 mod directory, found {}",
                pkg.mod_dirs.len()
            ),
        });
    }

    let orig_mod = extract_dir_name(&pkg.mod_dirs[0], &pkg.name)?;
    validate_package_name(orig_mod)?;

    let target = install_as.unwrap_or(orig_mod);
    check_mod_available(target, shipped, existing_mods)?;

    let mut mod_renames = BTreeMap::new();
    if target != orig_mod {
        mod_renames.insert(orig_mod.to_string(), target.to_string());
    }

    Ok(RenamePlan {
        layout_rename: None,
        mod_renames,
    })
}

fn plan_layout_renames(
    pkg: &DiscoveredPackage,
    install_as: Option<&str>,
    shipped: &ShippedInventory,
    existing_layouts: &BTreeSet<String>,
    existing_mods: &BTreeSet<String>,
) -> Result<RenamePlan> {
    let layout_path =
        pkg.layout_file
            .as_deref()
            .ok_or_else(|| ShepherdError::ValidationFailed {
                target: pkg.name.clone(),
                details: "layout package is missing a layout JSON file".to_string(),
            })?;
    let orig_layout = layout_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| ShepherdError::ValidationFailed {
            target: pkg.name.clone(),
            details: format!("invalid layout filename: {}", layout_path.display()),
        })?;
    validate_package_name(orig_layout)?;

    let target_layout = install_as.unwrap_or(orig_layout);
    if shipped.is_shipped_layout(target_layout) {
        return Err(ShepherdError::ShippedAssetProtected {
            kind: "layout".to_string(),
            name: target_layout.to_string(),
        });
    }
    if existing_layouts.contains(target_layout) {
        return Err(ShepherdError::Collision {
            kind: "layout".to_string(),
            name: target_layout.to_string(),
        });
    }

    let layout_rename = if target_layout != orig_layout {
        Some((orig_layout.to_string(), target_layout.to_string()))
    } else {
        None
    };

    let mut seen_orig_mods = BTreeSet::new();
    let mut claimed_mods = BTreeSet::new();
    let mut mod_renames = BTreeMap::new();

    for mod_dir in &pkg.mod_dirs {
        let orig_mod = extract_dir_name(mod_dir, &pkg.name)?;
        validate_package_name(orig_mod)?;

        if !seen_orig_mods.insert(orig_mod.to_string()) {
            return Err(ShepherdError::ValidationFailed {
                target: pkg.name.clone(),
                details: format!("duplicate bundled mod directory '{orig_mod}'"),
            });
        }

        let candidate = match install_as {
            None => orig_mod.to_string(),
            Some(as_name) => {
                if orig_mod == orig_layout {
                    as_name.to_string()
                } else if shipped.is_shipped_mod(orig_mod) || existing_mods.contains(orig_mod) {
                    format!("{as_name}-{orig_mod}")
                } else {
                    orig_mod.to_string()
                }
            }
        };

        validate_package_name(&candidate)?;
        check_mod_available(&candidate, shipped, existing_mods)?;
        if !claimed_mods.insert(candidate.clone()) {
            return Err(ShepherdError::Collision {
                kind: "mod".to_string(),
                name: candidate,
            });
        }

        if candidate != orig_mod {
            mod_renames.insert(orig_mod.to_string(), candidate);
        }
    }

    Ok(RenamePlan {
        layout_rename,
        mod_renames,
    })
}

fn extract_dir_name<'a>(path: &'a std::path::Path, pkg_name: &str) -> Result<&'a str> {
    path.file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ShepherdError::ValidationFailed {
            target: pkg_name.to_string(),
            details: format!("invalid mod directory path: {}", path.display()),
        })
}

fn check_mod_available(
    name: &str,
    shipped: &ShippedInventory,
    existing_mods: &BTreeSet<String>,
) -> Result<()> {
    if shipped.is_shipped_mod(name) {
        return Err(ShepherdError::ShippedAssetProtected {
            kind: "mod".to_string(),
            name: name.to_string(),
        });
    }
    if existing_mods.contains(name) {
        return Err(ShepherdError::Collision {
            kind: "mod".to_string(),
            name: name.to_string(),
        });
    }
    Ok(())
}

/// Recursively rewrite `"content": { "mod": "<old>" }` and `link_handlers` references
/// in a Herdr layout JSON document according to `mod_renames`.
pub fn rewrite_layout_json(value: &Value, mod_renames: &BTreeMap<String, String>) -> Value {
    if mod_renames.is_empty() {
        return value.clone();
    }
    rewrite_layout_value(value, mod_renames)
}

fn rewrite_layout_value(value: &Value, mod_renames: &BTreeMap<String, String>) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (key, child) in map {
                let rewritten = if key == "content" {
                    rewrite_content_value(child, mod_renames)
                } else if key == "link_handlers" {
                    rewrite_link_handlers_value(child, mod_renames)
                } else {
                    rewrite_layout_value(child, mod_renames)
                };
                out.insert(key.clone(), rewritten);
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| rewrite_layout_value(item, mod_renames))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn rewrite_content_value(value: &Value, mod_renames: &BTreeMap<String, String>) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (key, child) in map {
                let rewritten = if key == "mod" {
                    if let Value::String(mod_name) = child
                        && let Some(new_name) = mod_renames.get(mod_name.trim())
                    {
                        Value::String(new_name.clone())
                    } else {
                        child.clone()
                    }
                } else if key == "link_handlers" {
                    rewrite_link_handlers_value(child, mod_renames)
                } else {
                    rewrite_layout_value(child, mod_renames)
                };
                out.insert(key.clone(), rewritten);
            }
            Value::Object(out)
        }
        _ => rewrite_layout_value(value, mod_renames),
    }
}

fn rewrite_link_handlers_value(value: &Value, mod_renames: &BTreeMap<String, String>) -> Value {
    match value {
        Value::String(s) => match mod_renames.get(s.trim()) {
            Some(new_name) => Value::String(new_name.clone()),
            None => value.clone(),
        },
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| rewrite_link_handlers_value(item, mod_renames))
                .collect(),
        ),
        Value::Object(map) => {
            // Mirrors `discovery::collect_link_handler_refs`: if an object has a string `"mod"`
            // field, rewrite only that field and leave pattern/url metadata strings untouched.
            if let Some(Value::String(mod_name)) = map.get("mod") {
                let mut out = map.clone();
                if let Some(new_name) = mod_renames.get(mod_name.trim()) {
                    out.insert("mod".to_string(), Value::String(new_name.clone()));
                }
                Value::Object(out)
            } else {
                let mut out = serde_json::Map::with_capacity(map.len());
                for (key, child) in map {
                    out.insert(key.clone(), rewrite_link_handlers_value(child, mod_renames));
                }
                Value::Object(out)
            }
        }
        _ => value.clone(),
    }
}

/// Rewrite palette command prefixes and `mod.open` target references inside a Herdr `mod.json`.
///
/// - `palette[*].command` starting with `"<old_name>."` -> `"<new_name>."`
/// - `palette[*]` where `command == "mod.open"` and `args.name == old_name` -> `new_name`
pub fn rewrite_mod_json(value: &Value, old_name: &str, new_name: &str) -> Value {
    if old_name == new_name {
        return value.clone();
    }
    let mut cloned = value.clone();
    let Some(root) = cloned.as_object_mut() else {
        return cloned;
    };
    let Some(Value::Array(palette)) = root.get_mut("palette") else {
        return cloned;
    };

    let cmd_prefix = format!("{old_name}.");
    for entry in palette {
        let Some(obj) = entry.as_object_mut() else {
            continue;
        };
        let command = match obj.get("command").and_then(Value::as_str) {
            Some(cmd) => cmd.to_string(),
            None => continue,
        };

        if let Some(rest) = command.strip_prefix(&cmd_prefix) {
            obj.insert(
                "command".to_string(),
                Value::String(format!("{new_name}.{rest}")),
            );
        } else if command == "mod.open"
            && let Some(Value::Object(args)) = obj.get_mut("args")
            && args.get("name").and_then(Value::as_str) == Some(old_name)
        {
            args.insert("name".to_string(), Value::String(new_name.to_string()));
        }
    }

    cloned
}

/// Rewrite mod asset paths (`"mods/<old>/"` -> `"mods/<new>/"`) and `run("<old>.<cmd>")`
/// command strings inside JavaScript string and template literals without corrupting
/// comments, regex literals, code identifiers, or unrelated substrings.
pub fn rewrite_mod_js(source: &str, mod_renames: &BTreeMap<String, String>) -> String {
    let active_renames: BTreeMap<&str, &str> = mod_renames
        .iter()
        .filter(|(old, new)| !old.is_empty() && old != new)
        .map(|(old, new)| (old.as_str(), new.as_str()))
        .collect();
    if active_renames.is_empty() {
        return source.to_string();
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum State {
        Code,
        SingleQuote { is_run_arg: bool },
        DoubleQuote { is_run_arg: bool },
        Template { is_run_first_chunk: bool },
        TemplateExpr(usize),
        Regex { in_class: bool },
        LineComment,
        BlockComment,
    }

    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    // Tracks non-comment code tokens so we can detect regex start and `run(` call contexts.
    let mut code_tokens = String::with_capacity(source.len());
    let mut chunk_buf = String::new();
    let mut stack: Vec<State> = vec![State::Code];
    let mut i = 0;

    while i < bytes.len() {
        let state = *stack.last().unwrap_or(&State::Code);
        let b = bytes[i];

        match state {
            State::LineComment => {
                let ch = next_char(source, i);
                out.push(ch);
                if b == b'\n' {
                    code_tokens.push('\n');
                    stack.pop();
                } else {
                    code_tokens.push(' ');
                }
                i += ch.len_utf8();
            }
            State::BlockComment => {
                if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    out.push_str("*/");
                    code_tokens.push_str("  ");
                    stack.pop();
                    i += 2;
                } else {
                    let ch = next_char(source, i);
                    out.push(ch);
                    code_tokens.push(if b == b'\n' { '\n' } else { ' ' });
                    i += ch.len_utf8();
                }
            }
            State::SingleQuote { is_run_arg } | State::DoubleQuote { is_run_arg } => {
                let quote = if matches!(state, State::SingleQuote { .. }) {
                    b'\''
                } else {
                    b'"'
                };
                if b == b'\\' && i + 1 < bytes.len() {
                    let next_ch = next_char(source, i + 1);
                    chunk_buf.push('\\');
                    chunk_buf.push(next_ch);
                    i += 1 + next_ch.len_utf8();
                } else if b == quote {
                    let rewritten =
                        rewrite_string_chunk(&chunk_buf, &active_renames, is_run_arg, false);
                    out.push_str(&rewritten);
                    out.push(quote as char);
                    code_tokens.push(quote as char);
                    chunk_buf.clear();
                    stack.pop();
                    i += 1;
                } else {
                    let ch = next_char(source, i);
                    chunk_buf.push(ch);
                    i += ch.len_utf8();
                }
            }
            State::Template { is_run_first_chunk } => {
                if b == b'\\' && i + 1 < bytes.len() {
                    let next_ch = next_char(source, i + 1);
                    chunk_buf.push('\\');
                    chunk_buf.push(next_ch);
                    i += 1 + next_ch.len_utf8();
                } else if b == b'`' {
                    let rewritten = rewrite_string_chunk(
                        &chunk_buf,
                        &active_renames,
                        is_run_first_chunk,
                        false,
                    );
                    out.push_str(&rewritten);
                    out.push('`');
                    code_tokens.push('`');
                    chunk_buf.clear();
                    stack.pop();
                    i += 1;
                } else if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                    let rewritten =
                        rewrite_string_chunk(&chunk_buf, &active_renames, is_run_first_chunk, true);
                    out.push_str(&rewritten);
                    out.push_str("${");
                    code_tokens.push_str("  ");
                    chunk_buf.clear();
                    if let Some(State::Template {
                        is_run_first_chunk: flag,
                    }) = stack.last_mut()
                    {
                        *flag = false;
                    }
                    stack.push(State::TemplateExpr(0));
                    i += 2;
                } else {
                    let ch = next_char(source, i);
                    chunk_buf.push(ch);
                    i += ch.len_utf8();
                }
            }
            State::Regex { in_class } => {
                if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] != b'\n' {
                    let next_ch = next_char(source, i + 1);
                    out.push('\\');
                    out.push(next_ch);
                    code_tokens.push_str("  ");
                    i += 1 + next_ch.len_utf8();
                } else if b == b'\n' {
                    out.push('\n');
                    code_tokens.push('\n');
                    stack.pop();
                    i += 1;
                } else if b == b'[' && !in_class {
                    if let Some(State::Regex { in_class }) = stack.last_mut() {
                        *in_class = true;
                    }
                    out.push('[');
                    code_tokens.push(' ');
                    i += 1;
                } else if b == b']' && in_class {
                    if let Some(State::Regex { in_class }) = stack.last_mut() {
                        *in_class = false;
                    }
                    out.push(']');
                    code_tokens.push(' ');
                    i += 1;
                } else if b == b'/' && !in_class {
                    out.push('/');
                    code_tokens.push('/');
                    stack.pop();
                    i += 1;
                } else {
                    let ch = next_char(source, i);
                    out.push(ch);
                    code_tokens.push(' ');
                    i += ch.len_utf8();
                }
            }
            State::Code | State::TemplateExpr(_) => {
                if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    out.push_str("//");
                    code_tokens.push_str("  ");
                    stack.push(State::LineComment);
                    i += 2;
                } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    out.push_str("/*");
                    code_tokens.push_str("  ");
                    stack.push(State::BlockComment);
                    i += 2;
                } else if b == b'/' && can_start_regex_literal(&code_tokens) {
                    out.push('/');
                    code_tokens.push('/');
                    stack.push(State::Regex { in_class: false });
                    i += 1;
                } else if b == b'\'' {
                    let is_run_arg = is_run_call_first_arg(&code_tokens);
                    out.push('\'');
                    code_tokens.push('\'');
                    chunk_buf.clear();
                    stack.push(State::SingleQuote { is_run_arg });
                    i += 1;
                } else if b == b'"' {
                    let is_run_arg = is_run_call_first_arg(&code_tokens);
                    out.push('"');
                    code_tokens.push('"');
                    chunk_buf.clear();
                    stack.push(State::DoubleQuote { is_run_arg });
                    i += 1;
                } else if b == b'`' {
                    let is_run_first_chunk = is_run_call_first_arg(&code_tokens);
                    out.push('`');
                    code_tokens.push('`');
                    chunk_buf.clear();
                    stack.push(State::Template { is_run_first_chunk });
                    i += 1;
                } else if b == b'{' {
                    if let Some(State::TemplateExpr(depth)) = stack.last_mut() {
                        *depth += 1;
                    }
                    out.push('{');
                    code_tokens.push('{');
                    i += 1;
                } else if b == b'}' {
                    if let Some(State::TemplateExpr(depth)) = stack.last_mut() {
                        if *depth == 0 {
                            stack.pop();
                            chunk_buf.clear();
                            out.push('}');
                            code_tokens.push(' ');
                            i += 1;
                            continue;
                        }
                        *depth -= 1;
                    }
                    out.push('}');
                    code_tokens.push('}');
                    i += 1;
                } else {
                    let ch = next_char(source, i);
                    out.push(ch);
                    code_tokens.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
    }

    // Flush any unterminated string/template literal verbatim.
    if !chunk_buf.is_empty() {
        out.push_str(&chunk_buf);
    }

    out
}

fn rewrite_string_chunk(
    chunk: &str,
    renames: &BTreeMap<&str, &str>,
    is_run_arg: bool,
    followed_by_template_expr: bool,
) -> String {
    let after_run = if is_run_arg {
        rewrite_run_command_prefix(chunk, renames, followed_by_template_expr)
    } else {
        chunk.to_string()
    };
    rewrite_mods_paths(&after_run, renames)
}

fn rewrite_run_command_prefix(
    chunk: &str,
    renames: &BTreeMap<&str, &str>,
    followed_by_template_expr: bool,
) -> String {
    let Some(dot_idx) = chunk.find('.') else {
        return chunk.to_string();
    };
    let prefix = &chunk[..dot_idx];
    let rest = &chunk[dot_idx + 1..];

    let Some(new_name) = renames.get(prefix) else {
        return chunk.to_string();
    };

    let rest_valid = if rest.is_empty() {
        followed_by_template_expr
    } else {
        rest.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    };

    if rest_valid {
        format!("{new_name}.{rest}")
    } else {
        chunk.to_string()
    }
}

/// Single-pass rewrite of `mods/<old>/` -> `mods/<new>/` with left-boundary validation
/// so chained renames (`a -> b`, `b -> c`) never cascade and substrings like `my-mods/<old>/`
/// are never corrupted.
fn rewrite_mods_paths(chunk: &str, renames: &BTreeMap<&str, &str>) -> String {
    let bytes = chunk.as_bytes();
    let mut out = String::with_capacity(chunk.len());
    let mut i = 0;

    while i < bytes.len() {
        let left_boundary_ok = i == 0
            || !(bytes[i - 1].is_ascii_alphanumeric()
                || matches!(bytes[i - 1], b'_' | b'-' | b'.'));
        if left_boundary_ok && chunk[i..].starts_with("mods/") {
            let mod_start = i + "mods/".len();
            if let Some(slash_rel) = chunk[mod_start..].find('/') {
                let mod_name = &chunk[mod_start..mod_start + slash_rel];
                if let Some(new_name) = renames.get(mod_name) {
                    out.push_str("mods/");
                    out.push_str(new_name);
                    out.push('/');
                    i = mod_start + slash_rel + 1;
                    continue;
                }
            }
        }
        let ch = next_char(chunk, i);
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Returns `true` when the immediately preceding code tokens represent `run(` (standalone
/// or member call `.run(`, including optional chaining `?.(`).
fn is_run_call_first_arg(code_tokens: &str) -> bool {
    let trimmed = code_tokens.trim_end();
    let Some(before_paren) = trimmed.strip_suffix('(') else {
        return false;
    };
    let before_paren = before_paren.trim_end();
    let before_opt = before_paren
        .strip_suffix("?.")
        .unwrap_or(before_paren)
        .trim_end();

    let ident_start = before_opt
        .bytes()
        .rposition(|b| !is_ident_char(b))
        .map_or(0, |idx| idx + 1);
    &before_opt[ident_start..] == "run"
}

fn can_start_regex_literal(preceding: &str) -> bool {
    let trimmed = preceding.trim_end();
    let Some(last) = trimmed.bytes().last() else {
        return true;
    };
    if matches!(
        last,
        b'(' | b'['
            | b'{'
            | b','
            | b';'
            | b':'
            | b'='
            | b'!'
            | b'&'
            | b'|'
            | b'?'
            | b'+'
            | b'-'
            | b'*'
            | b'%'
            | b'^'
            | b'~'
            | b'<'
            | b'>'
    ) {
        return true;
    }
    if is_ident_char(last) {
        let word_start = trimmed
            .bytes()
            .rposition(|b| !is_ident_char(b))
            .map_or(0, |idx| idx + 1);
        let word = &trimmed[word_start..];
        return matches!(
            word,
            "return"
                | "throw"
                | "case"
                | "typeof"
                | "void"
                | "delete"
                | "in"
                | "instanceof"
                | "new"
                | "yield"
                | "await"
                | "of"
        );
    }
    false
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn next_char(s: &str, byte_idx: usize) -> char {
    s[byte_idx..].chars().next().unwrap_or('\0')
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    fn sample_shipped() -> ShippedInventory {
        ShippedInventory::from_json_str(
            r#"{
                "agents": { "main.js": "aaa" },
                "files": { "main.js": "bbb" },
                "layout:main": { "json": "ccc" },
                "layout:win98": { "json": "ddd" }
            }"#,
        )
        .expect("parse shipped")
    }

    fn mod_pkg(mod_name: &str) -> DiscoveredPackage {
        DiscoveredPackage {
            name: mod_name.to_string(),
            kind: PackageKind::Mod,
            repo_rel_path: PathBuf::from("."),
            layout_file: None,
            mod_dirs: vec![PathBuf::from("mods").join(mod_name)],
            keys_file: None,
            recipe_file: None,
            preview_file: None,
        }
    }

    fn layout_pkg(layout_name: &str, bundled_mods: &[&str]) -> DiscoveredPackage {
        DiscoveredPackage {
            name: layout_name.to_string(),
            kind: PackageKind::Layout,
            repo_rel_path: PathBuf::from("."),
            layout_file: Some(PathBuf::from("layouts").join(format!("{layout_name}.json"))),
            mod_dirs: bundled_mods
                .iter()
                .map(|m| PathBuf::from("mods").join(m))
                .collect(),
            keys_file: None,
            recipe_file: None,
            preview_file: None,
        }
    }

    #[test]
    fn plan_renames_mod_rejects_shipped_and_collision_and_allows_as() {
        let shipped = sample_shipped();
        let existing_layouts = BTreeSet::new();
        let existing_mods = BTreeSet::from(["local-mod".to_string()]);

        // Shipped mod rejected without --as
        let err = plan_renames(
            &mod_pkg("agents"),
            None,
            &shipped,
            &existing_layouts,
            &existing_mods,
        )
        .expect_err("shipped mod must be protected");
        assert!(matches!(
            err,
            ShepherdError::ShippedAssetProtected { ref kind, ref name }
            if kind == "mod" && name == "agents"
        ));

        // Shipped mod succeeds with --as
        let plan = plan_renames(
            &mod_pkg("agents"),
            Some("my-agents"),
            &shipped,
            &existing_layouts,
            &existing_mods,
        )
        .expect("rename shipped mod");
        assert!(!plan.is_empty());
        assert_eq!(plan.target_mod_name("agents"), "my-agents");
        assert_eq!(
            plan.mod_renames.get("agents").map(String::as_str),
            Some("my-agents")
        );

        // Local collision rejected with helpful --as hint
        let err = plan_renames(
            &mod_pkg("local-mod"),
            None,
            &shipped,
            &existing_layouts,
            &existing_mods,
        )
        .expect_err("existing mod must collide");
        assert!(matches!(
            err,
            ShepherdError::Collision { ref kind, ref name }
            if kind == "mod" && name == "local-mod"
        ));
        assert!(err.to_string().contains("--as"));

        // Clean install without --as produces empty plan
        let clean = plan_renames(
            &mod_pkg("fresh-mod"),
            None,
            &shipped,
            &existing_layouts,
            &existing_mods,
        )
        .expect("fresh mod");
        assert!(clean.is_empty());
        assert_eq!(clean.target_mod_name("fresh-mod"), "fresh-mod");
    }

    #[test]
    fn plan_renames_validates_install_as_and_mod_dir_count() {
        let shipped = sample_shipped();
        let empty = BTreeSet::new();

        let err = plan_renames(&mod_pkg("good"), Some("../evil"), &shipped, &empty, &empty)
            .expect_err("invalid --as");
        assert!(matches!(err, ShepherdError::InvalidPackageName { .. }));

        let mut zero_mods = mod_pkg("empty");
        zero_mods.mod_dirs.clear();
        let err = plan_renames(&zero_mods, None, &shipped, &empty, &empty).expect_err("0 mod dirs");
        assert!(matches!(err, ShepherdError::ValidationFailed { .. }));

        let mut two_mods = mod_pkg("two");
        two_mods.mod_dirs.push(PathBuf::from("mods").join("second"));
        let err = plan_renames(&two_mods, None, &shipped, &empty, &empty).expect_err("2 mod dirs");
        assert!(matches!(err, ShepherdError::ValidationFailed { .. }));
    }

    #[test]
    fn plan_renames_layout_handles_bundled_mods_and_as_prefixing() {
        let shipped = sample_shipped();
        let existing_layouts = BTreeSet::from(["team-dash".to_string()]);
        let existing_mods = BTreeSet::from(["status-bar".to_string()]);

        // Bundled layout with matching mod, colliding mod, shipped mod, and free mod
        let pkg = layout_pkg(
            "team-dash",
            &["team-dash", "status-bar", "agents", "helper-free"],
        );

        // Without --as -> fails on layout collision
        let err = plan_renames(&pkg, None, &shipped, &existing_layouts, &existing_mods)
            .expect_err("layout collision");
        assert!(matches!(
            err,
            ShepherdError::Collision { ref kind, ref name }
            if kind == "layout" && name == "team-dash"
        ));

        // With --as my-dash -> renames layout, matching mod -> my-dash, colliding/shipped -> prefixed, free kept
        let plan = plan_renames(
            &pkg,
            Some("my-dash"),
            &shipped,
            &existing_layouts,
            &existing_mods,
        )
        .expect("layout rename plan");

        assert_eq!(
            plan.layout_rename,
            Some(("team-dash".to_string(), "my-dash".to_string()))
        );
        assert_eq!(plan.target_layout_name("team-dash"), "my-dash");
        assert_eq!(plan.target_mod_name("team-dash"), "my-dash");
        assert_eq!(plan.target_mod_name("status-bar"), "my-dash-status-bar");
        assert_eq!(plan.target_mod_name("agents"), "my-dash-agents");
        assert_eq!(plan.target_mod_name("helper-free"), "helper-free");
        assert!(!plan.mod_renames.contains_key("helper-free"));
    }

    #[test]
    fn plan_renames_layout_rejects_shipped_target_and_duplicate_bundled_candidates() {
        let shipped = sample_shipped();
        let empty = BTreeSet::new();

        // Trying to install --as main (shipped layout) fails
        let pkg = layout_pkg("acme", &["acme"]);
        let err = plan_renames(&pkg, Some("main"), &shipped, &empty, &empty)
            .expect_err("shipped layout protected");
        assert!(matches!(
            err,
            ShepherdError::ShippedAssetProtected { ref kind, ref name }
            if kind == "layout" && name == "main"
        ));

        // Bundled mods ["foo", "bar"] with --as bar collides internally on "bar"
        let collision_pkg = layout_pkg("foo", &["foo", "bar"]);
        let err = plan_renames(&collision_pkg, Some("bar"), &shipped, &empty, &empty)
            .expect_err("internal duplicate target mod must fail");
        assert!(matches!(
            err,
            ShepherdError::Collision { ref kind, ref name }
            if kind == "mod" && name == "bar"
        ));

        // Prefixed candidate already exists locally -> Collision
        let existing_mods = BTreeSet::from(["bar".to_string(), "alt-bar".to_string()]);
        let pkg2 = layout_pkg("foo", &["bar"]);
        let err = plan_renames(&pkg2, Some("alt"), &shipped, &empty, &existing_mods)
            .expect_err("prefixed candidate already taken");
        assert!(matches!(
            err,
            ShepherdError::Collision { ref kind, ref name }
            if kind == "mod" && name == "alt-bar"
        ));
        // Without --as, a bundled shipped or colliding mod must also fail cleanly
        let pkg_bundled_shipped = layout_pkg("fresh-layout", &["agents"]);
        let err = plan_renames(&pkg_bundled_shipped, None, &shipped, &empty, &empty)
            .expect_err("bundled shipped mod must fail without --as");
        assert!(matches!(
            err,
            ShepherdError::ShippedAssetProtected { ref kind, ref name }
            if kind == "mod" && name == "agents"
        ));

        let pkg_bundled_collision = layout_pkg("fresh-layout", &["bar"]);
        let err = plan_renames(
            &pkg_bundled_collision,
            None,
            &shipped,
            &empty,
            &existing_mods,
        )
        .expect_err("bundled colliding mod must fail without --as");
        assert!(matches!(
            err,
            ShepherdError::Collision { ref kind, ref name }
            if kind == "mod" && name == "bar"
        ));
    }

    #[test]
    fn rewrite_layout_json_rewrites_nested_mods_and_link_handlers_only() {
        let layout = json!({
            "id": "root",
            "type": "row",
            "link_handlers": [
                "pr-links",
                { "pattern": "https://example.com/pr-links/*", "mod": "pr-links" },
                "untouched-handler"
            ],
            "children": [
                {
                    "id": "left",
                    "type": "block",
                    "title": "dash",
                    "content": { "mod": "dash" }
                },
                {
                    "id": "right",
                    "type": "column",
                    "children": [
                        {
                            "id": "top",
                            "type": "block",
                            "content": { "mod": "agents" }
                        },
                        {
                            "id": "bottom",
                            "type": "block",
                            "content": { "mod": "status-bar", "extra": "dash" }
                        }
                    ]
                }
            ]
        });

        let renames = BTreeMap::from([
            ("dash".to_string(), "my-dash".to_string()),
            ("pr-links".to_string(), "my-pr-links".to_string()),
            ("status-bar".to_string(), "my-dash-status-bar".to_string()),
        ]);

        let rewritten = rewrite_layout_json(&layout, &renames);

        assert_eq!(rewritten["link_handlers"][0], "my-pr-links");
        assert_eq!(
            rewritten["link_handlers"][1]["pattern"],
            "https://example.com/pr-links/*"
        );
        assert_eq!(rewritten["link_handlers"][1]["mod"], "my-pr-links");
        assert_eq!(rewritten["link_handlers"][2], "untouched-handler");
        assert_eq!(rewritten["children"][0]["title"], "dash");
        assert_eq!(rewritten["children"][0]["content"]["mod"], "my-dash");
        assert_eq!(
            rewritten["children"][1]["children"][0]["content"]["mod"],
            "agents"
        );
        assert_eq!(
            rewritten["children"][1]["children"][1]["content"]["mod"],
            "my-dash-status-bar"
        );
        assert_eq!(
            rewritten["children"][1]["children"][1]["content"]["extra"],
            "dash"
        );
    }

    #[test]
    fn rewrite_mod_json_rewrites_palette_commands_and_mod_open() {
        let mod_json = json!({
            "place": "none",
            "title": "Dash",
            "palette": [
                { "label": "Toggle", "command": "dash.toggle" },
                { "label": "Refresh", "command": "dash.sub.refresh" },
                { "label": "Open", "command": "mod.open", "args": { "name": "dash", "focus": true } },
                { "label": "Open Other", "command": "mod.open", "args": { "name": "other" } },
                { "label": "Similar Prefix", "command": "dash-extra.toggle" }
            ]
        });

        let rewritten = rewrite_mod_json(&mod_json, "dash", "team-dash");
        assert_eq!(rewritten["palette"][0]["command"], "team-dash.toggle");
        assert_eq!(rewritten["palette"][1]["command"], "team-dash.sub.refresh");
        assert_eq!(rewritten["palette"][2]["command"], "mod.open");
        assert_eq!(rewritten["palette"][2]["args"]["name"], "team-dash");
        assert_eq!(rewritten["palette"][2]["args"]["focus"], true);
        assert_eq!(rewritten["palette"][3]["args"]["name"], "other");
        assert_eq!(rewritten["palette"][4]["command"], "dash-extra.toggle");
    }

    #[test]
    fn rewrite_mod_js_rewrites_asset_paths_and_run_commands_safely() {
        let src = r#"import { image, svg, run } from "herdr";
// Comment: mods/dash/icon.svg and run("dash.toggle") must stay untouched
/* Block comment: mods/dash/bg.png run('dash.refresh') */
const dash = { toggle: () => {} };
const untouchedPath = "my-mods/dash/icon.svg";
const untouchedPrefix = "my-dash.toggle";
const unrelatedFile = "dash.json";
const re = /mods\/dash\//;
export function render(name, cmd) {
  image("mods/dash/bg.png");
  svg('mods/dash/icon.svg');
  const abs = "/cfg/mods/dash/logo.svg";
  const tpl = `mods/dash/${name}.svg`;
  run("dash.toggle");
  herdr.run('dash.refresh', { force: true });
  run(
    `dash.${cmd}`
  );
  run("dash-extra.toggle");
  rerun("dash.toggle");
  dash.toggle();
  return [untouchedPath, untouchedPrefix, unrelatedFile, re, abs, tpl];
}
"#;

        let renames = BTreeMap::from([("dash".to_string(), "team-dash".to_string())]);
        let out = rewrite_mod_js(src, &renames);

        // Comments and regex untouched
        assert!(out.contains(r#"// Comment: mods/dash/icon.svg and run("dash.toggle")"#));
        assert!(out.contains(r#"/* Block comment: mods/dash/bg.png run('dash.refresh') */"#));
        assert!(out.contains(r#"const re = /mods\/dash\//;"#));

        // Unrelated identifiers/substrings/files untouched
        assert!(out.contains(r#"const dash = { toggle: () => {} };"#));
        assert!(out.contains(r#"const untouchedPath = "my-mods/dash/icon.svg";"#));
        assert!(out.contains(r#"const untouchedPrefix = "my-dash.toggle";"#));
        assert!(out.contains(r#"const unrelatedFile = "dash.json";"#));
        assert!(out.contains(r#"run("dash-extra.toggle");"#));
        assert!(out.contains(r#"rerun("dash.toggle");"#));
        assert!(out.contains(r#"dash.toggle();"#));

        // Valid asset paths & run() commands rewritten
        assert!(out.contains(r#"image("mods/team-dash/bg.png");"#));
        assert!(out.contains(r#"svg('mods/team-dash/icon.svg');"#));
        assert!(out.contains(r#"const abs = "/cfg/mods/team-dash/logo.svg";"#));
        assert!(out.contains(r#"const tpl = `mods/team-dash/${name}.svg`;"#));
        assert!(out.contains(r#"run("team-dash.toggle");"#));
        assert!(out.contains(r#"herdr.run('team-dash.refresh', { force: true });"#));
        assert!(out.contains("`team-dash.${cmd}`"));
    }

    #[test]
    fn rewrite_mod_js_single_pass_avoids_chained_rename_cascade() {
        let src = r#"image("mods/a/x.png"); image("mods/b/y.png"); run("a.go"); run("b.go");"#;
        let renames = BTreeMap::from([
            ("a".to_string(), "b".to_string()),
            ("b".to_string(), "c".to_string()),
        ]);
        let out = rewrite_mod_js(src, &renames);
        assert_eq!(
            out,
            r#"image("mods/b/x.png"); image("mods/c/y.png"); run("b.go"); run("c.go");"#
        );
    }
}
