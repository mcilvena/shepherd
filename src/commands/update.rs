//! `shepherd update [package] [--all]`: safe, audited, snapshot-protected package updates.

use crate::style;
use anstream::{eprint, eprintln, println};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::allowlist;
use crate::audit;
use crate::backup::{self, SnapshotInfo};
use crate::commands::inspect::capability_label;
use crate::commands::list::package_issues;
use crate::commands::repo::short_sha;
use crate::commands::scratch::ScratchDir;
use crate::config;
use crate::discovery::{self, IssueSeverity, RepoDiscovery};
use crate::drift;
use crate::error::{Result, ShepherdError};
use crate::git::{self, GitClient};
use crate::herdr::{self, ShippedInventory};
use crate::keys::{self, KeysMergePlan};
use crate::lockfile;
use crate::model::{
    CapabilityFinding, CapabilityKind, Config, DiscoveredPackage, InstalledRecord, Lockfile,
    ManagedFile, ManagedKeyBinding, PackageKind,
};
use crate::paths::AppPaths;
use crate::rewrite::{self, RenamePlan};
use crate::staging::{self, StagedInstall};

/// Options controlling `shepherd update`.
#[derive(Debug, Clone, Default)]
pub struct UpdateOptions<'a> {
    pub package: Option<&'a str>,
    pub all: bool,
    pub force: bool,
    pub dry_run: bool,
    pub skip_check: bool,
    pub yes: bool,
    pub json_output: bool,
}

/// Outcome of updating a single package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    Updated,
    WouldUpdate,
    UpToDate,
}

/// Per-package update result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageUpdateResult {
    pub name: String,
    pub installed_as: String,
    pub kind: PackageKind,
    pub status: UpdateStatus,
    pub old_commit_sha: String,
    pub new_commit_sha: String,
    pub new_capabilities: Vec<CapabilityKind>,
    pub files_added: Vec<PathBuf>,
    pub files_updated: Vec<PathBuf>,
    pub files_removed: Vec<PathBuf>,
    pub keys_added: Vec<ManagedKeyBinding>,
    pub keys_removed: Vec<ManagedKeyBinding>,
    pub dependencies_installed: Vec<String>,
    pub dependencies_pruned: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<PathBuf>,
    pub warnings: Vec<String>,
}

/// Full report returned by `shepherd update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateReport {
    pub dry_run: bool,
    pub check_skipped: bool,
    pub force: bool,
    pub updated: usize,
    pub up_to_date: usize,
    pub packages: Vec<PackageUpdateResult>,
}

/// Execute `shepherd update`.
pub fn run(paths: &AppPaths, opts: UpdateOptions<'_>) -> Result<()> {
    let report = update_packages(paths, &opts)?;
    if opts.json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }
    Ok(())
}

struct SourceCheckout {
    repo_root: PathBuf,
    discovery: RepoDiscovery,
    commit_sha: String,
    _scratch: Option<ScratchDir>,
}

struct PlannedDep {
    pkg: DiscoveredPackage,
    rename_plan: RenamePlan,
    installed_as: String,
    findings: Vec<CapabilityFinding>,
    caps: Vec<CapabilityKind>,
    keys_plan: Option<KeysMergePlan>,
}

/// Mutable bookkeeping used to undo a partially applied update.
#[derive(Default)]
struct ApplyState {
    committed_dep_files: Vec<PathBuf>,
    applied_dep_keys: Vec<ManagedKeyBinding>,
    new_primary_files: Vec<PathBuf>,
    applied_primary_keys: Vec<ManagedKeyBinding>,
}

struct Ctx<'a> {
    paths: &'a AppPaths,
    cfg: &'a Config,
    shipped: &'a ShippedInventory,
    opts: &'a UpdateOptions<'a>,
}

/// Validate arguments, then update one or all installed packages.
pub fn update_packages(paths: &AppPaths, opts: &UpdateOptions<'_>) -> Result<UpdateReport> {
    match (opts.package.is_some(), opts.all) {
        (true, true) => {
            return Err(ShepherdError::ValidationFailed {
                target: "update".to_string(),
                details: "pass either <package> or --all, not both".to_string(),
            });
        }
        (false, false) => {
            return Err(ShepherdError::ValidationFailed {
                target: "update".to_string(),
                details: "specify a <package> to update or pass --all".to_string(),
            });
        }
        _ => {}
    }

    if !paths.herdr_home.is_dir() {
        return Err(ShepherdError::HerdrHomeNotFound(paths.herdr_home.clone()));
    }

    let cfg = config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;
    let shipped = if paths.installed_json().is_file() {
        ShippedInventory::load(&paths.installed_json())?
    } else {
        ShippedInventory::default()
    };
    let mut lock = lockfile::load(&paths.lock_file())?;

    let targets: Vec<(String, PackageKind)> = if let Some(query) = opts.package {
        let rec = drift::resolve_installed_record(&lock, query)?;
        vec![(rec.installed_as.clone(), rec.kind)]
    } else {
        lock.installed
            .iter()
            .map(|r| (r.installed_as.clone(), r.kind))
            .collect()
    };

    let ctx = Ctx {
        paths,
        cfg: &cfg,
        shipped: &shipped,
        opts,
    };

    let mut packages = Vec::new();
    for (installed_as, kind) in targets {
        if lock.find(&installed_as, kind).is_none() {
            continue; // pruned earlier in this run
        }
        packages.push(update_one(&ctx, &mut lock, &installed_as, kind)?);
    }

    let updated = packages
        .iter()
        .filter(|p| p.status != UpdateStatus::UpToDate)
        .count();
    Ok(UpdateReport {
        dry_run: opts.dry_run,
        check_skipped: opts.skip_check,
        force: opts.force,
        updated,
        up_to_date: packages.len() - updated,
        packages,
    })
}

