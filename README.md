<h1 align="center">shepherd</h1>

<p align="center">
  <strong>Install Herdr mods and layouts safely.</strong><br>
  Audit what a mod can do before it lands on your machine, pin it, and roll it back if it breaks.
</p>

<p align="center">
  <a href="https://github.com/mcilvena/shepherd/actions/workflows/ci.yml"><img src="https://github.com/mcilvena/shepherd/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0"></a>
</p>

Shepherd is a single-binary CLI for [Herdr](https://herdr.dev) (`herdr-app`). Point it at any layout or mod in the [herdr.dev gallery](https://herdr.dev/gallery/) or on GitHub and it shows you what the code can do (`exec`, `fetch`, filesystem access, `hc` calls) **before** anything is installed.

```console
$ shepherd inspect munza/herdr-mods:better-changes
Package:  better-changes (mod)
Repo:     munza/herdr-mods [ad-hoc] @ 35425e6
Summary:  Better Changes — A Git panel that looks like part of Herdr: a right sidebar with Changes and Commits tabs…
Validation:
  no issues
Capabilities: exec, filesystem
  [exec] better-changes/mods/better-changes/git/repository.js:3: imports `exec` from "herdr"
  [exec] better-changes/mods/better-changes/git/repository.js:63: invokes `exec()`
  [filesystem] better-changes/mods/better-changes/views/diff.js:186: invokes `readTextFile()`
  …

$ shepherd install munza/herdr-mods:better-changes
```

## Install

```sh
# macOS, Linux, Windows (Git Bash / WSL)
curl -fsSL https://raw.githubusercontent.com/mcilvena/shepherd/main/install.sh | sh
```

```powershell
# Windows (PowerShell)
irm https://raw.githubusercontent.com/mcilvena/shepherd/main/install.ps1 | iex
```

```sh
# From source
cargo install --git https://github.com/mcilvena/shepherd
```

Installer overrides: `SHEPHERD_VERSION` (default `latest`), `SHEPHERD_INSTALL_DIR` (default `~/.local/bin`), `SHEPHERD_REPO`.

## Quick start

Paste any herdr.dev gallery URL, or use `owner/repo`:

```sh
shepherd inspect herdr.dev/layouts/herdrdev/pasture      # audit first
shepherd install herdr.dev/layouts/herdrdev/pasture      # install, tracked in a lockfile
shepherd install munza/herdr-mods:better-changes      # one package from a collection repo
shepherd status                                          # what's installed, what drifted
shepherd update --all                                    # update, with backups
shepherd rollback pasture                                # undo the last update
shepherd remove pasture                                  # remove it cleanly
```

Gallery URLs work as written, including the `repo--package` form used for collection repos. They clone over HTTPS, so no GitHub SSH keys are needed.

## Why not just ask your agent to install it?

That is Herdr's built-in flow, and it is quick. Shepherd is for when you want more than a file copy:

| | Ask your agent | **Shepherd** |
|---|---|---|
| Shows what a mod can do (`exec`, `fetch`, filesystem) before install | No | **Yes** |
| Pins a package to a branch, tag or commit | Not by default | **Yes (`--ref`)** |
| Tracks installs with checksums and detects local edits | No | **Yes (`status`, `diff`)** |
| Backs up before updates, one-command rollback | No | **Yes** |
| Refuses to overwrite Herdr-shipped layouts and mods | Up to the agent | **Always** |
| Runs in CI and scripts | No | **Yes (`--json`, `validate`)** |

Prefer a panel to a terminal? Shepherd ships one too (see below), and [herdr-pkg](https://github.com/manastalukdar/herdr-pkg) is another take on managing mods from inside Herdr.

## What it protects you from

- **Surprise capabilities.** Static audit of every mod for `exec`, `fetch`, `hc` and filesystem use, with file and line numbers.
- **Silent overwrites.** Name collisions are refused (use `--as <name>` to install under another name), and Herdr-shipped assets are never touched.
- **Broken updates.** Mods are staged and checked with `herdr-app check` before being copied into place, and every update takes a snapshot you can `rollback` to.
- **Keybinding surprises.** A package's `keys.json` is merged only after you confirm.
- **Lost local edits.** SHA-256 tracking means `update` stops when you have changed an installed package, unless you pass `--force` (a backup is still saved).

## See it inside Herdr

This repository is also a Herdr mod. Install the **Shepherd panel** and open it from the command palette (**Shepherd: packages**):

```sh
shepherd install mcilvena/shepherd
```

- **Installed:** your packages, local edits and available updates.
- **Browse:** search the herdr.dev gallery (or paste a gallery link or `owner/repo`) and open any entry.
- **Audit, then install:** the panel shows every capability the package uses and where, before anything is installed. The install is pinned to the exact commit you reviewed. Install is one click, and only that click installs anything. It also says how the mod opens (docked, a palette popup, or a companion that needs a layout block) and, when it needs one, offers a prompt you can copy into your agent to add it to your layout.

The panel runs the same `shepherd` commands you would, so your organization's allowlist applies. Entries your policy would refuse are hidden. Keybindings are never merged from the panel; update, rollback and remove stay in the terminal.

The same search is available on the command line: `shepherd browse git --kind mod`.

## Share your own layout or mod

```sh
shepherd export my-layout ./my-layout-repo   # copies the layout and the mods it uses, minus Herdr-generated files
shepherd validate ./my-layout-repo           # convention, JSON, hygiene and capability checks
```

Repositories follow Herdr's own folder layout (`layouts/<name>.json`, `mods/<name>/`, optional `keys.json`, `RECIPE.md`, `preview.png`). No Shepherd-specific manifest is needed, so everything you publish still works with Herdr's own install flow.

`shepherd repo-init` scaffolds a new repository, and `shepherd validate` is built to run in CI on pull requests.

## For teams

Share a curated set of layouts and mods across an engineering organization:

```sh
shepherd config set default_repo acme/herdr-packages
shepherd install dev-cockpit
```

- Layered config: `~/.config/shepherd/config.toml` over optional system-wide defaults, so IT can ship defaults with MDM. See [Managing Shepherd with MDM](#managing-shepherd-with-mdm).
- `allowed_orgs` and `allowed_repos` restrict where packages may come from.
- GitHub Enterprise Server (`github_host`) and SSH or HTTPS (`git_protocol`) are supported, using your existing git credentials.

### Managing Shepherd with MDM

Deploy a policy file with your MDM or configuration-management tool:

| OS | Path |
|---|---|
| Linux | `/etc/shepherd/config.toml` |
| macOS | `/Library/Application Support/shepherd/config.toml` |
| Windows | `%PROGRAMDATA%\shepherd\config.toml` |

```toml
version = 1

# Packages may only come from these GitHub organizations...
allowed_orgs = ["acme", "acme-eng"]
# ...and/or exact repositories. If both are set, a package must satisfy both.
allowed_repos = ["acme/herdr-packages"]

# Optional defaults
default_repo = "acme/herdr-packages"
github_host  = "github.acme.com"     # GitHub Enterprise Server
git_protocol = "https"               # or "ssh"

# Pre-register shared repositories for everyone
[[repos]]
alias  = "acme"
remote = "acme/herdr-packages"
```

What the policy enforces:

- **Allowlists cannot be loosened.** A non-empty `allowed_orgs` / `allowed_repos` in the managed file always wins over the user's own `config.toml`, `--system-config` and `SHEPHERD_SYSTEM_CONFIG`.
- **Every route is checked.** `install`, `inspect`, `update`, `repo add`, and herdr.dev gallery URLs (checked against the real GitHub owner behind the entry). Local filesystem paths are refused while a policy is active.
- **Fails closed.** If the managed file exists but cannot be read or parsed, commands stop with an error instead of running without the policy.
- **Easy to verify.** `shepherd doctor` shows the managed file path and the effective allowlists.

What it does not do: Shepherd can only control Shepherd. Users can still ask an agent to install a mod, copy files into `~/.config/herdr-app/` or run their own build of the binary. For a hard guarantee, make the `shepherd` binary and the policy file root-owned and not writable by users, and combine this with your endpoint controls. On Windows, `%PROGRAMDATA%` is read from the environment, so lock down the environment as well.

## Commands

```text
shepherd doctor                  Check environment, tools, config, and Herdr home
shepherd list                    List installed and available layouts/mods
shepherd browse [query]          Search the herdr.dev gallery
shepherd inspect <package>       Show recipe, files, and capability audit (--explain: plain-language notes)
shepherd install <package>       Install a layout or mod safely
shepherd update [package|--all]  Update managed packages with drift checks and backups
shepherd rollback <package>      Restore the previous backup snapshot
shepherd remove <package>        Remove a managed package
shepherd status                  Show managed packages and local drift
shepherd diff <package>          Show local modifications against the lockfile
shepherd export <name> <dest>    Export a local layout/mod into a shareable folder
shepherd validate [path]         Validate a layout/mod repo (local and CI)
shepherd repo-init [path]        Scaffold a layout/mod repository
shepherd repo add|list|sync|remove   Manage shared repositories
shepherd config path|init|show|get|set|unset
```

Output is color-coded in a terminal (green for clean and success, yellow for updates and warnings, red for drift, errors and risky capabilities such as `exec`). Colors turn off automatically when piped or with `--json`, and respect `NO_COLOR`.

### Plain-language explanations (opt-in)

In the panel, the audit screen shows an **Explain in plain language** button for packages with capabilities. It runs the same command only when you click it.

`shepherd inspect --explain <package>` asks a local agent you choose to explain what the findings mean in plain language. Shepherd never talks to a model itself and does nothing until you set a command:

```sh
shepherd config set explain_command 'claude -p --tools ""'          # prompt on stdin
shepherd config set explain_command 'agy --sandbox --print={prompt}' # prompt in the argument
```

The command runs without a shell, in an empty temporary directory, with a time limit. Shepherd sends it the capability findings and the few lines of code around each one, wrapped so the agent is told to treat them as data. Add `--explain-context` to also share your OS and the names of your installed Herdr mods and layouts. Shepherd prints what it is about to send before it runs, and caches answers for identical prompts.

Things to know: the package's code goes to whatever your agent talks to, and Shepherd cannot tell whether the repository is private, so use a local model if that matters. The answer is AI-written and shown separately from the scanner's findings, which stay authoritative; terminal control characters are stripped from it. Administrators can turn the feature off with `explain_allowed = false` in the managed config.

Package identifiers: `name` (from `default_repo`), `alias/name`, `owner/repo:name`, a full Git URL, a `herdr.dev/{layouts,mods}/…` URL, or a GitHub folder link copied from your browser (`https://github.com/owner/repo/tree/main/path/to/package`). In a folder link the first segment after `tree/` is the ref, so for a branch name containing `/` use `--ref`, which also overrides the link's ref. Add `--json` to any command for machine-readable output.

## Development

```sh
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
cargo run -- doctor
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the safety model and design notes.

## Contributing

Contributions are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) first, and see [SECURITY.md](SECURITY.md) for reporting vulnerabilities privately.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
