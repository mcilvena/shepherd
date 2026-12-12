use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::commands::repo_init::validate_package_name;
use crate::error::Result;
use crate::herdr;
use crate::model::{DiscoveredPackage, PackageKind};

/// Repository layout structure detected by convention scanning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoLayoutKind {
    SinglePackage,
    Collection,
}

impl fmt::Display for RepoLayoutKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SinglePackage => write!(f, "single_package"),
            Self::Collection => write!(f, "collection"),
        }
    }
}

/// Severity of a repository convention validation issue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IssueSeverity {
    Error,
    Warning,
}

impl fmt::Display for IssueSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Error => write!(f, "error"),
            Self::Warning => write!(f, "warning"),
        }
    }
}

/// Structured convention or syntax issue discovered while scanning a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub severity: IssueSeverity,
    pub path: PathBuf,
    pub message: String,
}

/// Result of convention-only repository discovery and validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoDiscovery {
    pub layout_kind: RepoLayoutKind,
    pub packages: Vec<DiscoveredPackage>,
    pub issues: Vec<ValidationIssue>,
}

impl RepoDiscovery {
    /// Returns `true` if any error-level validation issue was recorded.
    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == IssueSeverity::Error)
    }

    /// Number of error-level validation issues recorded.
    pub fn error_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == IssueSeverity::Error)
            .count()
    }

    /// Number of warning-level validation issues recorded.
    pub fn warning_count(&self) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == IssueSeverity::Warning)
            .count()
    }
}

const PREVIEW_CANDIDATES: &[&str] = &["preview.png", "preview.webp", "preview.jpg", "preview.jpeg"];

/// Scan a Herdr package repository using folder conventions only (no custom manifest required).
///
/// All `PathBuf` fields in returned [`DiscoveredPackage`] and [`ValidationIssue`] entries are
/// relative to `repo_root`. For [`RepoLayoutKind::SinglePackage`], `repo_rel_path` is `"."`.
pub fn discover_repo(repo_root: &Path) -> Result<RepoDiscovery> {
    // Verify `repo_root` exists and is readable as a directory.
    let root_entries = read_sorted_dir_entries(repo_root)?;

    let mut packages = Vec::new();
    let mut issues = Vec::new();

    let is_single_package =
        is_real_dir(&repo_root.join("layouts")) || is_real_dir(&repo_root.join("mods"));

    if is_single_package {
        let pkg = scan_package_dir(repo_root, Path::new("."), None, &mut issues)?;
        packages.push(pkg);
        return Ok(RepoDiscovery {
            layout_kind: RepoLayoutKind::SinglePackage,
            packages,
            issues,
        });
    }

    for (name, path, file_type) in root_entries {
        if name.starts_with('.') || !file_type.is_dir() {
            continue;
        }
        if is_real_dir(&path.join("layouts")) || is_real_dir(&path.join("mods")) {
            let pkg_rel = PathBuf::from(&name);
            let pkg = scan_package_dir(&path, &pkg_rel, Some(name), &mut issues)?;
            packages.push(pkg);
        }
    }

    Ok(RepoDiscovery {
        layout_kind: RepoLayoutKind::Collection,
        packages,
        issues,
    })
}

/// Add the package that lives at `subpath` (for example `herdr/skillshare`) to `discovery`.
///
/// Normal discovery only looks at the repository root and its immediate folders, so packages
/// published deeper (the herdr.dev gallery links to them by folder) are invisible to it. This looks
/// at exactly one explicit folder. The package is named after the last path segment.
///
/// Returns the package, or `None` when `subpath` is not a safe relative path to a real folder that
/// holds `layouts/` or `mods/`. Symlinked folders are refused so a repository cannot point the
/// lookup outside its own checkout.
pub fn add_nested_package(
    repo_root: &Path,
    subpath: &Path,
    discovery: &mut RepoDiscovery,
) -> Result<Option<DiscoveredPackage>> {
    use std::path::Component;

    let mut names = Vec::new();
    for c in subpath.components() {
        match c {
            Component::Normal(n) if !n.to_string_lossy().starts_with('.') => names.push(n),
            _ => return Ok(None),
        }
    }
    let Some(last) = names.last().map(|n| n.to_string_lossy().into_owned()) else {
        return Ok(None);
    };

    let mut full = repo_root.to_path_buf();
    for n in &names {
        full.push(n);
        if !is_real_dir(&full) {
            return Ok(None);
        }
    }
    if !is_real_dir(&full.join("layouts")) && !is_real_dir(&full.join("mods")) {
        return Ok(None);
    }

    let rel: PathBuf = names.iter().collect();
    if let Some(existing) = discovery.packages.iter().find(|p| p.repo_rel_path == rel) {
        return Ok(Some(existing.clone()));
    }
    let pkg = scan_package_dir(&full, &rel, Some(last), &mut discovery.issues)?;
    discovery.packages.push(pkg.clone());
    Ok(Some(pkg))
}

