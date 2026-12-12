use crate::style;
use anstream::println;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::cli::RepoInitKind;
use crate::error::{Result, ShepherdError};
use crate::git::GitClient;

#[derive(Serialize)]
struct RepoInitOutput<'a> {
    path: &'a Path,
    kind: RepoInitKind,
    name: &'a str,
    git_initialized: bool,
    created_files: Vec<String>,
}

/// Execute `shepherd repo-init`.
pub fn run(
    path: &Path,
    kind: RepoInitKind,
    name: Option<&str>,
    with_example: bool,
    no_git: bool,
    force: bool,
    json_output: bool,
) -> Result<()> {
    let resolved_name = match name {
        Some(explicit) => explicit.to_string(),
        None => derive_default_name(path, kind)?,
    };
    validate_package_name(&resolved_name)?;

    let planned = build_planned_files(kind, &resolved_name, with_example);

    if !force {
        for (rel_path, _) in &planned {
            let full_path = path.join(rel_path);
            if full_path.exists() {
                return Err(ShepherdError::TargetExists(full_path));
            }
        }
    }

    fs::create_dir_all(path)?;
    for (rel_path, content) in &planned {
        let full_path = path.join(rel_path);
        if let Some(parent) = full_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&full_path, content)?;
    }

    let git_initialized = if !no_git && !path.join(".git").exists() {
        GitClient::init(path)?;
        true
    } else {
        false
    };

    let created_files: Vec<String> = planned
        .iter()
        .map(|(rel, _)| rel.to_string_lossy().into_owned())
        .collect();

    if json_output {
        let out = RepoInitOutput {
            path,
            kind,
            name: &resolved_name,
            git_initialized,
            created_files,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        let kind_label = match kind {
            RepoInitKind::Collection => "collection",
            RepoInitKind::Layout => "layout",
            RepoInitKind::Mod => "mod",
        };
        println!(
            "{} Herdr {kind_label} repo '{}' at {}",
            style::green(style::bold("Initialized")),
            style::name(&resolved_name),
            style::cyan(path.display())
        );
        println!(
            "  git init: {}",
            if git_initialized {
                "initialized"
            } else {
                "skipped"
            }
        );
        println!("  {}", style::dim("files:"));
        for file in &created_files {
            println!("    {} {file}", style::green("+"));
        }
    }

    Ok(())
}

fn derive_default_name(path: &Path, kind: RepoInitKind) -> Result<String> {
    let dir_for_name = if path == Path::new(".") {
        std::env::current_dir()?
    } else {
        path.to_path_buf()
    };

    let fallback = match kind {
        RepoInitKind::Collection => "herdr-packages",
        RepoInitKind::Layout | RepoInitKind::Mod => "my-herdr-pkg",
    };

    let candidate = dir_for_name
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_ascii_lowercase().replace(' ', "-"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.to_string());

    Ok(candidate)
}

/// Validate a Herdr package or repository name (`[a-z0-9][a-z0-9-_]*`).
pub fn validate_package_name(name: &str) -> Result<()> {
    if name.is_empty() {
        return Err(ShepherdError::InvalidPackageName {
            name: name.to_string(),
            reason: "name cannot be empty".to_string(),
        });
    }
    if name.contains("..") || name.contains('/') || name.contains('\\') {
        return Err(ShepherdError::InvalidPackageName {
            name: name.to_string(),
            reason: "name cannot contain path separators or '..'".to_string(),
        });
    }

    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        unreachable!("checked non-empty above");
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(ShepherdError::InvalidPackageName {
            name: name.to_string(),
            reason: "name must start with a lowercase letter or digit".to_string(),
        });
    }

    if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err(ShepherdError::InvalidPackageName {
            name: name.to_string(),
            reason: "name may only contain lowercase letters, digits, '-' and '_'".to_string(),
        });
    }

    Ok(())
}

