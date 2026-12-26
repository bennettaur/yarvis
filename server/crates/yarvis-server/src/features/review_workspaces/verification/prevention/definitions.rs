//! Whether a cited line defines a command the repo already runs. A suggestion
//! has to join one, and the model naming it isn't proof that it exists.

use serde_json::{Map, Value};

use super::Place;

/// Files a repo's commands are run from, wherever they are in it.
const CONFIG_FILES: [&str; 18] = [
    ".gitlab-ci.yml",
    ".lefthook.yaml",
    ".lefthook.yml",
    ".mise.toml",
    ".pre-commit-config.yaml",
    "GNUmakefile",
    "Justfile",
    "Makefile",
    "Taskfile.yaml",
    "Taskfile.yml",
    "azure-pipelines.yaml",
    "azure-pipelines.yml",
    "justfile",
    "lefthook.yaml",
    "lefthook.yml",
    "makefile",
    "mise.toml",
    "package.json",
];

/// Folders whose own files do the same.
const CONFIG_FOLDERS: [&str; 3] = [".circleci/", ".github/workflows/", ".husky/"];

/// Folders whose config files are test data or another project's.
const NOT_THE_REPOS: [&str; 8] = [
    "__fixtures__",
    "__tests__",
    "fixtures",
    "node_modules",
    "spec",
    "test",
    "testdata",
    "tests",
];

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

pub(super) fn is_command_file(path: &str) -> bool {
    let in_folder = CONFIG_FOLDERS
        .iter()
        .any(|f| path.strip_prefix(f).is_some_and(|file| !file.contains('/')));
    !path.split('/').any(|part| NOT_THE_REPOS.contains(&part))
        && (in_folder || CONFIG_FILES.contains(&file_name(path)))
}

/// Whether the line at `place` defines the command `name` in `head`, and
/// `base`, the file before the PR, has it too.
pub(super) fn is_defined(place: &Place, name: &str, head: &str, base: &str) -> bool {
    let at = usize::try_from(place.line)
        .ok()
        .and_then(|n| n.checked_sub(1));
    let lines: Vec<&str> = head.lines().collect();
    let Some((at, line)) = at.and_then(|n| Some((n, lines.get(n)?.trim()))) else {
        return false;
    };
    if !is_command_file(&place.path) {
        return false;
    }
    let words: Vec<&str> = name.split_whitespace().collect();
    match file_name(&place.path) {
        "package.json" => script_at(line).is_some_and(|(script, command)| {
            let has = |text: &str| {
                serde_json::from_str::<Value>(text).is_ok_and(|p| p["scripts"][&script] == command)
            };
            runs_script(&words, &script) && has(head) && has(base)
        }),
        _ => {
            let before: Vec<&str> = base.lines().collect();
            let mut same = (0..before.len()).filter(|n| before[*n].trim() == line);
            defines(&place.path, &lines, at, &words)
                && same.any(|n| defines(&place.path, &before, n, &words))
        }
    }
}

/// The name and command of the `"name": "command"` pair on a line of package.json.
fn script_at(line: &str) -> Option<(String, String)> {
    let pair = format!("{{{}}}", line.trim_end_matches(','));
    let pair: Map<String, Value> = serde_json::from_str(&pair).ok()?;
    let (script, command) = pair.into_iter().next()?;
    Some((script, command.as_str()?.to_string()))
}

fn runs_script(words: &[&str], script: &str) -> bool {
    matches!(words, [.., "run" | "npm" | "pnpm" | "yarn" | "bun", last] if *last == script)
}

/// Keys whose value is a command, or whose list or block holds one a line.
const COMMAND_KEYS: [&str; 7] = ["bash", "cmd", "cmds", "command", "entry", "run", "script"];