/// Recursively walk a Herdr layout JSON document and collect all referenced mod names.
///
/// Collects every `"content": { "mod": "<name>" }` entry as well as any `link_handlers`
/// string entries, returning a deduplicated, sorted list.
pub fn extract_layout_mod_refs(layout_json: &Value) -> Vec<String> {
    let mut refs = BTreeSet::new();
    collect_layout_mod_refs(layout_json, &mut refs);
    refs.into_iter().collect()
}

/// Read the title and first non-empty body paragraph from a `RECIPE.md` file.
pub fn read_recipe_summary(recipe_path: &Path) -> Option<String> {
    let content = fs::read_to_string(recipe_path).ok()?;
    extract_recipe_summary_from_str(&content)
}

fn extract_recipe_summary_from_str(content: &str) -> Option<String> {
    let mut title: Option<String> = None;
    let mut paragraph_lines: Vec<&str> = Vec::new();
    let mut in_code_fence = false;

    for raw_line in content.lines() {
        let trimmed = raw_line.trim();

        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            if !paragraph_lines.is_empty() {
                break;
            }
            in_code_fence = !in_code_fence;
            continue;
        }
        if in_code_fence {
            continue;
        }

        if trimmed.is_empty() {
            if !paragraph_lines.is_empty() {
                break;
            }
            continue;
        }

        if let Some(heading) = parse_atx_heading(trimmed) {
            if title.is_none() && paragraph_lines.is_empty() {
                if !heading.is_empty() {
                    title = Some(heading.to_string());
                }
                continue;
            }
            if !paragraph_lines.is_empty() {
                break;
            }
            // Skip subheadings before we've found the first body paragraph.
            continue;
        }

        if is_horizontal_rule(trimmed) {
            if !paragraph_lines.is_empty() {
                break;
            }
            continue;
        }

        paragraph_lines.push(trimmed);
    }

    let paragraph = if paragraph_lines.is_empty() {
        None
    } else {
        Some(paragraph_lines.join(" "))
    };

    match (title, paragraph) {
        (Some(t), Some(p)) => Some(format!("{t} — {p}")),
        (Some(t), None) => Some(t),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    }
}

fn parse_atx_heading(trimmed: &str) -> Option<&str> {
    if !trimmed.starts_with('#') {
        return None;
    }
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let heading = rest.trim().trim_end_matches('#').trim();
    Some(heading)
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    let mut chars = compact.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    matches!(first, '-' | '*' | '_') && chars.all(|c| c == first)
}

fn collect_layout_mod_refs(value: &Value, refs: &mut BTreeSet<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Object(content)) = map.get("content")
                && let Some(Value::String(mod_name)) = content.get("mod")
            {
                let trimmed = mod_name.trim();
                if !trimmed.is_empty() {
                    refs.insert(trimmed.to_string());
                }
            }

            if let Some(handlers) = map.get("link_handlers") {
                collect_link_handler_refs(handlers, refs);
            }

            for (key, child) in map {
                if key != "link_handlers" {
                    collect_layout_mod_refs(child, refs);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_layout_mod_refs(item, refs);
            }
        }
        _ => {}
    }
}

fn collect_link_handler_refs(value: &Value, refs: &mut BTreeSet<String>) {
    match value {
        Value::String(s) => {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                refs.insert(trimmed.to_string());
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_link_handler_refs(item, refs);
            }
        }
        Value::Object(map) => {
            // If an object entry specifies `{ "mod": "<name>", ... }`, collect only the mod field
            // rather than treating pattern/url metadata strings as mod names.
            if let Some(Value::String(mod_name)) = map.get("mod") {
                let trimmed = mod_name.trim();
                if !trimmed.is_empty() {
                    refs.insert(trimmed.to_string());
                }
            } else {
                for child in map.values() {
                    collect_link_handler_refs(child, refs);
                }
            }
        }
        _ => {}
    }
}