fn looks_like_commit_sha(s: &str) -> bool {
    (7..=64).contains(&s.len()) && s.chars().all(|c| c.is_ascii_hexdigit())
}

fn scratch_checkout(remote: &str, cfg: &Config, git_ref: Option<&str>) -> Result<SourceCheckout> {
    let resolved = git::expand_remote(
        remote,
        cfg.effective_github_host(),
        cfg.effective_git_protocol(),
    );
    let scratch = ScratchDir::new("update")?;
    let repo_root = scratch.path().join("repo");
    GitClient::clone_repo(&resolved, &repo_root, git_ref)?;
    let discovery = discovery::discover_repo(&repo_root)?;
    let commit_sha = GitClient::head_sha(&repo_root)?;
    Ok(SourceCheckout {
        repo_root,
        discovery,
        commit_sha,
        _scratch: Some(scratch),
    })
}

fn resolve_source(paths: &AppPaths, cfg: &Config, rec: &InstalledRecord) -> Result<SourceCheckout> {
    let mut checkout = resolve_source_inner(paths, cfg, rec)?;
    // Packages published deeper than discovery scans (gallery entries like `herdr/skillshare`)
    // are found again from the path recorded at install time.
    if rec.repo_rel_path.components().count() > 1 {
        discovery::add_nested_package(
            &checkout.repo_root,
            &rec.repo_rel_path,
            &mut checkout.discovery,
        )?;
    }
    Ok(checkout)
}

fn resolve_source_inner(
    paths: &AppPaths,
    cfg: &Config,
    rec: &InstalledRecord,
) -> Result<SourceCheckout> {
    let tracked = rec.tracked_ref.as_deref();
    let Some(source) = cfg.repos.iter().find(|r| r.alias == rec.repo_alias) else {
        // Ad-hoc remote or local path recorded verbatim.
        allowlist::check_remote_allowed(&rec.repo_alias, cfg)?;
        return scratch_checkout(&rec.repo_alias, cfg, tracked);
    };
    allowlist::check_remote_allowed(&source.remote, cfg)?;

    let cache = GitClient::repo_dir(paths.repos_cache_dir(), &source.alias)?;
    let cache_present = cache.join(".git").exists();
    let cache_branch = if cache_present {
        GitClient::current_branch(&cache).ok().flatten()
    } else {
        None
    };
    let follows_cache = match tracked {
        None => true,
        Some(r) => {
            !looks_like_commit_sha(r)
                && (source.default_ref.as_deref() == Some(r) || cache_branch.as_deref() == Some(r))
        }
    };

    if !follows_cache {
        // Pinned ref/SHA: never mutate the shared cache branch.
        return scratch_checkout(&source.remote, cfg, tracked);
    }
    if !cache_present {
        return Err(ShepherdError::RepoNotCached {
            alias: source.alias.clone(),
        });
    }
    let commit_sha = GitClient::sync_repo(&cache, tracked)?;
    let discovery = discovery::discover_repo(&cache)?;
    Ok(SourceCheckout {
        repo_root: cache,
        discovery,
        commit_sha,
        _scratch: None,
    })
}

fn is_generated(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(herdr::is_herdr_generated_file)
}

fn owned_mod_name(rel: &Path) -> Option<String> {
    let mut comps = rel.components();
    let first = comps.next()?;
    let second = comps.next()?;
    comps.next()?; // must be a file inside the mod dir
    if first.as_os_str() == "mods"
        && let Component::Normal(name) = second
    {
        return name.to_str().map(str::to_string);
    }
    None
}

fn owned_layout_name(rel: &Path) -> Option<String> {
    let mut comps = rel.components();
    let first = comps.next()?;
    let second = comps.next()?;
    if comps.next().is_some() || first.as_os_str() != "layouts" {
        return None;
    }
    let p = Path::new(second.as_os_str());
    if p.extension().and_then(|e| e.to_str()) == Some("json") {
        return p.file_stem().and_then(|s| s.to_str()).map(str::to_string);
    }
    None
}

fn scan_existing_layouts(layouts_dir: &Path) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let entries = match fs::read_dir(layouts_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(names),
        Err(err) => return Err(err.into()),
    };
    for entry in entries {
        let name = entry?.file_name();
        let path = Path::new(&name);
        let is_json = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        if is_json && let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            names.insert(stem.to_string());
        }
    }
    Ok(names)
}