/// Whether line `at` of a config file is the command `words`, or defines the
/// task they run.
fn defines(path: &str, lines: &[&str], at: usize, words: &[&str]) -> bool {
    let line = lines[at].trim();
    if words.is_empty() || line.starts_with('#') || line.starts_with("//") {
        return false;
    }
    let target = |name: &str| {
        let rest = line.strip_prefix(name).map(str::trim_start);
        rest.is_some_and(|r| r.starts_with(':') && !r.starts_with(":="))
    };
    let file = file_name(path);
    let is_make = matches!(file, "Makefile" | "makefile" | "GNUmakefile");
    let is_just = matches!(file, "Justfile" | "justfile");
    let is_mise = matches!(file, "mise.toml" | ".mise.toml");
    let command = match words {
        ["make", name] if is_make && target(name) => return true,
        ["just", name] if is_just && target(name) => return true,
        ["mise", "run" | "r", name] if is_mise && line == format!("[tasks.{name}]") => {
            return true;
        }
        _ if is_make || is_just => lines[at]
            .starts_with(char::is_whitespace)
            .then(|| line.trim_start_matches(['@', '-'])),
        _ if is_mise => key_value(line, '=')
            .filter(|(key, _)| *key == "run")
            .map(|(_, value)| value),
        _ if path.starts_with(".husky/") => Some(line),
        _ => yaml_command(lines, at),
    };
    // The rest of a command that began on the line above.
    let goes_on = at > 0 && lines[at - 1].trim_end().ends_with('\\');
    !goes_on && command.is_some_and(|c| runs(c, words))
}

fn key_value(line: &str, separator: char) -> Option<(&str, &str)> {
    let (key, value) = line.split_once(separator)?;
    Some((key.trim(), value.trim()))
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The command on a line of YAML: the value of a command key, an item of its
/// list, or a line of its `|` block.
fn yaml_command<'a>(lines: &[&'a str], at: usize) -> Option<&'a str> {
    let line = lines[at].trim();
    let item = line.strip_prefix("- ").map(str::trim_start);
    let opens = |line: &'a str| {
        let line = line.trim();
        key_value(line.strip_prefix("- ").unwrap_or(line), ':')
            .filter(|(key, _)| COMMAND_KEYS.contains(key))
            .map(|(_, value)| value)
    };
    // The nearest line above that this one is inside.
    let parent = lines[..at].iter().rev().find(|above| {
        let same_list = above.trim_start().starts_with("- ") && item.is_some();
        let inside = indent(above) < indent(lines[at])
            // A list may sit level with its key.
            || indent(above) == indent(lines[at]) && item.is_some() && !same_list;
        !above.trim().is_empty() && inside
    });
    match (parent.and_then(|above| opens(above)), item) {
        (Some(block), _) if block.starts_with('|') => Some(line),
        (Some(""), Some(item)) if opens(line).is_none() => Some(item),
        _ => opens(line),
    }
}

