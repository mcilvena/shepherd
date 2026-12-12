//! `shepherd install <package>`: safe, audited, staged installation of Herdr layouts and mods.

use crate::style;
use anstream::{eprint, eprintln, println};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, ErrorKind, IsTerminal, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

use crate::audit;
use crate::commands::inspect::capability_label;
use crate::commands::list::package_issues;
use crate::commands::repo::short_sha;
use crate::commands::repo_init::validate_package_name;
use crate::commands::resolve::resolve_package;
use crate::config;
use crate::discovery::{self, IssueSeverity, RepoDiscovery};
use crate::error::{Result, ShepherdError};
use crate::git::GitClient;
use crate::herdr::ShippedInventory;
use crate::keys::{self, KeyConflict, KeysMergePlan};
use crate::lockfile;
use crate::model::{
    CapabilityFinding, CapabilityKind, DiscoveredPackage, InstalledRecord, ManagedKeyBinding,
    PackageKind,
};
use crate::paths::AppPaths;
use crate::rewrite::{self, RenamePlan};
use crate::staging::{self, StagedInstall};

/// Options controlling `shepherd install`.
#[derive(Debug, Clone, Default)]
pub struct InstallOptions<'a> {
    pub install_as: Option<&'a str>,
    pub git_ref: Option<&'a str>,
    pub activate: bool,
    pub no_keys: bool,
    pub dry_run: bool,
    pub skip_check: bool,
    pub yes: bool,
    pub json_output: bool,
}

/// Summary of one installed (or planned, in `--dry-run`) package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledPackageSummary {
    pub name: String,
    pub installed_as: String,
    pub kind: PackageKind,
    pub repo_alias: String,
    pub repo_rel_path: PathBuf,
    pub commit_sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracked_ref: Option<String>,
    pub explicit: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<CapabilityKind>,
    pub files: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub key_bindings: Vec<ManagedKeyBinding>,
}

/// Full report returned by `shepherd install` (for both dry-run and actual installs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstallReport {
    pub dry_run: bool,
    pub activated: bool,
    pub check_skipped: bool,
    pub keys_skipped: bool,
    pub primary: InstalledPackageSummary,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dependencies_installed: Vec<InstalledPackageSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reused_dependencies: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<CapabilityFinding>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub key_conflicts: Vec<KeyConflict>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

struct PlannedPackage {
    pkg: DiscoveredPackage,
    rename_plan: RenamePlan,
    installed_as: String,
    explicit: bool,
    dependencies: Vec<String>,
    findings: Vec<CapabilityFinding>,
    capabilities: Vec<CapabilityKind>,
    keys_plan: Option<KeysMergePlan>,
}

/// Execute `shepherd install <package>`.
pub fn run(paths: &AppPaths, package: &str, opts: InstallOptions<'_>) -> Result<()> {
    let report = install_package(paths, package, &opts)?;
    if opts.json_output {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }
    Ok(())
}