fn scan_existing_mods(mods_dir: &Path) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let entries = match fs::read_dir(mods_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(names),
        Err(err) => return Err(err.into()),
    };
    for entry in entries {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if !name.is_empty() && !name.starts_with('.') {
            names.insert(name);
        }
    }
    Ok(names)
}

fn ensure_no_discovery_errors(discovery: &RepoDiscovery, pkg: &DiscoveredPackage) -> Result<()> {
    let errors: Vec<String> = package_issues(discovery, pkg)
        .into_iter()
        .filter(|issue| issue.severity == IssueSeverity::Error)
        .map(|issue| format!("{}: {}", issue.path.display(), issue.message))
        .collect();
    if !errors.is_empty() {
        return Err(ShepherdError::ValidationFailed {
            target: pkg.name.clone(),
            details: format!(
                "package has {} discovery error(s): {}",
                errors.len(),
                errors.join("; ")
            ),
        });
    }
    Ok(())
}

fn compute_installed_as(pkg: &DiscoveredPackage, plan: &RenamePlan) -> Result<String> {
    let bad = |details: String| ShepherdError::ValidationFailed {
        target: pkg.name.clone(),
        details,
    };
    match pkg.kind {
        PackageKind::Layout => {
            let layout_file = pkg
                .layout_file
                .as_deref()
                .ok_or_else(|| bad("layout package is missing a layout JSON file".to_string()))?;
            let orig = layout_file
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| {
                    bad(format!(
                        "invalid layout filename: {}",
                        layout_file.display()
                    ))
                })?;
            Ok(plan.target_layout_name(orig).to_string())
        }
        PackageKind::Mod => {
            let mod_dir = pkg
                .mod_dirs
                .first()
                .ok_or_else(|| bad("mod package is missing a mod directory".to_string()))?;
            let orig = mod_dir
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| bad(format!("invalid mod directory: {}", mod_dir.display())))?;
            Ok(plan.target_mod_name(orig).to_string())
        }
    }
}

fn find_sibling_mod_package<'a>(
    discovery: &'a RepoDiscovery,
    primary_rel_path: &Path,
    mod_name: &str,
) -> Option<&'a DiscoveredPackage> {
    discovery.packages.iter().find(|other| {
        other.repo_rel_path != primary_rel_path
            && other.kind == PackageKind::Mod
            && other.mod_dirs.len() == 1
            && other.mod_dirs[0].file_name().and_then(|n| n.to_str()) == Some(mod_name)
    })
}

fn plan_keys(
    paths: &AppPaths,
    repo_root: &Path,
    pkg: &DiscoveredPackage,
    rename_plan: &RenamePlan,
) -> Result<Option<KeysMergePlan>> {
    let Some(keys_rel) = &pkg.keys_file else {
        return Ok(None);
    };
    let layout_rename = rename_plan
        .layout_rename
        .as_ref()
        .map(|(old, new)| (old.as_str(), new.as_str()));
    Ok(Some(keys::plan_merge(
        &paths.keys_json(),
        &repo_root.join(keys_rel),
        layout_rename,
        &rename_plan.mod_renames,
    )?))
}

/// Net `keys.json` change for the primary package.
struct KeyDelta {
    /// Bindings to be added (including replacements of obsolete managed bindings).
    additions: Vec<ManagedKeyBinding>,
    /// Old managed bindings no longer produced by the new version.
    to_remove: Vec<ManagedKeyBinding>,
    /// Additions the user has not previously approved (not in the old record).
    newly_added: Vec<ManagedKeyBinding>,
}

fn compute_key_delta(rec: &InstalledRecord, plan: Option<&KeysMergePlan>) -> KeyDelta {
    let Some(plan) = plan else {
        return KeyDelta {
            additions: Vec::new(),
            to_remove: rec.key_bindings.clone(),
            newly_added: Vec::new(),
        };
    };
    let mut additions = plan.additions.clone();
    for c in &plan.conflicts {
        let replaces_old = rec
            .key_bindings
            .iter()
            .any(|b| b.section == c.section && b.key == c.key && b.action == c.existing_action);
        if replaces_old {
            additions.push(ManagedKeyBinding {
                section: c.section.clone(),
                key: c.key.clone(),
                action: c.package_action.clone(),
            });
        }
    }
    let mut keep: Vec<&ManagedKeyBinding> = additions.iter().collect();
    keep.extend(plan.already_present.iter());
    let to_remove = rec
        .key_bindings
        .iter()
        .filter(|b| !keep.contains(b))
        .cloned()
        .collect();
    let newly_added = additions
        .iter()
        .filter(|b| !rec.key_bindings.contains(b))
        .cloned()
        .collect();
    KeyDelta {
        additions,
        to_remove,
        newly_added,
    }
}