/// Whether `words` are all of one of the commands on a line.
fn runs(line: &str, words: &[&str]) -> bool {
    let line = line.split(" #").next().unwrap_or(line).trim();
    let unquoted = ['"', '\'']
        .into_iter()
        .find_map(|q| line.strip_prefix(q)?.strip_suffix(q));
    unquoted
        .unwrap_or(line)
        .split(['&', '|', ';'])
        .any(|command| command.split_whitespace().eq(words.iter().copied()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defined(path: &str, line: u64, name: &str, head: &str, base: &str) -> bool {
        let place = Place {
            path: path.into(),
            line,
        };
        is_defined(&place, name, head, base)
    }

    const PACKAGE: &str = r#"{
  "name": "web",
  "scripts": {
    "lint": "biome lint .",
    "test": "bun test"
  }
}
"#;

    #[test]
    fn a_package_script_is_the_one_on_its_line() {
        let at = |line, name| defined("package.json", line, name, PACKAGE, PACKAGE);
        for name in [
            "npm run lint",
            "bun run lint",
            "yarn lint",
            "mise exec -- bun run lint",
        ] {
            assert!(at(4, name), "{name}");
        }
        assert!(at(5, "npm test"));
        assert!(!at(4, "npm run check"));
        assert!(!at(4, "lint"));
        assert!(!at(5, "npm run lint"));
        // Not a script, though it is a pair of strings.
        assert!(!at(2, "npm run name"));
        assert!(!at(0, "npm run lint"));
        assert!(!at(99, "npm run lint"));
    }

    #[test]
    fn a_config_line_is_the_whole_command() {
        let at = |path: &str, line: &str, name: &str| defined(path, 1, name, line, line);
        let ci = ".github/workflows/ci.yml";
        assert!(at(ci, "      - run: bun run check", "bun run check"));
        assert!(at(
            "lefthook.yml",
            "run: bunx biome check --write {staged_files}",
            "bunx biome check --write {staged_files}"
        ));
        assert!(at(ci, "- run: cd web && bun test # quick", "bun test"));
        assert!(at("mise.toml", "run = \"bun run check\"", "bun run check"));
        assert!(at("Makefile", "\t@bun run check", "bun run check"));
        assert!(at(".husky/pre-commit", "npm test", "npm test"));
        assert!(at("Makefile", "lint: deps", "make lint"));
        assert!(at("mise.toml", "[tasks.lint]", "mise run lint"));
        for (path, line, name) in [
            (ci, "- run: bun run check:write", "bun run check"),
            (ci, "# - run: bun run check", "bun run check"),
            (ci, "lint:", "make lint"),
            (ci, "run: bun test", "run"),
            (ci, "- run: bun run check", ""),
            (ci, "- run: bun run check", "bun run"),
            (ci, "- run: mise exec -- bun run check", "bun run check"),
            (ci, "- name: Lint", "Lint"),
            (ci, "branches: [main]", "main"),
            (ci, "bun run check", "bun run check"),
            ("lefthook.yml", "glob: src", "src"),
            ("Makefile", "lint := yes", "make lint"),
            ("Makefile", "linter: deps", "make lint"),
        ] {
            assert!(!at(path, line, name), "{path}: {line} / {name}");
        }
    }

    #[test]
    fn a_yaml_block_or_list_holds_commands_only_under_a_command_key() {
        let ci = "steps:
  - name: Lint
    run: |
      bun install

      bun run check
      bun run long \\
        bun test
    env:
      MODE: bun run mode
  - with:
      args: |
        bun run args
script:
- bun run listed
needs:
  - bun run needed
";
        let holds = |line: u64, name: &str| {
            let words = ci.lines().nth(line as usize - 1).unwrap();
            assert!(words.contains(name), "{line}: {words}");
            defined(".github/workflows/ci.yml", line, name, ci, ci)
        };
        assert!(holds(4, "bun install"));
        assert!(holds(6, "bun run check"));
        assert!(holds(15, "bun run listed"));
        for (line, name) in [
            (2, "Lint"),
            (8, "bun test"),
            (10, "bun run mode"),
            (13, "bun run args"),
            (17, "bun run needed"),
        ] {
            assert!(!holds(line, name), "{line}: {name}");
        }
    }

    #[test]
    fn a_command_has_to_be_on_the_base_too() {
        let empty = r#"{ "scripts": {} }"#;
        assert!(!defined("package.json", 4, "npm run lint", PACKAGE, empty));
        let changed = PACKAGE.replace("biome lint .", "true");
        assert!(!defined(
            "package.json",
            4,
            "npm run lint",
            &changed,
            PACKAGE
        ));
        let line = "- run: bun run check";
        assert!(!defined(
            ".github/workflows/ci.yml",
            1,
            "bun run check",
            line,
            "on: push"
        ));
    }

    #[test]
    fn only_the_repos_own_config_defines_a_command() {
        for path in [
            "src/a.ts",
            "README.md",
            "tests/fixtures/package.json",
            ".husky/_/husky.sh",
            "biome.json",
        ] {
            assert!(!is_command_file(path), "{path}");
            assert!(
                !defined(path, 1, "npm test", "npm test", "npm test"),
                "{path}"
            );
        }
        assert!(is_command_file("apps/web/package.json"));
    }
}
