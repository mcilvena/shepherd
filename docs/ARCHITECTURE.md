# Shepard Architecture

## 1. Context & Goals

Shepard is a Rust CLI (`shepard`) designed to let an engineering organization (~800 engineers) easily and safely install, update, remove, and share **Herdr** (`herdr-app`) layouts and mods via GitHub repositories.

Primary goals:
1. **Zero-friction adoption**: Works with engineers' existing `git` / SSH / SSO / GHES credentials and optional `gh` CLI.
2. **Safety by default**: Never clobber Herdr-shipped assets or local customizations; surface privileged mod capabilities before execution; validate mods before completing installs or updates.
3. **Native Herdr compatibility**: Shared repositories follow Herdr's own folder conventions with no custom packaging manifest required.

---

## 2. Ground Truth on Herdr

Shepard targets `herdr-app`'s file-based interface (`~/.config/herdr-app`, or `$HERDR_APP_HOME`):

- `layouts/<name>.json` — Window layout definitions (blocks, theme, fonts, pane frames, layout options).
- `mods/<name>/` — GPUI-kit JavaScript panels (`main.js`, `link.js`, `mod.json`, helper `*.js`/`*.svg`/scripts).
- `installed.json` — Inventory written by Herdr recording shipped layouts (`"layout:<name>"`) and shipped mods (`"<name>"`) with file hashes.
- `keys.json` — User keybindings (`global`, `terminal`, `layout:<name>`, `mod:<name>`). Any edit to `keys.json` opts out of Herdr's automatic default keymap updates on upgrade.
- `RECIPE.md` & `preview.png` — Optional documentation and screenshot in shared layout/mod folders.
- `herdr-app check <mod-folder>` — Validates a mod's initial view render and `link.js` export without launching the GUI.
- **Herdr-generated files inside `mods/<name>/`**: `jsconfig.json`, `gpui-kit.d.ts`, `herdr.d.ts` (and `*.d.ts`). These are rewritten by Herdr and must be ignored when computing checksums or detecting local drift.

---

## 3. Key Architectural Decisions

1. **Single-binary Rust CLI (`shepard`)**: Fast, self-contained binary with zero runtime dependencies for engineers on macOS and Linux.
2. **Hybrid `git` + optional `gh` adapter**:
   - `git` CLI handles cloning, fetching, checkout/pinning of branches, tags, and commit SHAs into a local cache. This automatically inherits corporate SSH keys, SAML/SSO authorizations, credential helpers, and GitHub Enterprise Server (GHES) configs.
   - `gh` CLI is optional and enhances org-wide discovery and PR/sharing workflows without blocking users who only use `git`.
3. **Convention-only repositories**:
   - Shared repositories use Herdr's native structure (`layouts/<name>.json`, `mods/<name>/`, optional `keys.json`, `RECIPE.md`, `preview.png`).
   - No `shepard.toml` manifest is required in upstream repositories.

---

## 4. Module Layout & Local State

### Crate Structure
- `src/cli.rs` — `clap` derive CLI definition (`config`, `repo`, `repo-init`, `list`, `inspect`, `install`, `update`, `remove`, `status`, `doctor`).
- `src/paths.rs` — Resolves `herdr_home` (`--herdr-home` / `HERDR_APP_HOME` / `~/.config/herdr-app`), `config_dir` (`~/.config/shepard` or `$XDG_CONFIG_HOME/shepard`), and `cache_dir` (`~/.cache/shepard/repos`).
- `src/config.rs` — Persistence (`load`/`save`) and key management (`ConfigKey`, `default_repo`) for `~/.config/shepard/config.toml`.
- `src/model.rs` — Core serializable types for `Config`, `Lockfile`, `DiscoveredPackage`, and `CapabilityFinding`.
- `src/herdr.rs` — Parses Herdr's `installed.json` (`ShippedInventory`) and filters Herdr-generated support files.
- `src/git.rs` — External tool probing (`git`, `gh`, `herdr-app`) and adapter boundaries for `GitClient` / `GhClient`.
- `src/error.rs` — Typed `ShepardError` enum for domain and I/O errors.
- `src/commands/` — Subcommand implementations (`config`, `doctor`, `repo_init`).