#[allow(clippy::too_many_lines)]
fn update_one(
    ctx: &Ctx<'_>,
    lock: &mut Lockfile,
    installed_as: &str,
    kind: PackageKind,
) -> Result<PackageUpdateResult> {
    let paths = ctx.paths;
    let opts = ctx.opts;
    let shipped = ctx.shipped;
    let rec = lock.find(installed_as, kind).cloned().ok_or_else(|| {
        ShepherdError::PackageNotInstalled {
            package: installed_as.to_string(),
        }
    })?;

    match rec.kind {
        PackageKind::Layout if shipped.is_shipped_layout(&rec.installed_as) => {
            return Err(ShepherdError::ShippedAssetProtected {
                kind: "layout".to_string(),
                name: rec.installed_as.clone(),
            });
        }
        PackageKind::Mod if shipped.is_shipped_mod(&rec.installed_as) => {
            return Err(ShepherdError::ShippedAssetProtected {
                kind: "mod".to_string(),
                name: rec.installed_as.clone(),
            });
        }
        _ => {}
    }

    let src = resolve_source(paths, ctx.cfg, &rec)?;
    let mut result = PackageUpdateResult {
        name: rec.name.clone(),
        installed_as: rec.installed_as.clone(),
        kind: rec.kind,
        status: UpdateStatus::UpToDate,
        old_commit_sha: rec.commit_sha.clone(),
        new_commit_sha: src.commit_sha.clone(),
        new_capabilities: Vec::new(),
        files_added: Vec::new(),
        files_updated: Vec::new(),
        files_removed: Vec::new(),
        keys_added: Vec::new(),
        keys_removed: Vec::new(),
        dependencies_installed: Vec::new(),
        dependencies_pruned: Vec::new(),
        snapshot: None,
        warnings: Vec::new(),
    };
    if src.commit_sha == rec.commit_sha {
        return Ok(result);
    }

    // Drift protection.
    let drift = drift::detect_drift(&paths.herdr_home, &rec)?;
    if !drift.is_clean() && !opts.force {
        return Err(ShepherdError::LocalModifications {
            name: rec.installed_as.clone(),
            paths: drift.drifted_paths(),
        });
    }
    let untracked: Vec<PathBuf> = drift
        .files
        .iter()
        .filter(|f| f.kind == drift::DriftKind::Untracked)
        .map(|f| f.relative_path.clone())
        .collect();

    // Re-discover the package at the new commit.
    let pkg = src
        .discovery
        .packages
        .iter()
        .find(|p| p.name == rec.name && p.kind == rec.kind)
        .cloned()
        .ok_or_else(|| ShepherdError::PackageNotFound {
            package: rec.name.clone(),
            repo: format!("'{}' at {}", rec.repo_alias, short_sha(&src.commit_sha)),
            available: String::new(),
        })?;
    ensure_no_discovery_errors(&src.discovery, &pkg)?;

    // Local name planning: ignore paths this package already owns when checking collisions.
    let owned_paths: BTreeSet<PathBuf> =
        rec.files.iter().map(|f| f.relative_path.clone()).collect();
    let owned_mods: BTreeSet<String> = owned_paths
        .iter()
        .filter_map(|p| owned_mod_name(p))
        .collect();
    let owned_layouts: BTreeSet<String> = owned_paths
        .iter()
        .filter_map(|p| owned_layout_name(p))
        .collect();

    let mut existing_layouts = scan_existing_layouts(&paths.layouts_dir())?;
    existing_layouts.retain(|n| !owned_layouts.contains(n));
    let mut existing_mods = scan_existing_mods(&paths.mods_dir())?;
    existing_mods.retain(|n| !owned_mods.contains(n));

    let install_as = (rec.installed_as != rec.name).then_some(rec.installed_as.as_str());
    let rename_plan =
        rewrite::plan_renames(&pkg, install_as, shipped, &existing_layouts, &existing_mods)?;
    let new_installed_as = compute_installed_as(&pkg, &rename_plan)?;
    if new_installed_as != rec.installed_as {
        return Err(ShepherdError::ValidationFailed {
            target: rec.installed_as.clone(),
            details: format!(
                "updated package would install as '{new_installed_as}' instead of '{}'",
                rec.installed_as
            ),
        });
    }

    // Resolve layout sibling dependencies.
    let mut planned_mods = existing_mods.clone();
    for mod_dir in &pkg.mod_dirs {
        if let Some(orig) = mod_dir.file_name().and_then(|n| n.to_str()) {
            planned_mods.insert(rename_plan.target_mod_name(orig).to_string());
        }
    }
    let mut new_dependencies: Vec<String> = Vec::new();
    let mut auto_deps: Vec<PlannedDep> = Vec::new();
    if let Some(layout_rel) = &pkg.layout_file {
        let raw_layout = fs::read_to_string(src.repo_root.join(layout_rel))?;
        let layout_json: Value = serde_json::from_str(&raw_layout)?;
        let bundled: BTreeSet<&str> = pkg
            .mod_dirs
            .iter()
            .filter_map(|d| d.file_name().and_then(|n| n.to_str()))
            .collect();
        for mod_ref in discovery::extract_layout_mod_refs(&layout_json) {
            if bundled.contains(mod_ref.as_str()) || shipped.is_shipped_mod(&mod_ref) {
                continue;
            }
            if existing_mods.contains(&mod_ref) {
                if lock.find(&mod_ref, PackageKind::Mod).is_some() {
                    new_dependencies.push(mod_ref);
                }
                continue;
            }
            let Some(sibling) =
                find_sibling_mod_package(&src.discovery, &pkg.repo_rel_path, &mod_ref)
            else {
                return Err(ShepherdError::ValidationFailed {
                    target: pkg.name.clone(),
                    details: format!(
                        "layout references unknown mod '{mod_ref}' (not bundled, not shipped with \
                         Herdr, not installed locally, and not found as a standalone mod package \
                         in '{}')",
                        rec.repo_alias
                    ),
                });
            };
            ensure_no_discovery_errors(&src.discovery, sibling)?;
            let dep_plan =
                rewrite::plan_renames(sibling, None, shipped, &existing_layouts, &planned_mods)?;
            let dep_installed_as = compute_installed_as(sibling, &dep_plan)?;
            if lock.find(&dep_installed_as, PackageKind::Mod).is_some() {
                return Err(ShepherdError::Collision {
                    kind: "mod".to_string(),
                    name: dep_installed_as,
                });
            }
            let findings = audit::audit_package(&src.repo_root, sibling)?;
            let caps = audit::unique_capabilities(&findings);
            let keys_plan = plan_keys(paths, &src.repo_root, sibling, &dep_plan)?;
            planned_mods.insert(dep_installed_as.clone());
            new_dependencies.push(dep_installed_as.clone());
            auto_deps.push(PlannedDep {
                pkg: sibling.clone(),
                rename_plan: dep_plan,
                installed_as: dep_installed_as,
                findings,
                caps,
                keys_plan,
            });
        }
    }

    // Capability audit + capability diff.
    let findings = audit::audit_package(&src.repo_root, &pkg)?;
    let caps = audit::unique_capabilities(&findings);
    let mut new_caps: Vec<CapabilityKind> = caps
        .iter()
        .copied()
        .filter(|c| !rec.audited_capabilities.contains(c))
        .collect();
    let mut prompt_findings: Vec<CapabilityFinding> = findings
        .iter()
        .filter(|f| new_caps.contains(&f.kind))
        .cloned()
        .collect();
    for dep in &auto_deps {
        for c in &dep.caps {
            if !new_caps.contains(c) {
                new_caps.push(*c);
            }
        }
        prompt_findings.extend(dep.findings.iter().cloned());
    }

    let keys_plan = plan_keys(paths, &src.repo_root, &pkg, &rename_plan)?;
    let key_delta = compute_key_delta(&rec, keys_plan.as_ref());
    let mut all_new_keys = key_delta.newly_added.clone();
    for dep in &auto_deps {
        if let Some(kp) = &dep.keys_plan {
            all_new_keys.extend(kp.additions.iter().cloned());
        }
    }

    if !opts.dry_run && !opts.yes {
        if !new_caps.is_empty() {
            confirm_capabilities(&rec.installed_as, &prompt_findings, opts.json_output)?;
        }
        if !all_new_keys.is_empty() {
            confirm_keys_merge(&paths.keys_json(), &all_new_keys, opts.json_output)?;
        }
    }

    // Stage and validate.
    let empty_external = BTreeMap::new();
    let mut staged_deps: Vec<StagedInstall> = Vec::new();
    for dep in &auto_deps {
        let staged =
            staging::stage_package(&src.repo_root, &dep.pkg, &dep.rename_plan, &empty_external)?;
        if !opts.skip_check {
            staging::check_staged_mods(&staged)?;
        }
        staged_deps.push(staged);
    }
    let staged = staging::stage_package(&src.repo_root, &pkg, &rename_plan, &empty_external)?;
    if !opts.skip_check {
        staging::check_staged_mods(&staged)?;
    }

    // Classify file changes.
    let old_sha: BTreeMap<&Path, &str> = rec
        .files
        .iter()
        .map(|f| (f.relative_path.as_path(), f.sha256.as_str()))
        .collect();
    let new_files: BTreeSet<PathBuf> = staged
        .staged_files
        .iter()
        .filter(|p| !is_generated(p))
        .cloned()
        .collect();
    for rel in &new_files {
        match old_sha.get(rel.as_path()) {
            None => result.files_added.push(rel.clone()),
            Some(old) => {
                let new = lockfile::sha256_file(&staged.root().join(rel))?;
                if new != *old {
                    result.files_updated.push(rel.clone());
                }
            }
        }
    }
    result.files_removed = owned_paths
        .iter()
        .filter(|p| !new_files.contains(*p))
        .cloned()
        .collect();
    result.new_capabilities = new_caps;
    result.keys_added = {
        let mut k = key_delta.additions.clone();
        for dep in &auto_deps {
            if let Some(kp) = &dep.keys_plan {
                k.extend(kp.additions.iter().cloned());
            }
        }
        k
    };
    result.keys_removed = key_delta.to_remove.clone();
    result.dependencies_installed = auto_deps.iter().map(|d| d.installed_as.clone()).collect();
    let dropped_deps: Vec<String> = rec
        .dependencies
        .iter()
        .filter(|d| !new_dependencies.contains(d))
        .cloned()
        .collect();

    if opts.dry_run {
        result.status = UpdateStatus::WouldUpdate;
        result.dependencies_pruned = dropped_deps;
        return Ok(result);
    }

    // ---- Apply (snapshot first, automatic rollback on failure) ----
    let backups = paths.backups_dir();
    let extra: Vec<PathBuf> = if opts.force {
        untracked.clone()
    } else {
        Vec::new()
    };
    let reason = if opts.force { "force-update" } else { "update" };
    let snapshot = backup::create_snapshot(&backups, &paths.herdr_home, &rec, &extra, reason)?;
    result.snapshot = Some(snapshot.dir.clone());

    let old_lock = lock.clone();
    let mut state = ApplyState::default();
    let outcome = apply_update(
        ctx,
        lock,
        &rec,
        &src,
        &pkg,
        &rename_plan,
        &staged,
        &auto_deps,
        &staged_deps,
        &new_dependencies,
        &caps,
        &key_delta,
        keys_plan.as_ref(),
        &owned_paths,
        &untracked,
        &mut state,
    );
    if let Err(err) = outcome {
        rollback_failed_update(ctx, &rec, &snapshot, &state);
        *lock = old_lock;
        let _ = lockfile::save(&paths.lock_file(), lock);
        return Err(err);
    }

    // Prune orphaned implicit dependencies dropped by the new layout (best effort).
    for dep in dropped_deps {
        match prune_dependency(ctx, lock, &dep) {
            Ok(true) => result.dependencies_pruned.push(dep),
            Ok(false) => {}
            Err(err) => result
                .warnings
                .push(format!("could not prune dependency '{dep}': {err}")),
        }
    }

    result.status = UpdateStatus::Updated;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn apply_update(
    ctx: &Ctx<'_>,
    lock: &mut Lockfile,
    rec: &InstalledRecord,
    src: &SourceCheckout,
    pkg: &DiscoveredPackage,
    rename_plan: &RenamePlan,
    staged: &StagedInstall,
    auto_deps: &[PlannedDep],
    staged_deps: &[StagedInstall],
    new_dependencies: &[String],
    caps: &[CapabilityKind],
    key_delta: &KeyDelta,
    keys_plan_input: Option<&KeysMergePlan>,
    owned_paths: &BTreeSet<PathBuf>,
    untracked: &[PathBuf],
    state: &mut ApplyState,
) -> Result<()> {
    let paths = ctx.paths;
    let home = &paths.herdr_home;
    let backups = paths.backups_dir();

    // New sibling dependencies first.
    for (dep, dep_staged) in auto_deps.iter().zip(staged_deps) {
        let files = staging::commit_staged(dep_staged, home)?;
        state.committed_dep_files.extend(files.iter().cloned());
        let applied = match &dep.keys_plan {
            Some(plan) if !plan.additions.is_empty() => {
                keys::apply_merge(&paths.keys_json(), &backups, plan)?
            }
            _ => Vec::new(),
        };
        state.applied_dep_keys.extend(applied.iter().cloned());
        lock.upsert(InstalledRecord {
            name: dep.pkg.name.clone(),
            installed_as: dep.installed_as.clone(),
            kind: dep.pkg.kind,
            repo_alias: rec.repo_alias.clone(),
            repo_rel_path: dep.pkg.repo_rel_path.clone(),
            commit_sha: src.commit_sha.clone(),
            tracked_ref: rec.tracked_ref.clone(),
            explicit: false,
            dependencies: Vec::new(),
            audited_capabilities: dep.caps.clone(),
            files: lockfile::collect_managed_files(home, &files)?,
            key_bindings: applied,
        });
    }

    // Primary package files.
    let mut owned = owned_paths.clone();
    if ctx.opts.force {
        owned.extend(untracked.iter().cloned());
    }
    let new_files = staging::commit_staged_update(staged, home, &owned)?;
    state.new_primary_files = new_files.clone();
    let new_set: BTreeSet<&PathBuf> = new_files.iter().collect();

    // Remove stale files from the old version (and untracked files when forced).
    let mut stale: Vec<PathBuf> = owned_paths
        .iter()
        .filter(|p| !new_set.contains(p))
        .cloned()
        .collect();
    if ctx.opts.force {
        stale.extend(untracked.iter().filter(|p| !new_set.contains(p)).cloned());
    }
    remove_stale_files(paths, &stale, &new_files)?;

    // Reconcile keys.json.
    keys::remove_managed(&paths.keys_json(), &backups, &key_delta.to_remove)?;
    let mut managed_keys: Vec<ManagedKeyBinding> = Vec::new();
    if keys_plan_input.is_some() {
        let keys_rel = pkg
            .keys_file
            .as_ref()
            .ok_or_else(|| ShepherdError::ValidationFailed {
                target: pkg.name.clone(),
                details: "keys plan without keys file".to_string(),
            })?;
        let layout_rename = rename_plan
            .layout_rename
            .as_ref()
            .map(|(o, n)| (o.as_str(), n.as_str()));
        let fresh = keys::plan_merge(
            &paths.keys_json(),
            &src.repo_root.join(keys_rel),
            layout_rename,
            &rename_plan.mod_renames,
        )?;
        let applied = keys::apply_merge(&paths.keys_json(), &backups, &fresh)?;
        managed_keys.extend(applied);
        managed_keys.extend(
            fresh
                .already_present
                .iter()
                .filter(|b| rec.key_bindings.contains(b))
                .cloned(),
        );
    }
    state.applied_primary_keys = managed_keys.clone();

    lock.upsert(InstalledRecord {
        name: rec.name.clone(),
        installed_as: rec.installed_as.clone(),
        kind: rec.kind,
        repo_alias: rec.repo_alias.clone(),
        repo_rel_path: pkg.repo_rel_path.clone(),
        commit_sha: src.commit_sha.clone(),
        tracked_ref: rec.tracked_ref.clone(),
        explicit: rec.explicit,
        dependencies: new_dependencies.to_vec(),
        audited_capabilities: caps.to_vec(),
        files: lockfile::collect_managed_files(home, &new_files)?,
        key_bindings: managed_keys,
    });
    lockfile::save(&paths.lock_file(), lock)?;
    Ok(())
}

fn remove_stale_files(paths: &AppPaths, stale: &[PathBuf], new_files: &[PathBuf]) -> Result<()> {
    let home = &paths.herdr_home;
    let mut mod_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    for rel in stale {
        let full = home.join(rel);
        match fs::remove_file(&full) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        if let Some(name) = owned_mod_name(rel) {
            mod_dirs.insert(PathBuf::from("mods").join(name));
        }
        let mut parent = full.parent();
        while let Some(dir) = parent {
            if dir == paths.mods_dir() || dir == paths.layouts_dir() || dir == *home {
                break;
            }
            if fs::remove_dir(dir).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }
    for mod_rel in mod_dirs {
        if new_files.iter().any(|f| f.starts_with(&mod_rel)) {
            continue;
        }
        remove_dir_if_only_generated(&home.join(mod_rel));
    }
    Ok(())
}

/// Remove `dir` if it holds nothing but empty directories and Herdr-generated files.
fn remove_dir_if_only_generated(dir: &Path) {
    fn only_generated(dir: &Path) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                return false;
            };
            if ft.is_dir() {
                if !only_generated(&entry.path()) {
                    return false;
                }
            } else if !(ft.is_file() && is_generated(&entry.path())) {
                return false;
            }
        }
        true
    }
    if dir.is_dir() && only_generated(dir) {
        let _ = fs::remove_dir_all(dir);
    }
}

