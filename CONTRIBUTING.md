# Contributing to Shepherd

Thank you for your interest in contributing to **Shepherd**!

## Prerequisites

- Rust 1.85+ (`rustup` with `rustfmt` and `clippy`)
- `git`
- Optional: `gh` (GitHub CLI) and `herdr-app` (for live mod validation checks)

## Local Checks

Before opening a pull request, ensure formatting, lints, and all tests pass:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

> **Note:** Integration tests in `tests/cli.rs` must always use isolated `TempDir` paths via `--herdr-home`, `--config-dir`, and `--system-config` — never modify `~/.config/herdr-app` or `~/.config/shepherd` during tests.

## Pull Request Workflow

1. Fork the repository and create a branch from `main`.
2. Keep pull requests focused on a single concern and include unit/integration tests for new behavior.
3. Update `README.md` or `docs/ARCHITECTURE.md` if you change CLI flags, config keys, or architectural behavior.
4. Reference any related issue in the PR description.

## Licensing

By contributing to Shepherd, you agree that your contributions will be dual-licensed under the terms of both the [MIT License](LICENSE-MIT) and the [Apache License, Version 2.0](LICENSE-APACHE).