/// Plan, audit, confirm, stage, validate, commit, and record a package install.
pub fn install_package(
    paths: &AppPaths,
    spec: &str,
    opts: &InstallOptions<'_>,
) -> Result<InstallReport> {
    if !paths.herdr_home.is_dir() {
        return Err(ShepherdError::HerdrHomeNotFound(paths.herdr_home.clone()));
    }
    if let Some(as_name) = opts.install_as {
        validate_package_name(as_name)?;
    }

    let cfg = config::load_effective(paths.system_config_path.as_deref(), &paths.config_file())?;
    let resolved = resolve_package(paths, &cfg, spec, opts.git_ref, true)?;
    let commit_sha = GitClient::head_sha(&resolved.repo_root)?;

    // Fatal discovery errors on the primary package block installation before auditing or staging.
    ensure_no_discovery_errors(&resolved.discovery, &resolved.package)?;

    let shipped = if paths.installed_json().is_file() {
        ShippedInventory::load(&paths.installed_json())?
    } else {
        ShippedInventory::default()
    };
    let existing_layouts = scan_existing_layouts(&paths.layouts_dir())?;
    let existing_mods = scan_existing_mods(&paths.mods_dir())?;
    let mut lock = lockfile::load(&paths.lock_file())?;

    let primary_rename_plan = rewrite::plan_renames(
        &resolved.package,
        opts.install_as,
        &shipped,
        &existing_layouts,
        &existing_mods,
    )?;
    let primary_installed_as = compute_installed_as(&resolved.package, &primary_rename_plan)?;

    if lock
        .find(&primary_installed_as, resolved.package.kind)
        .is_some()
    {
        return Err(ShepherdError::Collision {
            kind: resolved.package.kind.to_string(),
            name: primary_installed_as,
        });
    }

    let mut warnings: Vec<String> = Vec::new();
    if opts.install_as.is_some()
        && !primary_rename_plan.mod_renames.is_empty()
        && has_js_files_in_renamed_mods(
            &resolved.repo_root,
            &resolved.package,
            &primary_rename_plan,
        )
    {
        warnings.push(
            "note: --as rewrites direct 'mods/<old>/' asset paths and run(\"<old>.<cmd>\") calls; \
             indirect JS command strings or run(\"mod.open\", { name: \"<old>\" }) references may \
             need manual review"
                .to_string(),
        );
    }

    // Resolve layout sibling dependencies (if installing a layout).
    let mut planned_mods = existing_mods.clone();
    for mod_dir in &resolved.package.mod_dirs {
        if let Some(orig) = mod_dir.file_name().and_then(|n| n.to_str()) {
            planned_mods.insert(primary_rename_plan.target_mod_name(orig).to_string());
        }
    }

    let mut auto_deps: Vec<PlannedPackage> = Vec::new();
    let mut primary_dependencies: Vec<String> = Vec::new();
    let mut reused_dependencies: Vec<String> = Vec::new();

    if let Some(layout_rel) = &resolved.package.layout_file {
        let layout_path = resolved.repo_root.join(layout_rel);
        let raw_layout = fs::read_to_string(&layout_path)?;
        let layout_json: Value = serde_json::from_str(&raw_layout)?;
        let mod_refs = discovery::extract_layout_mod_refs(&layout_json);

        let bundled_orig_mods: BTreeSet<&str> = resolved
            .package
            .mod_dirs
            .iter()
            .filter_map(|d| d.file_name().and_then(|n| n.to_str()))
            .collect();

        for mod_ref in mod_refs {
            if bundled_orig_mods.contains(mod_ref.as_str()) {
                continue;
            }
            if shipped.is_shipped_mod(&mod_ref) {
                continue;
            }
            if existing_mods.contains(&mod_ref) {
                reused_dependencies.push(mod_ref.clone());
                if lock.find(&mod_ref, PackageKind::Mod).is_some() {
                    primary_dependencies.push(mod_ref);
                }
                continue;
            }

            let Some(sibling) = find_sibling_mod_package(
                &resolved.discovery,
                &resolved.package.repo_rel_path,
                &mod_ref,
            ) else {
                return Err(ShepherdError::ValidationFailed {
                    target: resolved.package.name.clone(),
                    details: format!(
                        "layout references unknown mod '{mod_ref}' (not bundled, not shipped with \
                         Herdr, not installed locally, and not found as a standalone mod package in '{}')",
                        resolved.repo
                    ),
                });
            };

            // Apply the same fatal discovery, collision, and lockfile checks to sibling deps.
            ensure_no_discovery_errors(&resolved.discovery, sibling)?;
            let dep_rename_plan =
                rewrite::plan_renames(sibling, None, &shipped, &existing_layouts, &planned_mods)?;
            let dep_installed_as = compute_installed_as(sibling, &dep_rename_plan)?;
            if lock.find(&dep_installed_as, PackageKind::Mod).is_some() {
                return Err(ShepherdError::Collision {
                    kind: "mod".to_string(),
                    name: dep_installed_as,
                });
            }

            let dep_findings = audit::audit_package(&resolved.repo_root, sibling)?;
            let dep_caps = audit::unique_capabilities(&dep_findings);
            let dep_keys_plan = plan_keys_if_enabled(
                paths,
                &resolved.repo_root,
                sibling,
                &dep_rename_plan,
                opts.no_keys,
            )?;

            planned_mods.insert(dep_installed_as.clone());
            primary_dependencies.push(dep_installed_as.clone());
            auto_deps.push(PlannedPackage {
                pkg: sibling.clone(),
                rename_plan: dep_rename_plan,
                installed_as: dep_installed_as,
                explicit: false,
                dependencies: Vec::new(),
                findings: dep_findings,
                capabilities: dep_caps,
                keys_plan: dep_keys_plan,
            });
        }
    }

    let primary_findings = audit::audit_package(&resolved.repo_root, &resolved.package)?;
    let primary_caps = audit::unique_capabilities(&primary_findings);
    let primary_keys_plan = plan_keys_if_enabled(
        paths,
        &resolved.repo_root,
        &resolved.package,
        &primary_rename_plan,
        opts.no_keys,
    )?;

    let primary_plan = PlannedPackage {
        pkg: resolved.package.clone(),
        rename_plan: primary_rename_plan,
        installed_as: primary_installed_as,
        explicit: true,
        dependencies: primary_dependencies,
        findings: primary_findings,
        capabilities: primary_caps,
        keys_plan: primary_keys_plan,
    };

    // Aggregate capability findings and keybinding plans across deps + primary.
    let mut all_findings: Vec<CapabilityFinding> = Vec::new();
    let mut all_key_additions: Vec<ManagedKeyBinding> = Vec::new();
    let mut all_key_conflicts: Vec<KeyConflict> = Vec::new();
    for plan in auto_deps.iter().chain(std::iter::once(&primary_plan)) {
        all_findings.extend(plan.findings.iter().cloned());
        if let Some(kp) = &plan.keys_plan {
            all_key_additions.extend(kp.additions.iter().cloned());
            all_key_conflicts.extend(kp.conflicts.iter().cloned());
        }
    }

    // Security gate: confirm privileged capabilities BEFORE running `herdr-app check` (which
    // loads and executes mod JS) or writing any files.
    if !opts.dry_run && !opts.yes {
        if !all_findings.is_empty() {
            confirm_capabilities(spec, &all_findings, opts.json_output)?;
        }
        if !all_key_additions.is_empty() {
            confirm_keys_merge(
                &paths.keys_json(),
                &all_key_additions,
                &all_key_conflicts,
                opts.json_output,
            )?;
        }
    }

    // Stage all packages (deps first, then primary) and run `herdr-app check` unless skipped.
    let empty_external = BTreeMap::new();
    let mut staged_deps: Vec<StagedInstall> = Vec::with_capacity(auto_deps.len());
    for dep in &auto_deps {
        let staged = staging::stage_package(
            &resolved.repo_root,
            &dep.pkg,
            &dep.rename_plan,
            &empty_external,
        )?;
        if !opts.skip_check {
            staging::check_staged_mods(&staged)?;
        }
        staged_deps.push(staged);
    }

    let staged_primary = staging::stage_package(
        &resolved.repo_root,
        &primary_plan.pkg,
        &primary_plan.rename_plan,
        &empty_external,
    )?;
    if !opts.skip_check {
        staging::check_staged_mods(&staged_primary)?;
    }

    if opts.activate && primary_plan.pkg.kind != PackageKind::Layout {
        warnings
            .push("--activate applies only to layouts and was ignored for this mod".to_string());
    }

    // Dry-run stops here after all validation, planning, and staging have succeeded.
    if opts.dry_run {
        let dep_summaries: Vec<InstalledPackageSummary> = auto_deps
            .iter()
            .zip(staged_deps.iter())
            .map(|(dep, staged)| {
                build_summary(
                    dep,
                    &resolved.repo,
                    &commit_sha,
                    resolved.tracked_ref.as_deref(),
                    staged.staged_files.clone(),
                    dep.keys_plan
                        .as_ref()
                        .map(|kp| kp.additions.clone())
                        .unwrap_or_default(),
                )
            })
            .collect();
        let primary_summary = build_summary(
            &primary_plan,
            &resolved.repo,
            &commit_sha,
            resolved.tracked_ref.as_deref(),
            staged_primary.staged_files.clone(),
            primary_plan
                .keys_plan
                .as_ref()
                .map(|kp| kp.additions.clone())
                .unwrap_or_default(),
        );
        return Ok(InstallReport {
            dry_run: true,
            activated: false,
            check_skipped: opts.skip_check,
            keys_skipped: opts.no_keys,
            primary: primary_summary,
            dependencies_installed: dep_summaries,
            reused_dependencies,
            findings: all_findings,
            key_conflicts: all_key_conflicts,
            warnings,
        });
    }

    // Commit staged packages (deps first, then primary) with full cross-package rollback.
    let layouts_existed = paths.layouts_dir().exists();
    let mods_existed = paths.mods_dir().exists();
    let keys_existed = paths.keys_json().exists();

    let mut committed_all_files: Vec<PathBuf> = Vec::new();
    let mut applied_all_keys: Vec<ManagedKeyBinding> = Vec::new();

    let commit_outcome: Result<(InstalledPackageSummary, Vec<InstalledPackageSummary>)> = (|| {
        let mut dep_results: Vec<(&PlannedPackage, Vec<PathBuf>)> =
            Vec::with_capacity(auto_deps.len());
        for (dep, staged) in auto_deps.iter().zip(staged_deps.iter()) {
            let files = staging::commit_staged(staged, &paths.herdr_home)?;
            committed_all_files.extend(files.iter().cloned());
            dep_results.push((dep, files));
        }

        let primary_files = staging::commit_staged(&staged_primary, &paths.herdr_home)?;
        committed_all_files.extend(primary_files.iter().cloned());

        let mut dep_summaries = Vec::with_capacity(dep_results.len());
        for (dep, files) in dep_results {
            let applied_keys = apply_keys_if_planned(paths, dep.keys_plan.as_ref())?;
            applied_all_keys.extend(applied_keys.iter().cloned());

            let managed_files = lockfile::collect_managed_files(&paths.herdr_home, &files)?;
            lock.upsert(InstalledRecord {
                name: dep.pkg.name.clone(),
                installed_as: dep.installed_as.clone(),
                kind: dep.pkg.kind,
                repo_alias: resolved.repo.clone(),
                repo_rel_path: dep.pkg.repo_rel_path.clone(),
                commit_sha: commit_sha.clone(),
                tracked_ref: resolved.tracked_ref.clone(),
                explicit: dep.explicit,
                dependencies: dep.dependencies.clone(),
                audited_capabilities: dep.capabilities.clone(),
                files: managed_files,
                key_bindings: applied_keys.clone(),
            });
            dep_summaries.push(build_summary(
                dep,
                &resolved.repo,
                &commit_sha,
                resolved.tracked_ref.as_deref(),
                files,
                applied_keys,
            ));
        }

        let primary_applied_keys = apply_keys_if_planned(paths, primary_plan.keys_plan.as_ref())?;
        applied_all_keys.extend(primary_applied_keys.iter().cloned());

        let primary_managed_files =
            lockfile::collect_managed_files(&paths.herdr_home, &primary_files)?;
        lock.upsert(InstalledRecord {
            name: primary_plan.pkg.name.clone(),
            installed_as: primary_plan.installed_as.clone(),
            kind: primary_plan.pkg.kind,
            repo_alias: resolved.repo.clone(),
            repo_rel_path: primary_plan.pkg.repo_rel_path.clone(),
            commit_sha: commit_sha.clone(),
            tracked_ref: resolved.tracked_ref.clone(),
            explicit: primary_plan.explicit,
            dependencies: primary_plan.dependencies.clone(),
            audited_capabilities: primary_plan.capabilities.clone(),
            files: primary_managed_files,
            key_bindings: primary_applied_keys.clone(),
        });

        lockfile::save(&paths.lock_file(), &lock)?;

        let primary_summary = build_summary(
            &primary_plan,
            &resolved.repo,
            &commit_sha,
            resolved.tracked_ref.as_deref(),
            primary_files,
            primary_applied_keys,
        );
        Ok((primary_summary, dep_summaries))
    })();

    let (primary_summary, dep_summaries) = match commit_outcome {
        Ok(result) => result,
        Err(err) => {
            rollback_install(
                paths,
                &committed_all_files,
                &applied_all_keys,
                layouts_existed,
                mods_existed,
                keys_existed,
            );
            return Err(err);
        }
    };

    let activated = if opts.activate && primary_summary.kind == PackageKind::Layout {
        staging::activate_layout(&paths.herdr_home, &primary_summary.installed_as)?;
        true
    } else {
        false
    };

    Ok(InstallReport {
        dry_run: false,
        activated,
        check_skipped: opts.skip_check,
        keys_skipped: opts.no_keys,
        primary: primary_summary,
        dependencies_installed: dep_summaries,
        reused_dependencies,
        findings: all_findings,
        key_conflicts: all_key_conflicts,
        warnings,
    })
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

fn scan_existing_layouts(layouts_dir: &Path) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    let entries = match fs::read_dir(layouts_dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(names),
        Err(err) => return Err(err.into()),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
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
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.is_empty() && !name.starts_with('.') {
            names.insert(name);
        }
    }
    Ok(names)
}