fn rollback_failed_update(
    ctx: &Ctx<'_>,
    rec: &InstalledRecord,
    snapshot: &SnapshotInfo,
    state: &ApplyState,
) {
    let paths = ctx.paths;
    let backups = paths.backups_dir();

    // Undo newly installed sibling dependencies.
    if !state.applied_dep_keys.is_empty() {
        let _ = keys::remove_managed(&paths.keys_json(), &backups, &state.applied_dep_keys);
    }
    let _ = remove_stale_files(paths, &state.committed_dep_files, &[]);

    // Restore the primary package from the pre-update snapshot.
    let mut current = rec.clone();
    for rel in &state.new_primary_files {
        if !current.files.iter().any(|f| &f.relative_path == rel) {
            current.files.push(ManagedFile {
                relative_path: rel.clone(),
                sha256: String::new(),
            });
        }
    }
    current.key_bindings = state.applied_primary_keys.clone();
    if let Err(err) = backup::restore_snapshot(
        snapshot,
        &paths.herdr_home,
        &backups,
        Some(&current),
        ctx.shipped,
    ) {
        eprintln!(
            "{} automatic rollback from snapshot {} failed: {err}",
            style::yellow("warning:"),
            snapshot.dir.display()
        );
    }
}

/// Remove `dep` if it is an implicit, unreferenced, unmodified mod. Returns whether it was pruned.
fn prune_dependency(ctx: &Ctx<'_>, lock: &mut Lockfile, dep: &str) -> Result<bool> {
    let paths = ctx.paths;
    let Some(dep_rec) = lock.find(dep, PackageKind::Mod).cloned() else {
        return Ok(false);
    };
    if dep_rec.explicit
        || !lock.dependents_of(dep).is_empty()
        || ctx.shipped.is_shipped_mod(dep)
        || !drift::detect_drift(&paths.herdr_home, &dep_rec)?.is_clean()
    {
        return Ok(false);
    }
    let rels: Vec<PathBuf> = dep_rec
        .files
        .iter()
        .map(|f| f.relative_path.clone())
        .collect();
    remove_stale_files(paths, &rels, &[])?;
    keys::remove_managed(
        &paths.keys_json(),
        &paths.backups_dir(),
        &dep_rec.key_bindings,
    )?;
    lock.remove(dep, PackageKind::Mod);
    lockfile::save(&paths.lock_file(), lock)?;
    Ok(true)
}