### Local State (`~/.config/shepard/`)
- `config.toml` — User/org configuration (`default_repo` for a central shared repository, plus configured `repos` with `alias`, `remote`, optional `default_ref`).
- `lock.toml` — Installed package records (`name`, `installed_as`, `kind`, `repo_alias`, `repo_rel_path`, `commit_sha`, `files` with SHA-256 digests, and `key_bindings`).
- `~/.cache/shepard/repos/` — Bare/cloned git repositories managed by `GitClient`.

---

## 5. Safety & Trust Model

1. **Shipped-asset protection**: Before installing, updating, or removing, Shepard checks `installed.json` (`ShippedInventory`) and refuses to overwrite or delete Herdr-shipped layouts or mods.
2. **Collision avoidance**: If a target layout or mod name already exists locally (either unmanaged or from another repo), Shepard refuses to overwrite and requires `--as <new-name>` (or explicit confirmation).
3. **SHA-256 drift detection**: Every managed file's SHA-256 digest is recorded in `lock.toml` (excluding Herdr-generated `jsconfig.json` and `*.d.ts`). On `update` or `remove`, local edits are detected and protected unless `--force` is given.
4. **Static capability audit**: Mods in Herdr are trusted code with unrestricted `exec`, `hc`, `fetch`, and filesystem access. Before installing, `inspect` / `install` will scan mod files for `exec(`, `hc`, `fetch(`, `fs`, and non-JS helper scripts (`*.sh`, `*.py`, binaries) and surface findings clearly.
5. **Safe `keys.json` merging**: Tracks any keybindings added on behalf of a package in `lock.toml` so they can be cleanly audited and removed on uninstall.
6. **Pre-completion validation**: Runs `herdr-app check <mod-dir>` after installing or updating mods (unless `--skip-check` is passed).

---

## 6. Open Questions for Design Review (`/grill-me`)

The following design decisions are intentionally deferred to a `/grill-me` session before implementing the remaining subcommands:

1. **Convention discovery rules**: How should Shepard distinguish a single-package repository from a multi-package monorepo? How should nested folders, layouts that bundle multiple mods, and shared assets be discovered unambiguously?
2. **Naming & collision resolution**: Should installs default to the upstream folder name with `--as` on conflict, or support optional org/repo namespacing? When renaming a layout or mod on install, which internal references (`mods/<name>/` asset paths, layout `"mod"` block references) must be rewritten?
3. **Versioning, pinning & updates**: Should org-shared packages track a branch, semver tags, or pinned commit SHAs by default? What rollback or backup mechanism should exist if an update breaks a user's setup?
4. **Security & capability auditing UX**: Which static patterns trigger warnings vs hard confirmation prompts? Should orgs be able to configure trusted repo allowlists or non-interactive CI/MDM policies? How should non-JS helper scripts (`.sh`, `.py`, binaries) be handled?
5. **`keys.json` merging & Herdr upgrade tradeoff**: Because any edit to `keys.json` opts out of Herdr's automatic default keymap updates, should Shepard prompt before touching `keys.json`, keep backups, or support `--no-keys` by default?
6. **Enterprise rollout (~800 engineers)**: `default_repo` in `~/.config/shepard/config.toml` (managed via `shepard config`) now supports pointing at a central shared repository; how should it be bootstrapped on engineer laptops, and how will `shepard` itself be distributed (Homebrew tap, `mise`, GitHub Releases) and configured for GHES or corporate proxies?
7. **Publishing & contribution workflow**: `shepard repo-init` now bootstraps convention-compliant repositories (`collection`, `layout`, `mod`); should Shepard also include commands like `pack`, `publish`, or `pr` (via `gh`) to lint conventions and open PRs to the shared org repository?