fn compute_installed_as(pkg: &DiscoveredPackage, plan: &RenamePlan) -> Result<String> {
    match pkg.kind {
        PackageKind::Layout => {
            let layout_file =
                pkg.layout_file
                    .as_deref()
                    .ok_or_else(|| ShepherdError::ValidationFailed {
                        target: pkg.name.clone(),
                        details: "layout package is missing a layout JSON file".to_string(),
                    })?;
            let orig = layout_file
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or_else(|| ShepherdError::ValidationFailed {
                    target: pkg.name.clone(),
                    details: format!("invalid layout filename: {}", layout_file.display()),
                })?;
            Ok(plan.target_layout_name(orig).to_string())
        }
        PackageKind::Mod => {
            let mod_dir = pkg
                .mod_dirs
                .first()
                .ok_or_else(|| ShepherdError::ValidationFailed {
                    target: pkg.name.clone(),
                    details: "mod package is missing a mod directory".to_string(),
                })?;
            let orig = mod_dir
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| ShepherdError::ValidationFailed {
                    target: pkg.name.clone(),
                    details: format!("invalid mod directory: {}", mod_dir.display()),
                })?;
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

fn plan_keys_if_enabled(
    paths: &AppPaths,
    repo_root: &Path,
    pkg: &DiscoveredPackage,
    rename_plan: &RenamePlan,
    no_keys: bool,
) -> Result<Option<KeysMergePlan>> {
    if no_keys {
        return Ok(None);
    }
    let Some(keys_rel) = &pkg.keys_file else {
        return Ok(None);
    };
    let layout_rename = rename_plan
        .layout_rename
        .as_ref()
        .map(|(old, new)| (old.as_str(), new.as_str()));
    let plan = keys::plan_merge(
        &paths.keys_json(),
        &repo_root.join(keys_rel),
        layout_rename,
        &rename_plan.mod_renames,
    )?;
    Ok(Some(plan))
}

fn apply_keys_if_planned(
    paths: &AppPaths,
    plan: Option<&KeysMergePlan>,
) -> Result<Vec<ManagedKeyBinding>> {
    let Some(plan) = plan else {
        return Ok(Vec::new());
    };
    if plan.additions.is_empty() {
        return Ok(Vec::new());
    }
    keys::apply_merge(&paths.keys_json(), &paths.backups_dir(), plan)
}

fn confirm_capabilities(
    spec: &str,
    findings: &[CapabilityFinding],
    json_output: bool,
) -> Result<()> {
    let caps: Vec<&str> = audit::unique_capabilities(findings)
        .into_iter()
        .map(capability_label)
        .collect();

    eprintln!(
        "{} '{}' uses privileged capabilities ({}):",
        style::yellow(style::bold("Warning:")),
        style::name(spec),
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
                "package '{spec}' requires confirmation for capabilities ({}); run \
                 `shepherd inspect {spec}` to review and re-run with `--yes` to install",
                caps.join(", ")
            ),
        });
    }

    if prompt_yes_no(&format!(
        "{} ",
        style::bold("Continue installing with these capabilities? [y/N]:")
    ))? {
        Ok(())
    } else {
        Err(ShepherdError::Cancelled {
            reason: "capability prompt declined".to_string(),
        })
    }
}