fn confirm_capabilities(
    name: &str,
    findings: &[CapabilityFinding],
    json_output: bool,
) -> Result<()> {
    let caps: Vec<&str> = audit::unique_capabilities(findings)
        .into_iter()
        .map(capability_label)
        .collect();
    eprintln!(
        "{} updating '{}' introduces new privileged capabilities ({}):",
        style::yellow(style::bold("Warning:")),
        style::name(name),
        style::capabilities(audit::unique_capabilities(findings))
    );
    for finding in findings {
        let location = match finding.line {
            Some(line) => format!("{}:{line}", finding.file.display()),
            None => finding.file.display().to_string(),
        };
        eprintln!(
            "  [{}] {}: {}",
            style::capability(finding.kind),
            style::dim(location),
            finding.detail
        );
        if let Some(ev) = &finding.evidence {
            eprintln!("      {} {ev}", style::dim("as written:"));
        }
    }
    if json_output || !io::stdin().is_terminal() {
        return Err(ShepherdError::ConfirmationRequired {
            reason: format!(
                "updating '{name}' adds new capabilities ({}); review and re-run with `--yes` \
                 to update",
                caps.join(", ")
            ),
        });
    }
    if prompt_yes_no(&format!(
        "{} ",
        style::bold("Continue updating with these new capabilities? [y/N]:")
    ))? {
        Ok(())
    } else {
        Err(ShepherdError::Cancelled {
            reason: "capability prompt declined".to_string(),
        })
    }
}