fn scan_package_dir(
    pkg_dir: &Path,
    pkg_rel: &Path,
    explicit_name: Option<String>,
    issues: &mut Vec<ValidationIssue>,
) -> Result<DiscoveredPackage> {
    let mut layout_json_files: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    let layouts_dir = pkg_dir.join("layouts");
    if is_real_dir(&layouts_dir) {
        let layouts_rel = join_rel(pkg_rel, "layouts");
        for (entry_name, entry_path, file_type) in read_sorted_dir_entries(&layouts_dir)? {
            let entry_rel = layouts_rel.join(&entry_name);
            if file_type.is_symlink() {
                issues.push(ValidationIssue {
                    severity: IssueSeverity::Error,
                    path: entry_rel,
                    message: "symlinks are not allowed inside package directories".to_string(),
                });
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            if herdr::is_herdr_generated_file(&entry_name) {
                issues.push(ValidationIssue {
                    severity: IssueSeverity::Error,
                    path: entry_rel,
                    message: "Herdr-generated file must not be committed to shared repositories"
                        .to_string(),
                });
                continue;
            }
            let is_json = Path::new(&entry_name)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
            if is_json {
                layout_json_files.push((entry_name, entry_rel, entry_path));
            }
        }

        if layout_json_files.len() > 1 {
            let names: Vec<&str> = layout_json_files
                .iter()
                .map(|(n, _, _)| n.as_str())
                .collect();
            issues.push(ValidationIssue {
                severity: IssueSeverity::Error,
                path: layouts_rel,
                message: format!(
                    "multiple layout JSON files found in package (expected at most 1): {}",
                    names.join(", ")
                ),
            });
        }

        for (file_name, rel_path, full_path) in &layout_json_files {
            if let Some(stem) = Path::new(file_name).file_stem().and_then(|s| s.to_str())
                && let Err(err) = validate_package_name(stem)
            {
                issues.push(ValidationIssue {
                    severity: IssueSeverity::Error,
                    path: rel_path.clone(),
                    message: err.to_string(),
                });
            }
            validate_json_object_file(full_path, rel_path, "layout JSON", issues);
        }
    }

    let layout_file = layout_json_files.first().map(|(_, rel, _)| rel.clone());

    let mut mod_dirs: Vec<PathBuf> = Vec::new();
    let mut mod_dir_names: Vec<String> = Vec::new();
    let mods_dir = pkg_dir.join("mods");
    if is_real_dir(&mods_dir) {
        let mods_rel = join_rel(pkg_rel, "mods");
        for (entry_name, entry_path, file_type) in read_sorted_dir_entries(&mods_dir)? {
            let entry_rel = mods_rel.join(&entry_name);
            if file_type.is_symlink() {
                issues.push(ValidationIssue {
                    severity: IssueSeverity::Error,
                    path: entry_rel,
                    message: "symlinks are not allowed inside package directories".to_string(),
                });
                continue;
            }
            if file_type.is_file() {
                if herdr::is_herdr_generated_file(&entry_name) {
                    issues.push(ValidationIssue {
                        severity: IssueSeverity::Error,
                        path: entry_rel,
                        message:
                            "Herdr-generated file must not be committed to shared repositories"
                                .to_string(),
                    });
                }
                continue;
            }
            if !file_type.is_dir() || entry_name.starts_with('.') {
                continue;
            }

            if let Err(err) = validate_package_name(&entry_name) {
                issues.push(ValidationIssue {
                    severity: IssueSeverity::Error,
                    path: entry_rel.clone(),
                    message: err.to_string(),
                });
            }

            let has_main = is_real_file(&entry_path.join("main.js"));
            let has_link = is_real_file(&entry_path.join("link.js"));
            if !has_main && !has_link {
                issues.push(ValidationIssue {
                    severity: IssueSeverity::Error,
                    path: entry_rel.clone(),
                    message: "mod directory is missing both `main.js` and `link.js`".to_string(),
                });
            }

            let mod_json_path = entry_path.join("mod.json");
            if is_real_file(&mod_json_path) {
                validate_json_object_file(
                    &mod_json_path,
                    &entry_rel.join("mod.json"),
                    "mod.json",
                    issues,
                );
            }

            scan_mod_dir_hygiene(&entry_path, &entry_rel, issues)?;

            mod_dir_names.push(entry_name);
            mod_dirs.push(entry_rel);
        }
    }

    let kind = if layout_file.is_some() {
        PackageKind::Layout
    } else {
        PackageKind::Mod
    };

    if layout_file.is_none() && mod_dirs.is_empty() {
        issues.push(ValidationIssue {
            severity: IssueSeverity::Error,
            path: pkg_rel.to_path_buf(),
            message:
                "package contains neither a layout JSON file in `layouts/` nor any mod directory in `mods/`"
                    .to_string(),
        });
    }

    let name = match explicit_name {
        Some(dir_name) => {
            if let Err(err) = validate_package_name(&dir_name) {
                issues.push(ValidationIssue {
                    severity: IssueSeverity::Error,
                    path: pkg_rel.to_path_buf(),
                    message: err.to_string(),
                });
            }
            dir_name
        }
        None => {
            derive_single_package_name(pkg_dir, pkg_rel, &layout_json_files, &mod_dir_names, issues)
        }
    };

    let keys_path = pkg_dir.join("keys.json");
    let keys_file = if is_symlink(&keys_path) {
        issues.push(ValidationIssue {
            severity: IssueSeverity::Error,
            path: join_rel(pkg_rel, "keys.json"),
            message: "symlinks are not allowed inside package directories".to_string(),
        });
        None
    } else if is_real_file(&keys_path) {
        let keys_rel = join_rel(pkg_rel, "keys.json");
        validate_json_object_file(&keys_path, &keys_rel, "keys.json", issues);
        Some(keys_rel)
    } else {
        None
    };

    let recipe_path = pkg_dir.join("RECIPE.md");
    let recipe_file = if is_real_file(&recipe_path) {
        Some(join_rel(pkg_rel, "RECIPE.md"))
    } else {
        issues.push(ValidationIssue {
            severity: IssueSeverity::Warning,
            path: join_rel(pkg_rel, "RECIPE.md"),
            message: "missing `RECIPE.md` documentation file".to_string(),
        });
        None
    };

    let preview_file = PREVIEW_CANDIDATES.iter().find_map(|candidate| {
        if is_real_file(&pkg_dir.join(candidate)) {
            Some(join_rel(pkg_rel, candidate))
        } else {
            None
        }
    });

    Ok(DiscoveredPackage {
        name,
        kind,
        repo_rel_path: pkg_rel.to_path_buf(),
        layout_file,
        mod_dirs,
        keys_file,
        recipe_file,
        preview_file,
    })
}

fn derive_single_package_name(
    pkg_dir: &Path,
    pkg_rel: &Path,
    layout_json_files: &[(String, PathBuf, PathBuf)],
    mod_dir_names: &[String],
    issues: &mut Vec<ValidationIssue>,
) -> String {
    if let Some((first_layout, _, _)) = layout_json_files.first()
        && let Some(stem) = Path::new(first_layout).file_stem().and_then(|s| s.to_str())
    {
        // Stem validity was already checked against the layout JSON path.
        return stem.to_string();
    }

    if mod_dir_names.len() == 1 {
        // Mod directory name validity was already checked against the mod path.
        return mod_dir_names[0].clone();
    }

    let candidate = pkg_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .and_then(|cwd| cwd.file_name().and_then(|n| n.to_str()).map(str::to_string))
        })
        .unwrap_or_else(|| "package".to_string());

    if let Err(err) = validate_package_name(&candidate) {
        issues.push(ValidationIssue {
            severity: IssueSeverity::Error,
            path: pkg_rel.to_path_buf(),
            message: err.to_string(),
        });
    }

    candidate
}

