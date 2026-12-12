# Shepherd panel

A read-only Herdr panel that shows what the [`shepherd`](https://github.com/mcilvena/shepherd) CLI manages in this Herdr home: installed layouts and mods, their commit, local edits, and available updates.

Open it from the command palette: **Shepherd: installed packages**.

## Requirements

The `shepherd` binary must be on your `PATH` (see the README for install options). The panel runs `shepherd status --json` and refreshes every minute or when you press Refresh.

## What it can do

Nothing destructive. It only runs `shepherd status --json`. To update, roll back or remove packages, use the CLI, which audits capabilities and asks before it changes anything:

```sh
shepherd update --all
shepherd rollback <package>
shepherd remove <package>
```

## Install

```sh
shepherd install mcilvena/shepherd
```
