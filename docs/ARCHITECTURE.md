# Shepherd Architecture

## 1. Context & Goals

Shepherd is a Rust CLI (`shepherd`) that lets anyone, from a solo user to an engineering organization, install, update, remove, and share **Herdr** (`herdr-app`) layouts and mods safely. Packages come from the herdr.dev gallery or any GitHub repository; teams can additionally pin a shared repository and restrict sources with allowlists.

Primary goals:
1. **Zero-friction adoption**: Works with engineers' existing `git` / SSH / SSO / GHES credentials and optional `gh` CLI.
2. **Safety by default**: Never clobber Herdr-shipped assets or local customizations; surface privileged mod capabilities before execution; validate mods in a staging directory before installation.
3. **Native Herdr compatibility**: Shared repositories follow Herdr's own folder conventions with no custom packaging manifest required.

---

## 2. Ground Truth on Herdr

Shepherd targets `herdr-app`'s file-based interface (`~/.config/herdr-app`, or `$HERDR_APP_HOME`):

- `layouts/<name>.json` — Window layout definitions (blocks, theme, fonts, pane frames, layout options).
- `mods/<name>/` — GPUI-kit JavaScript panels (`main.js`, `link.js`, `mod.json`, helper `*.js`/`*.svg`/scripts).
- `installed.json` — Inventory written by Herdr recording shipped layouts (`"layout:<name>"`) and shipped mods (`"<name>"`) with file hashes.
- `keys.json` — User keybindings (`global`, `terminal`, `layout:<name>`, `mod:<name>`). Any edit to `keys.json` opts out of Herdr's automatic default keymap updates on upgrade.
- `RECIPE.md` & `preview.png` — Optional documentation and screenshot in shared layout/mod folders.
- `herdr-app check <mod-folder>` — Validates a mod's initial view render and `link.js` export without launching the GUI.
- **Herdr-generated files inside `mods/<name>/`**: `jsconfig.json`, `gpui-kit.d.ts`, `herdr.d.ts` (and `*.d.ts`). These are rewritten by Herdr and must be ignored when computing checksums or detecting local drift.

### Prior Art & Differentiation

Herdr natively encourages agent-driven installation (`herdr.dev/layouts/...`, `herdr.dev/mods/...`), and community mods such as `manastalukdar/herdr-pkg` and `jacksonpires/herdr-app-mod-manager` provide interactive/UI management for public community packages. Shepherd complements these as a **standalone, single-binary Rust CLI** that also suits larger organizations: layered MDM/user config, GHES + SSH/SSO support, org/repo allowlists, capability-diff auditing, SHA-256 drift protection, and CI PR validation (`shepherd validate`).

---

## 3. Repository & Package Conventions

1. **Multi-package collection repositories** (recommended for orgs):
   - One top-level folder per package, each mirroring `~/.config/herdr-app/`:
     - `<pkg>/layouts/*.json`
     - `<pkg>/mods/*/`
     - Optional `<pkg>/keys.json`, `<pkg>/RECIPE.md`, `<pkg>/preview.png`
2. **Single-package repositories**:
   - Auto-detected when `layouts/` and/or `mods/` live directly at the repository root.
   - No `shepherd.toml` or custom upstream manifest is required.
3. **Layout dependencies**:
   - Layout packages own any mods bundled inside `<pkg>/mods/*`.
   - Non-shipped mods referenced by a layout JSON outside `<pkg>/mods/` are resolved and auto-installed from matching standalone mod packages in the same repository.
   - `lock.toml` tracks `explicit` vs auto-installed dependencies (`dependencies: [...]`) with ref-counting so `remove` never deletes a mod still used by another installed layout.

---

## 4. Package Addressing & Transport

- **Addressing**:
  - Bare `<pkg>` resolves against `default_repo` (or unambiguously across configured `repos`).
  - `<alias>/<pkg>` targets a configured repository alias.
  - Ad-hoc `owner/repo`, `owner/repo:<pkg>`, full GitHub URLs, GitHub `…/tree/<ref>/<folder>` browser links (strict parse: https, the configured host, plain segments; the folder is selected like a nested gallery package), and `herdr.dev/{layouts,mods}/<owner>/<name>` work directly without `repo add`.
- **Hybrid `git` + optional `gh` adapter**:
  - `git` CLI handles cloning, fetching, and checkout/pinning of branches, tags, and commit SHAs into `~/.cache/shepherd/repos/`.
  - `github_host` (default `github.com`) and `git_protocol` (`ssh` | `https`, default `ssh`) configure shorthand expansion for GHES and corporate environments.
  - `gh` CLI is optional for org discovery and future PR workflows.

---

## 5. Module Layout & Local State