fn scan_mod_dir_hygiene(
    dir: &Path,
    rel_dir: &Path,
    issues: &mut Vec<ValidationIssue>,
) -> Result<()> {
    for (entry_name, entry_path, file_type) in read_sorted_dir_entries(dir)? {
        let entry_rel = rel_dir.join(&entry_name);
        if file_type.is_symlink() {
            issues.push(ValidationIssue {
                severity: IssueSeverity::Error,
                path: entry_rel,
                message: "symlinks are not allowed inside package directories".to_string(),
            });
            continue;
        }
        if file_type.is_dir() {
            scan_mod_dir_hygiene(&entry_path, &entry_rel, issues)?;
        } else if file_type.is_file() && herdr::is_herdr_generated_file(&entry_name) {
            issues.push(ValidationIssue {
                severity: IssueSeverity::Error,
                path: entry_rel,
                message: "Herdr-generated file must not be committed to shared repositories"
                    .to_string(),
            });
        }
    }
    Ok(())
}

fn validate_json_object_file(
    full_path: &Path,
    rel_path: &Path,
    label: &str,
    issues: &mut Vec<ValidationIssue>,
) {
    match fs::read_to_string(full_path) {
        Ok(content) => match serde_json::from_str::<Value>(&content) {
            Ok(val) if val.is_object() => {}
            Ok(_) => issues.push(ValidationIssue {
                severity: IssueSeverity::Error,
                path: rel_path.to_path_buf(),
                message: format!("{label} root must be a JSON object"),
            }),
            Err(err) => issues.push(ValidationIssue {
                severity: IssueSeverity::Error,
                path: rel_path.to_path_buf(),
                message: format!("invalid {label}: {err}"),
            }),
        },
        Err(err) => issues.push(ValidationIssue {
            severity: IssueSeverity::Error,
            path: rel_path.to_path_buf(),
            message: format!("failed to read {label}: {err}"),
        }),
    }
}