fn confirm_keys_merge(
    keys_path: &Path,
    additions: &[ManagedKeyBinding],
    json_output: bool,
) -> Result<()> {
    eprintln!(
        "This update wants to add {} new keybinding(s) to {}:",
        additions.len(),
        keys_path.display()
    );
    for b in additions {
        eprintln!(
            "  {} [{}] {} -> {}",
            style::green("+"),
            b.section,
            b.key,
            b.action
        );
    }
    if json_output || !io::stdin().is_terminal() {
        return Err(ShepherdError::ConfirmationRequired {
            reason: format!(
                "merging {} new keybinding(s) into keys.json requires confirmation; re-run with \
                 `--yes` to update",
                additions.len()
            ),
        });
    }
    if prompt_yes_no(&format!(
        "{} ",
        style::bold("Merge these keybindings into keys.json? [y/N]:")
    ))? {
        Ok(())
    } else {
        Err(ShepherdError::Cancelled {
            reason: "keys.json merge declined".to_string(),
        })
    }
}

fn prompt_yes_no(prompt: &str) -> Result<bool> {
    eprint!("{prompt}");
    io::stderr().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(matches!(
        input.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn print_human(report: &UpdateReport) {
    if report.packages.is_empty() {
        println!("{}", style::dim("No packages installed."));
        return;
    }
    for p in &report.packages {
        let rename = if p.installed_as != p.name {
            format!(" as '{}'", p.installed_as)
        } else {
            String::new()
        };
        match p.status {
            UpdateStatus::UpToDate => println!(
                "{} {} '{}'{} is {} {}",
                style::green("✓"),
                p.kind,
                style::name(&p.name),
                rename,
                style::green("up to date"),
                style::dim(format!("({})", short_sha(&p.new_commit_sha)))
            ),
            UpdateStatus::Updated | UpdateStatus::WouldUpdate => {
                let verb = if p.status == UpdateStatus::Updated {
                    "Updated"
                } else {
                    "Would update"
                };
                println!(
                    "{} {} '{}'{}: {} -> {}",
                    if p.status == UpdateStatus::Updated {
                        style::green(style::bold(verb))
                    } else {
                        style::yellow(style::bold(verb))
                    },
                    p.kind,
                    style::name(&p.name),
                    rename,
                    style::dim(short_sha(&p.old_commit_sha)),
                    style::cyan(short_sha(&p.new_commit_sha))
                );
                for f in &p.files_added {
                    println!("  {} {}", style::green("+"), f.display());
                }
                for f in &p.files_updated {
                    println!("  {} {}", style::yellow("~"), f.display());
                }
                for f in &p.files_removed {
                    println!("  {} {}", style::red("-"), f.display());
                }
                if !p.new_capabilities.is_empty() {
                    println!(
                        "  {} {}",
                        style::yellow("new capabilities:"),
                        style::capabilities(p.new_capabilities.iter().copied())
                    );
                }
                for k in &p.keys_added {
                    println!(
                        "  key {} [{}] {} -> {}",
                        style::green("+"),
                        k.section,
                        k.key,
                        k.action
                    );
                }
                for k in &p.keys_removed {
                    println!(
                        "  key {} [{}] {} -> {}",
                        style::red("-"),
                        k.section,
                        k.key,
                        k.action
                    );
                }
                if !p.dependencies_installed.is_empty() {
                    println!(
                        "  dependencies installed: {}",
                        p.dependencies_installed.join(", ")
                    );
                }
                if !p.dependencies_pruned.is_empty() {
                    println!(
                        "  dependencies pruned: {}",
                        p.dependencies_pruned.join(", ")
                    );
                }
                if let Some(s) = &p.snapshot {
                    println!("  {} {}", style::dim("backup snapshot:"), s.display());
                }
            }
        }
        for w in &p.warnings {
            println!("  {} {w}", style::yellow("warning:"));
        }
    }
    if report.check_skipped {
        println!(
            "{}",
            style::yellow("herdr-app check skipped (--skip-check)")
        );
    }
}