fn build_planned_files(
    kind: RepoInitKind,
    name: &str,
    with_example: bool,
) -> Vec<(PathBuf, String)> {
    let mut files = vec![(PathBuf::from(".gitignore"), gitignore_template())];

    match kind {
        RepoInitKind::Collection => {
            files.push((PathBuf::from("README.md"), collection_readme_template(name)));
            if with_example {
                files.push((
                    PathBuf::from("example-panel/mods/example-panel/mod.json"),
                    mod_json_template("example-panel"),
                ));
                files.push((
                    PathBuf::from("example-panel/mods/example-panel/main.js"),
                    mod_main_js_template("ExamplePanel", "example-panel"),
                ));
                files.push((
                    PathBuf::from("example-panel/RECIPE.md"),
                    recipe_template("example-panel", "mod"),
                ));
            }
        }
        RepoInitKind::Mod => {
            files.push((PathBuf::from("README.md"), mod_readme_template(name)));
            files.push((PathBuf::from("RECIPE.md"), recipe_template(name, "mod")));
            files.push((
                PathBuf::from(format!("mods/{name}/mod.json")),
                mod_json_template(name),
            ));
            files.push((
                PathBuf::from(format!("mods/{name}/main.js")),
                mod_main_js_template(&to_pascal_case(name), name),
            ));
        }
        RepoInitKind::Layout => {
            files.push((PathBuf::from("README.md"), layout_readme_template(name)));
            files.push((PathBuf::from("RECIPE.md"), recipe_template(name, "layout")));
            files.push((
                PathBuf::from(format!("layouts/{name}.json")),
                layout_json_template(),
            ));
            files.push((
                PathBuf::from(format!("mods/{name}/mod.json")),
                mod_json_template(name),
            ));
            files.push((
                PathBuf::from(format!("mods/{name}/main.js")),
                mod_main_js_template(&to_pascal_case(name), name),
            ));
        }
    }

    files
}

fn to_pascal_case(name: &str) -> String {
    let mut out = String::new();
    for part in name.split(['-', '_']).filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
    }
    if out.is_empty() {
        "HerdrMod".to_string()
    } else {
        out
    }
}

fn gitignore_template() -> String {
    "\
# Herdr-generated support and runtime files
jsconfig.json
*.d.ts
*.error
*.reset-*
node_modules/
.DS_Store
"
    .to_string()
}

fn collection_readme_template(name: &str) -> String {
    format!(
        "\
# {name}

Shared Herdr (`herdr-app`) layouts and mods managed via `shepherd`.

## Repository Structure

Each shared package lives in its own top-level folder following Herdr's native file layout:

```text
<package-name>/
  layouts/<name>.json   # Optional layout definition
  mods/<name>/          # Mod folder(s): mod.json, main.js, link.js, assets
  keys.json             # Optional keybindings snippet
  RECIPE.md             # Brief & behavior specification
  preview.png           # Screenshot of the layout or mod
```

## Using with Shepherd

Set this repository as your default source:

```sh
shepherd config set default_repo <org>/{name}
```

## Contributing

1. Add a new folder under the repository root using Herdr's native structure.
2. Validate every mod before opening a pull request:
   ```sh
   herdr-app check <package-name>/mods/<mod-name>
   ```
3. Include a `RECIPE.md` and `preview.png`.
"
    )
}

fn mod_readme_template(name: &str) -> String {
    format!(
        "\
# {name}

A Herdr (`herdr-app`) mod packaged for sharing via `shepherd` and GitHub (topic: `herdr-mod`).

## Validate Locally

```sh
herdr-app check mods/{name}
```
"
    )
}

fn layout_readme_template(name: &str) -> String {
    format!(
        "\
# {name}

A Herdr (`herdr-app`) layout packaged for sharing via `shepherd` and GitHub (topic: `herdr-layout`).

## Validate Locally

```sh
herdr-app check mods/{name}
```

Save a screenshot as `preview.png` before sharing.
"
    )
}

fn recipe_template(name: &str, kind: &str) -> String {
    format!(
        "\
# {name}

A Herdr {kind} shared via `shepherd`.

## What you see

Describe the regions, sizes, colors, and typography shown on screen.

## How it behaves

Describe agent statuses (`working`, `blocked`, `done`, `idle`), clicks, keys, and hovers.

## Built from

List the layout node tree / mods, shipped Herdr mods used, `herdr` API calls, and external commands.

## Watch out

Note setup assumptions, limits, or edge cases.

## Done when

- `herdr-app check mods/{name}` exits 0.
"
    )
}

