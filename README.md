# shepherd

[![CI](https://github.com/mcilvena/shepherd/actions/workflows/ci.yml/badge.svg)](https://github.com/mcilvena/shepherd/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

A Rust CLI tool for safely managing and sharing [Herdr](https://herdr.dev) (`herdr-app`) layouts and mods via GitHub repositories across an engineering organization.

## Why Shepherd?

Herdr stores its UI as files in `~/.config/herdr-app/` (`layouts/<name>.json`, `mods/<name>/`, `keys.json`), and hot-reloads changes live. Sharing those layouts and mods across ~800 engineers by hand is error-prone: name collisions, accidental overwrites of Herdr-shipped assets, unreviewed `exec` / `fetch` / `hc` calls in mods, and manual `keys.json` edits all create friction.

Shepherd provides a single-binary CLI to add shared GitHub repositories, inspect packages before installing, install/update/remove them safely with drift detection and rollback snapshots, and validate them with `herdr-app check`.

## Installation

**macOS, Linux, & Windows (Git Bash / WSL):**

```sh
curl -fsSL https://raw.githubusercontent.com/mcilvena/shepherd/main/install.sh | sh
```

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/mcilvena/shepherd/main/install.ps1 | iex
```

**From source (Cargo):**

```sh
cargo install --git https://github.com/mcilvena/shepherd
```

Installer environment overrides: `SHEPHERD_VERSION` (default `latest`), `SHEPHERD_INSTALL_DIR` (default `~/.local/bin` on Unix/Git Bash, `%LOCALAPPDATA%\Programs\shepherd\bin` on PowerShell), and `SHEPHERD_REPO` (default `mcilvena/shepherd`).

## Design Highlights

- **Convention-only repositories**: Works directly with Herdr's native folder layout (`layouts/<name>.json`, `mods/<name>/`, optional `keys.json`, `RECIPE.md`, `preview.png`) — no Shepherd-specific manifest required.
- **Hybrid GitHub access**: Uses the `git` CLI for cloning, caching, and pinning refs (inheriting engineers' existing SSH, SSO, and GHES credentials), with optional `gh` CLI integration for org discovery.
- **Safety-first lifecycle**: Protects Herdr-shipped layouts and mods via `installed.json`, prevents silent overwrites, stages & validates mods with `herdr-app check` before copying, tracks files with SHA-256 checksums, snapshots backups before updates, and audits mod capabilities before install.
- **Enterprise-ready config**: Supports `~/.config/shepherd/config.toml` layered over optional system-wide defaults (`/etc/shepherd/config.toml` on Linux, `/Library/Application Support/shepherd/config.toml` on macOS) for `default_repo`, `github_host`, `git_protocol`, `allowed_orgs`, and `allowed_repos`.

## CLI Overview

```text
shepherd doctor                  Check environment, tools, config, and Herdr home
shepherd config path             Show resolved path to ~/.config/shepherd/config.toml
shepherd config init             Initialize config.toml (supports --default-repo)
shepherd config show             Display effective configuration (--user for user-only)
shepherd config get <key>        Read a config value (e.g. default_repo, github_host)
shepherd config set <key> <val>  Set a config value (e.g. default_repo acme/herdr-packages)
shepherd config unset <key>      Clear a config value
shepherd repo-init [path]        Bootstrap a Herdr layout/mod repository (--kind collection|layout|mod)
shepherd repo add <remote>       Register a shared GitHub/Git repository
shepherd repo list               List configured repositories
shepherd repo sync [alias]       Fetch latest commits for configured repos
shepherd repo remove <alias>     Remove a configured repository
shepherd list                    List installed and available layouts/mods
shepherd inspect <package>       Inspect recipe, files, and capability audit
shepherd install <package>       Install a layout or mod safely
shepherd update [package|--all]  Update managed packages with drift checks & backups
shepherd rollback <package>      Restore a package to its previous backup snapshot
shepherd remove <package>        Safely remove a managed package
shepherd status                  Show managed packages and local drift
shepherd diff <package>          Show local modifications against lockfile state
shepherd export <name> <dest>    Export a local Herdr layout/mod into a shareable folder
shepherd validate [path]         Validate a layout/mod repo (for local & PR CI checks)
```

> **Note:** Currently `shepherd doctor`, `shepherd config`, `shepherd repo-init`, `shepherd repo` (`add`/`list`/`remove`/`sync`), `shepherd list`, `shepherd inspect`, `shepherd install`, `shepherd update`, `shepherd rollback`, `shepherd remove`, `shepherd status`, `shepherd diff`, and `shepherd validate` are functional; `shepherd export` is wired in the CLI skeleton according to the phased roadmap in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Development

```sh
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo run -- doctor
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full architecture, safety model, and phased roadmap.

## Contributing

Contributions are welcome! Please read [CONTRIBUTING.md](CONTRIBUTING.md) before opening a pull request, and see [SECURITY.md](SECURITY.md) for reporting security vulnerabilities privately.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
