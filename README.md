# shepard

A Rust CLI tool for safely managing and sharing [Herdr](https://herdr.dev) (`herdr-app`) layouts and mods via GitHub repositories across an engineering organization.

## Why Shepard?

Herdr stores its UI as files in `~/.config/herdr-app/` (`layouts/<name>.json`, `mods/<name>/`, `keys.json`), and hot-reloads changes live. Sharing those layouts and mods across ~800 engineers by hand is error-prone: name collisions, accidental overwrites of Herdr-shipped assets, unreviewed `exec` / `fetch` / `hc` calls in mods, and manual `keys.json` edits all create friction.

Shepard provides a single-binary CLI to add shared GitHub repositories, inspect packages before installing, install/update/remove them safely with drift detection, and validate them with `herdr-app check`.

## Design Highlights

- **Convention-only repositories**: Works directly with Herdr's native folder layout (`layouts/<name>.json`, `mods/<name>/`, optional `keys.json`, `RECIPE.md`, `preview.png`) — no Shepard-specific manifest required.
- **Hybrid GitHub access**: Uses the `git` CLI for cloning, caching, and pinning refs (inheriting engineers' existing SSH, SSO, and GHES credentials), with optional `gh` CLI integration for org discovery and PR workflows.
- **Safety-first lifecycle**: Protects Herdr-shipped layouts and mods via `installed.json`, prevents silent overwrites, tracks installed files with SHA-256 checksums, audits mod capabilities before install, and validates mods with `herdr-app check`.

## CLI Overview

```text
shepard doctor                  Check environment, tools, and Herdr home
shepard config path             Show resolved path to ~/.config/shepard/config.toml
shepard config init             Initialize config.toml (supports --default-repo)
shepard config show             Display effective configuration
shepard config get <key>        Read a config value (e.g. default_repo)
shepard config set <key> <val>  Set a config value (e.g. default_repo acme/herdr-packages)
shepard config unset <key>      Clear a config value
shepard repo-init [path]        Bootstrap a Herdr layout/mod repository (--kind collection|layout|mod)
shepard repo add <remote>       Register a shared GitHub/Git repository
shepard repo list               List configured repositories
shepard repo sync [alias]       Fetch latest commits for configured repos
shepard repo remove <alias>     Remove a configured repository
shepard list                    List installed and available layouts/mods
shepard inspect <package>       Inspect recipe, files, and capability audit
shepard install <package>       Install a layout or mod safely
shepard update [package|--all]  Update managed packages with drift checks
shepard remove <package>        Safely remove a managed package
shepard status                  Show managed packages and local drift
```

Configuration lives in `~/.config/shepard/config.toml` (override via `SHEPARD_CONFIG_DIR` or `--config-dir`), including `default_repo` for pointing an engineering org at a central shared repository.

> **Note:** Currently `shepard doctor`, `shepard config`, and `shepard repo-init` are functional; the remaining subcommands are wired in the CLI skeleton pending the design review in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Development

```sh
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
cargo run -- doctor
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full architecture, safety model, and open design questions.