fn mod_json_template(name: &str) -> String {
    format!("{{\n  \"place\": \"none\",\n  \"title\": \"{name}\"\n}}\n")
}

fn mod_main_js_template(class_name: &str, mod_name: &str) -> String {
    format!(
        "\
import {{ View, div }} from \"gpui-kit\";
import {{ v_flex }} from \"gpui-base\";
import {{ theme }} from \"herdr\";

export default class {class_name} extends View {{
  init(_props, _cx) {{}}

  render(_cx) {{
    const t = theme();
    return v_flex()
      .size_full()
      .bg(t.surface)
      .p(12)
      .text_size(13)
      .child(div().text_color(t.foreground).child(\"{mod_name}\"));
  }}
}}
"
    )
}

fn layout_json_template() -> String {
    "\
{
  \"id\": \"root\",
  \"type\": \"row\",
  \"children\": [
    {
      \"id\": \"sidebar\",
      \"type\": \"column\",
      \"size\": { \"px\": 260 },
      \"children\": [
        { \"id\": \"spaces\", \"type\": \"block\", \"content\": { \"mod\": \"spaces\" } },
        { \"id\": \"agents\", \"type\": \"block\", \"content\": { \"mod\": \"agents\" } }
      ]
    },
    {
      \"id\": \"work\",
      \"type\": \"column\",
      \"children\": [
        { \"id\": \"tabs\", \"type\": \"block\", \"size\": { \"px\": 30 }, \"content\": { \"mod\": \"tabs\" } },
        {
          \"id\": \"main\",
          \"type\": \"block\",
          \"content\": {
            \"tab\": \"active\",
            \"pane\": {
              \"gap\": 6,
              \"radius\": 6,
              \"border\": { \"width\": 1, \"color\": \"border\" },
              \"focus\": { \"width\": 1, \"color\": \"accent\" }
            }
          }
        }
      ]
    }
  ]
}
"
    .to_string()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn package_name_validation_enforces_safe_identifiers() {
        assert!(validate_package_name("my-mod_1").is_ok());
        assert!(validate_package_name("a").is_ok());

        assert!(validate_package_name("").is_err());
        assert!(validate_package_name("../bad").is_err());
        assert!(validate_package_name("Foo").is_err());
        assert!(validate_package_name("foo bar").is_err());
        assert!(validate_package_name("a/b").is_err());
    }

    #[test]
    fn planned_files_match_herdr_conventions_and_valid_json() {
        let collection = build_planned_files(RepoInitKind::Collection, "acme-herdr", false);
        let paths: Vec<_> = collection.iter().map(|(p, _)| p.clone()).collect();
        assert_eq!(
            paths,
            vec![PathBuf::from(".gitignore"), PathBuf::from("README.md")]
        );

        let with_example = build_planned_files(RepoInitKind::Collection, "acme-herdr", true);
        assert!(
            with_example
                .iter()
                .any(|(p, _)| p == &PathBuf::from("example-panel/mods/example-panel/mod.json"))
        );

        let mod_files = build_planned_files(RepoInitKind::Mod, "pr-badge", false);
        let mod_json = mod_files
            .iter()
            .find(|(p, _)| p == &PathBuf::from("mods/pr-badge/mod.json"))
            .expect("mod.json present");
        let parsed_mod: Value = serde_json::from_str(&mod_json.1).expect("valid mod.json");
        assert_eq!(parsed_mod["place"], "none");

        let layout_files = build_planned_files(RepoInitKind::Layout, "acme-dash", false);
        let layout_json = layout_files
            .iter()
            .find(|(p, _)| p == &PathBuf::from("layouts/acme-dash.json"))
            .expect("layout json present");
        let parsed_layout: Value = serde_json::from_str(&layout_json.1).expect("valid layout json");
        assert_eq!(parsed_layout["id"], "root");
    }
}