fn read_sorted_dir_entries(dir: &Path) -> Result<Vec<(String, PathBuf, fs::FileType)>> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((name, entry.path(), file_type));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

fn join_rel(prefix: &Path, child: impl AsRef<Path>) -> PathBuf {
    if prefix.as_os_str().is_empty() || prefix == Path::new(".") {
        child.as_ref().to_path_buf()
    } else {
        prefix.join(child)
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.is_dir())
        .unwrap_or(false)
}

fn is_real_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.is_file())
        .unwrap_or(false)
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_symlink())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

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
    fn discovers_single_package_layout_repo() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "layouts/acme-dash.json",
            r#"{"id":"root","type":"row","children":[]}"#,
        );
        write(
            tmp.path(),
            "mods/acme-dash/mod.json",
            r#"{"place":"none","title":"acme-dash"}"#,
        );
        write(tmp.path(), "mods/acme-dash/main.js", "export default {};");
        write(tmp.path(), "keys.json", r#"{"global":{}}"#);
        write(
            tmp.path(),
            "RECIPE.md",
            "# acme-dash\n\nTeam engineering layout.\n",
        );
        write(tmp.path(), "preview.png", "PNG");

        let discovery = discover_repo(tmp.path()).expect("discover single-package repo");
        assert_eq!(discovery.layout_kind, RepoLayoutKind::SinglePackage);
        assert!(
            discovery.issues.is_empty(),
            "issues: {:?}",
            discovery.issues
        );
        assert_eq!(discovery.packages.len(), 1);

        let pkg = &discovery.packages[0];
        assert_eq!(pkg.name, "acme-dash");
        assert_eq!(pkg.kind, PackageKind::Layout);
        assert_eq!(pkg.repo_rel_path, PathBuf::from("."));
        assert_eq!(
            pkg.layout_file,
            Some(PathBuf::from("layouts").join("acme-dash.json"))
        );
        assert_eq!(pkg.mod_dirs, vec![PathBuf::from("mods").join("acme-dash")]);
        assert_eq!(pkg.keys_file, Some(PathBuf::from("keys.json")));
        assert_eq!(pkg.recipe_file, Some(PathBuf::from("RECIPE.md")));
        assert_eq!(pkg.preview_file, Some(PathBuf::from("preview.png")));
    }

    #[test]
    fn discovers_single_package_mod_only_repo_with_link_js() {
        let tmp = TempDir::new().expect("tempdir");
        write(
            tmp.path(),
            "mods/linear-links/link.js",
            "export default function handle() {}",
        );
        write(
            tmp.path(),
            "RECIPE.md",
            "# linear-links\n\nOpens Linear issues inside Herdr.\n",
        );

        let discovery = discover_repo(tmp.path()).expect("discover mod repo");
        assert_eq!(discovery.layout_kind, RepoLayoutKind::SinglePackage);
        assert!(
            discovery.issues.is_empty(),
            "issues: {:?}",
            discovery.issues
        );
        assert_eq!(discovery.packages.len(), 1);

        let pkg = &discovery.packages[0];
        assert_eq!(pkg.name, "linear-links");
        assert_eq!(pkg.kind, PackageKind::Mod);
        assert_eq!(pkg.layout_file, None);
        assert_eq!(
            pkg.mod_dirs,
            vec![PathBuf::from("mods").join("linear-links")]
        );
    }

    #[test]
    fn discovers_multi_package_collection_repo_and_ignores_hidden_and_docs() {
        let tmp = TempDir::new().expect("tempdir");
        // Ignored folders
        write(tmp.path(), ".github/workflows/ci.yml", "name: ci");
        write(tmp.path(), ".hidden-pkg/mods/secret/main.js", "");
        write(tmp.path(), "docs/guide.md", "# Guide");
        write(tmp.path(), "README.md", "# Collection");

        // Package 1: layout package
        write(
            tmp.path(),
            "alpha-layout/layouts/alpha-layout.json",
            r#"{"id":"root","type":"block","content":{"mod":"alpha-bar"}}"#,
        );
        write(
            tmp.path(),
            "alpha-layout/mods/alpha-bar/main.js",
            "export default {};",
        );
        write(
            tmp.path(),
            "alpha-layout/RECIPE.md",
            "# Alpha Layout\n\nFirst paragraph.\n",
        );

        // Package 2: mod package (missing RECIPE.md -> warning)
        write(
            tmp.path(),
            "beta-mod/mods/beta-mod/main.js",
            "export default {};",
        );
        write(
            tmp.path(),
            "beta-mod/mods/beta-mod/mod.json",
            r#"{"place":"none"}"#,
        );

        let discovery = discover_repo(tmp.path()).expect("discover collection repo");
        assert_eq!(discovery.layout_kind, RepoLayoutKind::Collection);
        assert_eq!(discovery.packages.len(), 2);
        assert!(!discovery.has_errors(), "issues: {:?}", discovery.issues);
        assert_eq!(discovery.warning_count(), 1);
        assert_eq!(
            discovery.issues[0].path,
            PathBuf::from("beta-mod").join("RECIPE.md")
        );

        assert_eq!(discovery.packages[0].name, "alpha-layout");
        assert_eq!(discovery.packages[0].kind, PackageKind::Layout);
        assert_eq!(
            discovery.packages[0].layout_file,
            Some(
                PathBuf::from("alpha-layout")
                    .join("layouts")
                    .join("alpha-layout.json")
            )
        );

        assert_eq!(discovery.packages[1].name, "beta-mod");
        assert_eq!(discovery.packages[1].kind, PackageKind::Mod);
        assert_eq!(discovery.packages[1].recipe_file, None);
    }

    #[test]
    fn detects_leaked_herdr_generated_files_as_errors() {
        let tmp = TempDir::new().expect("tempdir");
        write(tmp.path(), "mods/panel/main.js", "export default {};");
        write(tmp.path(), "mods/panel/jsconfig.json", "{}");
        write(
            tmp.path(),
            "mods/panel/herdr.d.ts",
            "declare module 'herdr';",
        );
        write(
            tmp.path(),
            "mods/panel/nested/custom.d.ts",
            "export type Foo = string;",
        );
        write(tmp.path(), "RECIPE.md", "# panel\n\nSummary.\n");

        let discovery = discover_repo(tmp.path()).expect("discover repo");
        assert!(discovery.has_errors());
        assert_eq!(discovery.error_count(), 3);

        let error_paths: BTreeSet<PathBuf> = discovery
            .issues
            .iter()
            .filter(|i| i.severity == IssueSeverity::Error)
            .map(|i| i.path.clone())
            .collect();
        assert!(error_paths.contains(&PathBuf::from("mods").join("panel").join("jsconfig.json")));
        assert!(error_paths.contains(&PathBuf::from("mods").join("panel").join("herdr.d.ts")));
        assert!(
            error_paths.contains(
                &PathBuf::from("mods")
                    .join("panel")
                    .join("nested")
                    .join("custom.d.ts")
            )
        );
    }

    #[test]
    fn detects_invalid_json_missing_entrypoints_bad_names_and_multiple_layouts() {
        let tmp = TempDir::new().expect("tempdir");
        write(tmp.path(), "BadPkg/layouts/one.json", "{ invalid json");
        write(tmp.path(), "BadPkg/layouts/Two.json", r#"{"id":"root"}"#);
        write(tmp.path(), "BadPkg/mods/BadMod/mod.json", "not json");
        write(tmp.path(), "BadPkg/keys.json", "[1, 2, 3]");
        write(tmp.path(), "BadPkg/RECIPE.md", "# BadPkg\n\nBroken.\n");

        let discovery = discover_repo(tmp.path()).expect("discover broken repo");
        assert_eq!(discovery.layout_kind, RepoLayoutKind::Collection);
        assert!(discovery.has_errors());

        let messages: Vec<&str> = discovery
            .issues
            .iter()
            .map(|i| i.message.as_str())
            .collect();
        assert!(
            messages
                .iter()
                .any(|m| m.contains("multiple layout JSON files")),
            "expected multiple layout error in {messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("invalid layout JSON")),
            "expected invalid layout json error in {messages:?}"
        );
        assert!(
            messages.iter().any(|m| m.contains("invalid mod.json")),
            "expected invalid mod.json error in {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("missing both `main.js` and `link.js`")),
            "expected missing main.js/link.js error in {messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|m| m.contains("keys.json root must be a JSON object")),
            "expected keys.json root object error in {messages:?}"
        );
        assert!(
            messages
                .iter()
                .filter(|m| m.contains("invalid package name"))
                .count()
                >= 3,
            "expected invalid package name errors for BadPkg, Two, BadMod in {messages:?}"
        );
    }

    #[test]
    fn extracts_deduplicated_sorted_layout_mod_refs() {
        let layout: Value = serde_json::json!({
            "id": "root",
            "type": "row",
            "link_handlers": [
                "linear-links",
                "pr-sidebar",
                { "pattern": "https://github.com/*", "mod": "github-links" }
            ],
            "options": {
                "link_handlers": {
                    "jira": "jira-links"
                }
            },
            "children": [
                {
                    "id": "sidebar",
                    "type": "column",
                    "children": [
                        { "id": "spaces", "type": "block", "content": { "mod": "spaces" } },
                        { "id": "prs", "type": "block", "content": { "mod": "pr-sidebar" } }
                    ]
                },
                {
                    "id": "work",
                    "type": "block",
                    "content": { "tab": "active" }
                },
                {
                    "id": "footer",
                    "type": "block",
                    "content": { "mod": "agents" }
                }
            ]
        });

        let refs = extract_layout_mod_refs(&layout);
        assert_eq!(
            refs,
            vec![
                "agents",
                "github-links",
                "jira-links",
                "linear-links",
                "pr-sidebar",
                "spaces"
            ]
        );
    }

    #[test]
    fn reads_recipe_summary_title_and_first_paragraph() {
        let tmp = TempDir::new().expect("tempdir");
        let recipe = tmp.path().join("RECIPE.md");
        fs::write(
            &recipe,
            "\n# PR Sidebar\n\nShows open pull requests\nwith live CI checks.\n\n## What you see\n\nMore details.\n",
        )
        .expect("write recipe");

        let summary = read_recipe_summary(&recipe).expect("summary");
        assert_eq!(
            summary,
            "PR Sidebar — Shows open pull requests with live CI checks."
        );

        let heading_only = tmp.path().join("HEADING_ONLY.md");
        fs::write(&heading_only, "# Only Title\n").expect("write heading only");
        assert_eq!(
            read_recipe_summary(&heading_only).as_deref(),
            Some("Only Title")
        );

        let empty = tmp.path().join("EMPTY.md");
        fs::write(&empty, "   \n\n").expect("write empty");
        assert_eq!(read_recipe_summary(&empty), None);
        assert_eq!(read_recipe_summary(&tmp.path().join("MISSING.md")), None);
    }

    #[test]
    fn repo_init_scaffolds_pass_discovery_with_zero_issues() {
        use crate::cli::RepoInitKind;
        use crate::commands::repo_init;

        let collection = TempDir::new().expect("tempdir");
        repo_init::run(
            collection.path(),
            RepoInitKind::Collection,
            Some("acme-herdr"),
            true,
            true,
            false,
            false,
        )
        .expect("init collection");
        let disc = discover_repo(collection.path()).expect("discover collection");
        assert_eq!(disc.layout_kind, RepoLayoutKind::Collection);
        assert_eq!(disc.packages.len(), 1);
        assert!(disc.issues.is_empty(), "issues: {:?}", disc.issues);

        let layout = TempDir::new().expect("tempdir");
        repo_init::run(
            layout.path(),
            RepoInitKind::Layout,
            Some("acme-dash"),
            false,
            true,
            false,
            false,
        )
        .expect("init layout");
        let disc = discover_repo(layout.path()).expect("discover layout");
        assert_eq!(disc.layout_kind, RepoLayoutKind::SinglePackage);
        assert_eq!(disc.packages.len(), 1);
        assert_eq!(disc.packages[0].kind, PackageKind::Layout);
        assert!(disc.issues.is_empty(), "issues: {:?}", disc.issues);

        let mod_repo = TempDir::new().expect("tempdir");
        repo_init::run(
            mod_repo.path(),
            RepoInitKind::Mod,
            Some("pr-badge"),
            false,
            true,
            false,
            false,
        )
        .expect("init mod");
        let disc = discover_repo(mod_repo.path()).expect("discover mod");
        assert_eq!(disc.layout_kind, RepoLayoutKind::SinglePackage);
        assert_eq!(disc.packages.len(), 1);
        assert_eq!(disc.packages[0].kind, PackageKind::Mod);
        assert!(disc.issues.is_empty(), "issues: {:?}", disc.issues);
    }

    #[cfg(unix)]
    #[test]
    fn discovery_flags_symlinks_inside_package_dirs() {
        use std::os::unix::fs::symlink;

        let tmp = TempDir::new().expect("tempdir");
        write(tmp.path(), "mods/panel/main.js", "export default {};");
        write(tmp.path(), "RECIPE.md", "# panel\n\nSummary.\n");
        let outside = tmp.path().join("outside.txt");
        fs::write(&outside, "secret").expect("write outside");
        symlink(
            &outside,
            tmp.path().join("mods").join("panel").join("escape.js"),
        )
        .expect("symlink");

        let disc = discover_repo(tmp.path()).expect("discover");
        assert!(disc.has_errors());
        assert!(
            disc.issues
                .iter()
                .any(|i| i.severity == IssueSeverity::Error && i.message.contains("symlinks")),
            "expected symlink error: {:?}",
            disc.issues
        );
    }
    #[test]
    fn add_nested_package_finds_deep_folder_and_rejects_unsafe_paths() {
        let tmp = TempDir::new().expect("tempdir");
        let root = tmp.path();
        write(root, "herdr/skillshare/layouts/skillshare.json", "{}");
        write(root, "herdr/skillshare/RECIPE.md", "# Skillshare\n");
        write(root, "docs/readme.md", "x");

        // Ordinary discovery cannot see it.
        let mut found = discover_repo(root).expect("discover");
        assert!(found.packages.is_empty());

        let pkg = add_nested_package(root, Path::new("herdr/skillshare"), &mut found)
            .expect("lookup")
            .expect("package");
        assert_eq!(pkg.name, "skillshare");
        assert_eq!(pkg.repo_rel_path, PathBuf::from("herdr/skillshare"));
        assert_eq!(found.packages.len(), 1);

        // Asking again does not duplicate it.
        add_nested_package(root, Path::new("herdr/skillshare"), &mut found).expect("again");
        assert_eq!(found.packages.len(), 1);

        // Not a package folder, missing, absolute, parent-escaping and hidden paths are refused.
        for bad in [
            "docs",
            "nope/missing",
            "/etc",
            "../x",
            "herdr/../docs",
            ".git/x",
            "",
        ] {
            assert!(
                add_nested_package(root, Path::new(bad), &mut found)
                    .expect("no error")
                    .is_none(),
                "should refuse {bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn add_nested_package_refuses_symlinked_folders() {
        let tmp = TempDir::new().expect("tempdir");
        let outside = TempDir::new().expect("outside");
        write(outside.path(), "layouts/evil.json", "{}");
        std::os::unix::fs::symlink(outside.path(), tmp.path().join("link")).expect("symlink");
        let mut found = discover_repo(tmp.path()).expect("discover");
        assert!(
            add_nested_package(tmp.path(), Path::new("link"), &mut found)
                .expect("no error")
                .is_none()
        );
    }
}