fn confirm_keys_merge(
    herdr_keys_path: &Path,
    additions: &[ManagedKeyBinding],
    conflicts: &[KeyConflict],
    json_output: bool,
) -> Result<()> {
    eprintln!(
        "This package wants to merge {} keybinding(s) into {}:",
        additions.len(),
        herdr_keys_path.display()
    );
    for binding in additions {
        eprintln!(
            "  {} [{}] {} -> {}",
            style::green("+"),
            binding.section,
            binding.key,
            binding.action
        );
    }
    for conflict in conflicts {
        eprintln!(
            "  {} [{}] {} (keeping existing '{}', skipping package '{}')",
            style::yellow("! conflict in"),
            conflict.section,
            conflict.key,
            conflict.existing_action,
            conflict.package_action
        );
    }
    if !herdr_keys_path.exists() {
        eprintln!(
            "Note: creating keys.json opts out of Herdr's automatic default keymap upgrades."
        );
    } else {
        eprintln!("Note: a backup of your existing keys.json will be saved before modifying it.");
    }

    if json_output || !io::stdin().is_terminal() {
        return Err(ShepherdError::ConfirmationRequired {
            reason: format!(
                "merging {} keybinding(s) into keys.json requires confirmation; re-run with \
                 `--yes` to merge or `--no-keys` to skip keybindings",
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
    let answer = input.trim().to_ascii_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes"))
}

fn has_js_files_in_renamed_mods(
    repo_root: &Path,
    pkg: &DiscoveredPackage,
    plan: &RenamePlan,
) -> bool {
    for mod_rel in &pkg.mod_dirs {
        let Some(orig) = mod_rel.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !plan.mod_renames.contains_key(orig) {
            continue;
        }
        if dir_contains_js(&repo_root.join(mod_rel)) {
            return true;
        }
    }
    false
}

fn dir_contains_js(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() && dir_contains_js(&entry.path()) {
            return true;
        }
        if ft.is_file()
            && entry
                .path()
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| {
                    matches!(ext.to_ascii_lowercase().as_str(), "js" | "mjs" | "cjs")
                })
        {
            return true;
        }
    }
    false
}

fn rollback_install(
    paths: &AppPaths,
    committed_files: &[PathBuf],
    applied_keys: &[ManagedKeyBinding],
    layouts_existed: bool,
    mods_existed: bool,
    keys_existed: bool,
) {
    if !applied_keys.is_empty() {
        if !keys_existed {
            let _ = fs::remove_file(paths.keys_json());
        } else {
            let _ = keys::remove_managed(&paths.keys_json(), &paths.backups_dir(), applied_keys);
        }
    }

    for rel in committed_files {
        let full = paths.herdr_home.join(rel);
        let _ = fs::remove_file(&full);

        let mut parent = full.parent();
        while let Some(dir) = parent {
            if dir == paths.herdr_home {
                break;
            }
            if dir == paths.layouts_dir() && layouts_existed {
                break;
            }
            if dir == paths.mods_dir() && mods_existed {
                break;
            }
            if fs::remove_dir(dir).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }
}

fn build_summary(
    plan: &PlannedPackage,
    repo_alias: &str,
    commit_sha: &str,
    tracked_ref: Option<&str>,
    files: Vec<PathBuf>,
    key_bindings: Vec<ManagedKeyBinding>,
) -> InstalledPackageSummary {
    InstalledPackageSummary {
        name: plan.pkg.name.clone(),
        installed_as: plan.installed_as.clone(),
        kind: plan.pkg.kind,
        repo_alias: repo_alias.to_string(),
        repo_rel_path: plan.pkg.repo_rel_path.clone(),
        commit_sha: commit_sha.to_string(),
        tracked_ref: tracked_ref.map(str::to_string),
        explicit: plan.explicit,
        dependencies: plan.dependencies.clone(),
        capabilities: plan.capabilities.clone(),
        files,
        key_bindings,
    }
}

fn print_human(report: &InstallReport) {
    let verb = if report.dry_run {
        "Would install"
    } else {
        "Installed"
    };
    let p = &report.primary;
    let rename_note = if p.installed_as != p.name {
        format!(" as '{}'", p.installed_as)
    } else {
        String::new()
    };
    println!(
        "{} {} '{}'{} {}",
        if report.dry_run {
            style::yellow(style::bold(verb))
        } else {
            style::green(style::bold(verb))
        },
        style::magenta(p.kind),
        style::name(&p.name),
        rename_note,
        style::dim(format!(
            "(from {}/{} @ {})",
            p.repo_alias,
            p.repo_rel_path.display(),
            short_sha(&p.commit_sha)
        ))
    );
    if let Some(tracked) = &p.tracked_ref {
        println!("  {}          {tracked}", style::dim("ref:"));
    }
    println!("  {}        {}", style::dim("files:"), p.files.len());
    for f in &p.files {
        println!("    {}", style::dim(f.display()));
    }

    if !report.dependencies_installed.is_empty() {
        println!("  dependencies installed:");
        for dep in &report.dependencies_installed {
            println!(
                "    {} {} {} ({} file(s))",
                style::green("+"),
                style::name(&dep.installed_as),
                style::magenta(format!("[{}]", dep.kind)),
                dep.files.len()
            );
        }
    }
    if !report.reused_dependencies.is_empty() {
        println!("  reused local: {}", report.reused_dependencies.join(", "));
    }

    let merged_keys: usize = p.key_bindings.len()
        + report
            .dependencies_installed
            .iter()
            .map(|d| d.key_bindings.len())
            .sum::<usize>();
    if merged_keys > 0 {
        let key_verb = if report.dry_run {
            "would merge"
        } else {
            "merged"
        };
        println!(
            "  {}    {key_verb} {merged_keys} binding(s)",
            style::dim("keys.json:")
        );
    } else if report.keys_skipped {
        println!("  keys.json:    skipped (--no-keys)");
    }
    for conflict in &report.key_conflicts {
        println!(
            "  {} [{}] {} (kept existing '{}', skipped '{}')",
            style::yellow("key conflict:"),
            conflict.section,
            conflict.key,
            conflict.existing_action,
            conflict.package_action
        );
    }

    if !report.findings.is_empty() {
        println!(
            "  {} {}",
            style::dim("capabilities:"),
            style::capabilities(audit::unique_capabilities(&report.findings))
        );
    }

    if report.check_skipped {
        println!(
            "  {}    {}",
            style::dim("herdr-app:"),
            style::yellow("check skipped (--skip-check)")
        );
    }

    for warning in &report.warnings {
        println!("  {}", style::yellow(warning));
    }

    if p.kind == PackageKind::Layout {
        if report.activated {
            println!(
                "{}",
                style::green(format!("Activated layout '{}' in Herdr.", p.installed_as))
            );
        } else if !report.dry_run {
            println!(
                "{} activate this layout with `herdr-app do layout.switch --name {}`",
                style::dim("Hint:"),
                p.installed_as
            );
        }
    }
}