### Crate Structure
- `src/cli.rs` — `clap` derive CLI definition (`config`, `repo`, `repo-init`, `list`, `inspect`, `install`, `update`, `rollback`, `remove`, `status`, `diff`, `export`, `validate`, `doctor`).
- `src/paths.rs` — Resolves `herdr_home` (`~/.config/herdr-app`), `config_dir` (`~/.config/shepherd` or `$XDG_CONFIG_HOME/shepherd`), `system_config_path` (`/etc/shepherd/config.toml` on Linux, `/Library/Application Support/shepherd/config.toml` on macOS), `cache_dir` (`~/.cache/shepherd/repos`), and `backups_dir` (`~/.cache/shepherd/backups`).
- `src/config.rs` — Persistence (`load`/`save`), layered enterprise merge (`load_effective`), and key management (`default_repo`, `github_host`, `git_protocol`, `allowed_orgs`, `allowed_repos`).
- `src/model.rs` — Core serializable types for `Config`, `Lockfile`, `InstalledRecord`, `DiscoveredPackage`, and `CapabilityFinding`.
- `src/herdr.rs` — Parses Herdr's `installed.json` (`ShippedInventory`) and filters Herdr-generated support files.
- `src/git.rs` — External tool probing (`git`, `gh`, `herdr-app`) and `GitClient` / `GhClient` adapters.
- `src/error.rs` — Typed `ShepherdError` enum for domain and I/O errors.
- `src/commands/` — Subcommand implementations (`config`, `doctor`, `repo_init`, and upcoming lifecycle commands).

### Layered Configuration
- **System defaults** (`/etc/shepherd/config.toml` or `/Library/Application Support/shepherd/config.toml`) merge beneath **user config** (`~/.config/shepherd/config.toml`).
- User config may override `default_repo`, `github_host`, `git_protocol`, and `repos` aliases, while non-empty system `allowed_orgs` / `allowed_repos` policies cannot be loosened by user config.
- The OS-default **managed** file is always applied when present, even when `--system-config` / `SHEPHERD_SYSTEM_CONFIG` select a different system file (those overrides exist for tests and CI). The managed file wins over the override, and a managed file that cannot be read or parsed is a hard error (fail closed). See `config::load_effective_with_managed`.

---

## 6. Safety, Validation & Lifecycle

1. **Shipped-asset & collision protection**: Checks `installed.json` (`ShippedInventory`) and local files; never overwrites Herdr-shipped, unmanaged, or cross-repo assets. Collisions fail clearly and suggest `--as <new-name>`.
2. **Automated `--as` renaming**: When `--as` is used, Shepherd rewrites the layout filename, `"mod"` references in layout JSON, `mods/<old>/` paths in JS, palette command prefixes, and `keys.json` `layout:<old>`/`mod:<old>` sections.
3. **Staging & `herdr-app check`**: Mods are staged in a temporary directory and validated with `herdr-app check` (plus layout JSON & mod-ref validation) *before* copying into `~/.config/herdr-app/`. Missing `herdr-app` fails unless `--skip-check` is passed. Active layouts are left unchanged unless `--activate` is passed.
4. **Static capability audit & allowlists**: Scans for `exec`, `hc`, `fetch`, `fs` (`fs/promises`, `readTextFile`, `writeTextFile`), and non-JS helper scripts. `install` prompts if any capability is found (`--yes` to bypass); `update` re-prompts only when *new* capabilities appear relative to `audited_capabilities` in `lock.toml`.
5. **`keys.json` safety**: Previews proposed bindings, warns about opting out of Herdr default keymap upgrades, asks confirmation (or `--no-keys` to skip), never overwrites existing user bindings, backs up `keys.json`, and records added entries in `lock.toml` for clean removal.
6. **Drift protection, updates & rollback**: Tracks SHA-256 digests in `lock.toml` (ignoring `jsconfig.json` and `*.d.ts`). `update` and `remove` refuse to clobber locally modified files unless `--force` is passed. Before every `update` or `--force`, Shepherd snapshots the previous files into `~/.cache/shepherd/backups/`, enabling `shepherd rollback <pkg>` and automatic rollback on failure.

7. **Optional explanations (`src/explain.rs`)**: `inspect --explain` hands a prompt to a user-configured local command (`explain_command`, no shell, empty temp cwd, timeout, capped output). The package's code is untrusted: it only appears inside a per-run random boundary, and the answer is stripped of control and bidi characters, labelled AI-generated, and never alters the deterministic findings. `explain_allowed = false` in managed config disables it and cannot be overridden by the user.

---

## 7. Phased Implementation Roadmap

- **Phase 1 — Repos, Discovery & Validation**: `GitClient` clone/fetch/rev-parse, `repo add/list/remove/sync`, convention discovery (collection & single-package), `list`, `inspect`, static capability scanner, `validate` (for local & PR CI checks).
- **Phase 2 — Safe Install & Keys**: Pre-install staging + `herdr-app check`, `ShippedInventory` & collision guards, `--as` reference rewriting, layout dependency auto-resolution & ref-counting, `keys.json` safe merge & backup, `lock.toml` persistence, `--activate`.
- **Phase 3 — Updates, Drift, Rollback & Removal**: SHA-256 drift detection, `status`, `diff`, `update` (capability-diff prompting + snapshots), `rollback`, `remove` (ref-count + drift guards + `keys.json` cleanup).
- **Phase 4 — Authoring, Distribution & v2**: `export` (cleanly package local `~/.config/herdr-app` assets), prebuilt macOS/Linux binaries via GitHub Releases + Homebrew formula, and v2 `publish` (`gh pr create`).
