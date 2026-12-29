//! The app's own reasons a person must look at a PR, from the files it
//! touches. This doesn't depend on the reviewer: a change to CI, the build,
//! the dependencies, the tests that guard it or the instructions agents read
//! always goes to the user, whatever the reviewer answered.
//!
//! The file list comes from `git diff --raw -z`, so a path git would quote
//! (a tab, a newline, a quote or non-ASCII in it) is matched as it is, and a
//! submodule bump shows by its mode.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};

use super::super::review_run::one_line;

/// How many paths a reason names before it says how many more there are.
const PATHS_SHOWN: usize = 3;
const MAX_PATH_CHARS: usize = 120;

/// The mode git gives a submodule's entry.
const GITLINK_MODE: &str = "160000";

/// Lockfiles: in the changed-file list but kept out of the diff body, where
/// they would crowd out the code.
pub const LOCKFILES: [&str; 17] = [
    "Cargo.lock",
    "bun.lock",
    "bun.lockb",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "uv.lock",
    "Pipfile.lock",
    "Gemfile.lock",
    "gems.locked",
    "composer.lock",
    "go.sum",
    "flake.lock",
    "mix.lock",
    "Podfile.lock",
];

/// Lower-case file names that declare dependencies or pin a toolchain.
const MANIFESTS: [&str; 23] = [
    "cargo.toml",
    "package.json",
    "go.mod",
    "gemfile",
    "gems.rb",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "pipfile",
    "composer.json",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "pom.xml",
    "package.swift",
    "podfile",
    "mise.toml",
    ".mise.toml",
    "mise.local.toml",
    ".tool-versions",
    ".nvmrc",
    ".python-version",
    ".node-version",
];

/// One kind of file a person must look at, in the order the reason lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sensitive {
    Ci,
    Build,
    Dependencies,
    RemovedTests,
    AgentInstructions,
    GitAndShell,
    Submodules,
    BinaryText,
    Compiled,
}

impl Sensitive {
    const ALL: [Self; 9] = [
        Self::Ci,
        Self::Build,
        Self::Dependencies,
        Self::RemovedTests,
        Self::AgentInstructions,
        Self::GitAndShell,
        Self::Submodules,
        Self::BinaryText,
        Self::Compiled,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Ci => "CI config",
            Self::Build => "build scripts or tool config",
            Self::Dependencies => "dependency manifests, lockfiles or toolchain pins",
            Self::RemovedTests => "deleted or renamed tests",
            Self::AgentInstructions => "instructions agents or reviewers read",
            Self::GitAndShell => "git hooks, attributes or shell setup",
            Self::Submodules => "submodules",
            Self::BinaryText => "files git shows as binary that aren't a known binary type",
            Self::Compiled => "compiled or packaged code",
        }
    }
}

/// One entry of `git diff --raw`: its status letter, both modes, and the old
/// and new paths (the same path unless it was renamed or copied).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub status: char,
    old_mode: String,
    new_mode: String,
    pub old: String,
    pub new: String,
}

/// Parses `git diff --raw -z` output: a `:old new oldsha newsha STATUS` record
/// then one path, or two for a rename or copy, each ending in NUL.
pub fn parse_raw(raw: &str) -> Vec<Change> {
    let mut fields = raw.split('\0');
    let mut changes = Vec::new();
    while let Some(meta) = fields.next() {
        let Some(meta) = meta.strip_prefix(':') else {
            continue;
        };
        let parts: Vec<&str> = meta.split(' ').collect();
        let [old_mode, new_mode, _, _, status] = parts[..] else {
            continue;
        };
        let Some(letter) = status.chars().next() else {
            continue;
        };
        let Some(old) = fields.next() else {
            break;
        };
        let new = if matches!(letter, 'R' | 'C') {
            match fields.next() {
                Some(new) => new,
                None => break,
            }
        } else {
            old
        };
        changes.push(Change {
            status: letter,
            old_mode: old_mode.to_string(),
            new_mode: new_mode.to_string(),
            old: old.to_string(),
            new: new.to_string(),
        });
    }
    changes
}

/// The paths `git diff --numstat -z` shows as binary (`-` for both counts).
/// A rename's record leaves its path empty and gives the old and new paths
/// as the next two fields.
pub fn binary_paths(numstat: &str) -> Vec<String> {
    let mut fields = numstat.split('\0');
    let mut binary = Vec::new();
    while let Some(record) = fields.next() {
        let mut parts = record.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            let _old = fields.next();
            match fields.next() {
                Some(new) => new,
                None => break,
            }
        } else {
            path
        };
        if added == "-" && deleted == "-" {
            binary.push(path.to_string());
        }
    }
    binary
}

/// The changed-file list as the reviewer reads it: one `STATUS\tpath` line
/// per change, with control characters spelled out so a path can't break a
/// line.
pub fn changed_files_text(changes: &[Change]) -> String {
    let shown = |path: &str| -> String {
        path.chars()
            .flat_map(|c| {
                let escaped: Vec<char> = if c.is_control() {
                    c.escape_default().collect()
                } else {
                    vec![c]
                };
                escaped
            })
            .collect()
    };
    let mut text = String::new();
    for change in changes {
        let mode = if change.old_mode == GITLINK_MODE || change.new_mode == GITLINK_MODE {
            " (submodule)"
        } else {
            ""
        };
        if change.old == change.new {
            text.push_str(&format!(
                "{}\t{}{mode}\n",
                change.status,
                shown(&change.new)
            ));
        } else {
            text.push_str(&format!(
                "{}\t{}\t{}{mode}\n",
                change.status,
                shown(&change.old),
                shown(&change.new)
            ));
        }
    }
    text
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Whether a directory named `dir` is anywhere in the path, at the top or
/// nested.
fn has_dir(lower: &str, dir: &str) -> bool {
    lower.starts_with(&format!("{dir}/")) || lower.contains(&format!("/{dir}/"))
}

fn is_ci(lower: &str) -> bool {
    [
        ".github",
        ".gitlab",
        ".circleci",
        ".buildkite",
        ".gitea",
        ".forgejo",
        ".woodpecker",
    ]
    .iter()
    .any(|dir| lower.starts_with(&format!("{dir}/")))
        || matches!(
            lower,
            ".gitlab-ci.yml"
                | ".travis.yml"
                | "azure-pipelines.yml"
                | "bitbucket-pipelines.yml"
                | ".drone.yml"
                | ".woodpecker.yml"
        )
        || file_name(lower) == "jenkinsfile"
}

fn is_build(lower: &str) -> bool {
    let name = file_name(lower);
    matches!(
        name,
        "build.rs"
            | "makefile"
            | "gnumakefile"
            | "dockerfile"
            | ".npmrc"
            | ".yarnrc"
            | ".yarnrc.yml"
            | ".pnpmfile.cjs"
            | "rust-toolchain"
            | "rust-toolchain.toml"
    ) || name.ends_with(".mk")
        || name.starts_with("dockerfile.")
        || name.ends_with(".dockerfile")
        || lower.ends_with(".cargo/config")
        || lower.ends_with(".cargo/config.toml")
        || has_dir(lower, ".devcontainer")
        || name.starts_with("vite.config.")
        || name.starts_with("vitest.config.")
        || (name.starts_with("tsconfig") && name.ends_with(".json"))
        || (name.starts_with("docker-compose")
            && (name.ends_with(".yml") || name.ends_with(".yaml")))
        || matches!(
            name,
            "bunfig.toml" | "conftest.py" | "justfile" | "taskfile.yml" | "cmakelists.txt"
        )
        || name.ends_with(".bzl")
        || is_tauri_config(name)
        || under(lower, "src-tauri/capabilities/")
        || lower.ends_with(".vscode/tasks.json")
}

/// Tauri's config, which can set the commands a build runs: `tauri.conf.json`,
/// `tauri.conf.json5` or `Tauri.toml`, and the platform files merged over it,
/// such as `tauri.linux.conf.json`. A file passed with `--config` can have any
/// name, so only one named in the same style is recognised.
fn is_tauri_config(name: &str) -> bool {
    let json = name.ends_with(".json") || name.ends_with(".json5");
    name.starts_with("tauri.") && (name.ends_with(".toml") || (json && name.contains(".conf.")))
}

/// Whether `lower` is `path` (a file) or inside it (ending in `/`), at the
/// repo root or below any folder.
fn under(lower: &str, path: &str) -> bool {
    if path.ends_with('/') {
        lower.starts_with(path) || lower.contains(&format!("/{path}"))
    } else {
        lower == path || lower.ends_with(&format!("/{path}"))
    }
}

pub fn is_lockfile(path: &str) -> bool {
    let name = file_name(path);
    LOCKFILES.iter().any(|lock| lock.eq_ignore_ascii_case(name))
}

fn is_dependency(lower: &str) -> bool {
    let name = file_name(lower);
    is_lockfile(lower)
        || MANIFESTS.contains(&name)
        || (name.starts_with("requirements") && name.ends_with(".txt"))
}

fn is_test(lower: &str) -> bool {
    let name = file_name(lower);
    lower
        .split('/')
        .any(|segment| matches!(segment, "test" | "tests" | "__tests__" | "spec" | "specs"))
        || [".test.", ".spec.", "_test."]
            .iter()
            .any(|marker| name.contains(marker))
        || name.starts_with("test_")
}

fn is_agent_instructions(lower: &str) -> bool {
    [
        ".claude",
        ".cursor",
        ".codex",
        ".yarvis",
        ".clinerules",
        // The prompts Yarvis's own agents and routines run on.
        "agents/definitions",
        "heads_down/routines",
    ]
    .iter()
    .any(|dir| has_dir(lower, dir))
        || matches!(
            file_name(lower),
            "claude.md"
                | "claude.local.md"
                | "agents.md"
                | "gemini.md"
                | ".cursorrules"
                | ".windsurfrules"
                | ".clinerules"
                | "codeowners"
                | ".mcp.json"
        )
}

fn is_git_or_shell(lower: &str) -> bool {
    has_dir(lower, ".githooks")
        || has_dir(lower, ".husky")
        || matches!(
            file_name(lower),
            ".gitattributes"
                | ".gitmodules"
                | "lefthook.yml"
                | "lefthook.yaml"
                | "lefthook-local.yml"
                | "lefthook-local.yaml"
                | ".lefthook.yml"
                | ".lefthook.yaml"
                | ".pre-commit-config.yaml"
                | ".envrc"
        )
}

/// File types that are binary by nature and run nothing: images, fonts,
/// archives and media. Any other file whose diff git shows as binary may be
/// text git was told, or tricked by a NUL byte, into hiding from the
/// reviewer.
pub fn is_binary_type(lower: &str) -> bool {
    const IMAGES: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "icns", "tif", "tiff", "avif", "heic",
        "psd",
    ];
    const FONTS: &[&str] = &["ttf", "otf", "woff", "woff2", "eot"];
    const MEDIA: &[&str] = &[
        "mp3", "wav", "ogg", "flac", "m4a", "aac", "mp4", "mov", "webm", "avi", "mkv",
    ];
    let Some((_, ext)) = file_name(lower).rsplit_once('.') else {
        return false;
    };
    is_archive(lower)
        || [IMAGES, FONTS, MEDIA]
            .iter()
            .any(|kind| kind.contains(&ext))
}

/// The PR review floor lets one through, since an archive runs nothing by
/// itself. Decision checks report one, since it can hold code they can't read.
pub fn is_archive(lower: &str) -> bool {
    const ARCHIVES: [&str; 8] = ["zip", "gz", "tgz", "bz2", "xz", "zst", "7z", "rar"];
    file_name(lower)
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ARCHIVES.contains(&ext))
}

/// Compiled or packaged code: what runs can't be read from the diff, whether
/// or not git shows it as binary.
fn is_compiled(lower: &str) -> bool {
    const COMPILED: [&str; 9] = [
        "jar", "class", "wasm", "so", "dylib", "dll", "exe", "o", "a",
    ];
    file_name(lower)
        .rsplit_once('.')
        .is_some_and(|(_, ext)| COMPILED.contains(&ext))
}

/// Paths in a tree that differ only in case, each pair as `A and a`. On a
/// case-insensitive disk they land on one file, so a link or file can stand
/// in for another. Folders count, so a file `A` and a file `a/x` clash.
pub fn case_clashes<'a>(paths: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut seen: HashMap<String, &str> = HashMap::new();
    let mut clashes = BTreeSet::new();
    for path in paths {
        let mut end = 0;
        for segment in path.split('/') {
            end += segment.len();
            let prefix = &path[..end];
            end += 1;
            match seen.entry(prefix.to_lowercase()) {
                Entry::Occupied(first) if *first.get() != prefix => {
                    clashes.insert(format!("{} and {prefix}", first.get()));
                }
                Entry::Occupied(_) => {}
                Entry::Vacant(slot) => {
                    slot.insert(prefix);
                }
            }
        }
    }
    clashes.into_iter().collect()
}

fn kinds(change: &Change, binary: &[String]) -> Vec<Sensitive> {
    let touched = [change.old.to_lowercase(), change.new.to_lowercase()];
    let any = |test: fn(&str) -> bool| touched.iter().any(|p| test(p));
    let mut kinds = Vec::new();
    if any(is_ci) {
        kinds.push(Sensitive::Ci);
    }
    if any(is_build) {
        kinds.push(Sensitive::Build);
    }
    if any(is_dependency) {
        kinds.push(Sensitive::Dependencies);
    }
    if matches!(change.status, 'D' | 'R') && is_test(&touched[0]) {
        kinds.push(Sensitive::RemovedTests);
    }
    if any(is_agent_instructions) {
        kinds.push(Sensitive::AgentInstructions);
    }
    if any(is_git_or_shell) {
        kinds.push(Sensitive::GitAndShell);
    }
    if change.old_mode == GITLINK_MODE || change.new_mode == GITLINK_MODE {
        kinds.push(Sensitive::Submodules);
    }
    if any(is_compiled) {
        kinds.push(Sensitive::Compiled);
    }
    if binary.contains(&change.new) && !is_binary_type(&touched[1]) && !is_compiled(&touched[1]) {
        kinds.push(Sensitive::BinaryText);
    }
    kinds
}

/// What the app flags in a PR's head: the changes, the repo's protected paths,
/// the paths whose diff git shows as binary, paths in the tree that differ only
/// in case, and whether the diff the reviewer got was cut short.
pub struct FloorInput<'a> {
    pub changes: &'a [Change],
    pub protected: &'a [String],
    pub binary: &'a [String],
    pub case_clashes: &'a [String],
    pub diff_truncated: bool,
}

/// Whether `path` is the protected file, or inside the protected folder.
/// Case is ignored, since on a Mac both names are the same file.
fn protects(protected: &str, path: &str) -> bool {
    let (protected, path) = (protected.to_lowercase(), path.to_lowercase());
    path.strip_prefix(&protected)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Up to `PATHS_SHOWN` of `paths`, then a count of the rest.
fn listed(paths: &[String]) -> String {
    let mut shown = paths
        .iter()
        .take(PATHS_SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > PATHS_SHOWN {
        shown.push_str(&format!(" and {} more", paths.len() - PATHS_SHOWN));
    }
    shown
}

/// The app's reason the PR needs a person. `None` when nothing calls for one.
pub fn app_flag(input: &FloorInput<'_>) -> Option<String> {
    let mut parts = Vec::new();
    for kind in Sensitive::ALL {
        let paths: Vec<String> = input
            .changes
            .iter()
            .filter(|c| kinds(c, input.binary).contains(&kind))
            .map(|c| one_line(&c.new.escape_debug().to_string(), MAX_PATH_CHARS))
            .collect();
        if !paths.is_empty() {
            parts.push(format!("{} ({})", kind.label(), listed(&paths)));
        }
    }
    let protected: Vec<String> = input
        .changes
        .iter()
        .filter_map(|c| {
            // The old path too, since moving a file out changes the folder.
            [&c.new, &c.old]
                .into_iter()
                .find(|path| input.protected.iter().any(|p| protects(p, path)))
        })
        .map(|path| one_line(&path.escape_debug().to_string(), MAX_PATH_CHARS))
        .collect();
    if !protected.is_empty() {
        parts.push(format!(
            "paths you protect in this repo's settings ({})",
            listed(&protected)
        ));
    }
    if !input.case_clashes.is_empty() {
        let clashes: Vec<String> = input
            .case_clashes
            .iter()
            .map(|c| one_line(&c.escape_debug().to_string(), MAX_PATH_CHARS))
            .collect();
        parts.push(format!(
            "paths that differ only in case ({})",
            listed(&clashes)
        ));
    }
    let mut reason = Vec::new();
    if !parts.is_empty() {
        reason.push(format!("The change touches {}.", parts.join("; ")));
    }
    if input.diff_truncated {
        reason.push("The diff was too big for the reviewer to see whole.".to_string());
    }
    (!reason.is_empty()).then(|| reason.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flag_of(changes: &[Change], binary: &[String], diff_truncated: bool) -> Option<String> {
        app_flag(&FloorInput {
            changes,
            protected: &[],
            binary,
            case_clashes: &[],
            diff_truncated,
        })
    }

    /// `git diff --raw -z` output for name-status style lines, for tests.
    fn raw(lines: &[&str]) -> Vec<Change> {
        let mut text = String::new();
        for line in lines {
            let mut parts = line.split('\t');
            let status = parts.next().unwrap();
            let mode = if status.ends_with('G') {
                "160000"
            } else {
                "100644"
            };
            let status = status.trim_end_matches('G');
            text.push_str(&format!(":{mode} {mode} aaaaaaa bbbbbbb {status}\0"));
            for path in parts {
                text.push_str(path);
                text.push('\0');
            }
        }
        parse_raw(&text)
    }

    fn flag(lines: &[&str]) -> Option<String> {
        flag_of(&raw(lines), &[], false)
    }

    #[test]
    fn a_protected_path_needs_a_person() {
        let protected = ["src/billing".to_string(), "schema.sql".to_string()];
        let flag = |line: &str| {
            app_flag(&FloorInput {
                changes: &raw(&[line]),
                protected: &protected,
                binary: &[],
                case_clashes: &[],
                diff_truncated: false,
            })
        };
        for (touched, named) in [
            ("M\tsrc/billing/refund.rs", "(src/billing/refund.rs)"),
            ("M\tSchema.sql", "(Schema.sql)"),
            (
                "R100\tsrc/billing/refund.rs\tsrc/refund.rs",
                "(src/billing/refund.rs)",
            ),
        ] {
            let reason = flag(touched).unwrap_or_else(|| panic!("{touched} passed"));
            assert!(reason.contains("paths you protect"), "{reason}");
            assert!(reason.contains(named), "{reason}");
        }
        for other in ["M\tsrc/billing_page.rs", "M\tdocs/schema.sql"] {
            assert_eq!(flag(other), None, "{other}");
        }
    }

    #[test]
    fn plain_code_changes_need_no_person() {
        assert_eq!(
            flag(&["M\tsrc/a.rs", "A\tsrc/b.rs", "A\ttests/new.rs"]),
            None
        );
    }

    #[test]
    fn each_sensitive_kind_is_named_with_its_paths() {
        let flag = flag(&[
            "M\t.github/workflows/ci.yml",
            "M\tCargo.toml",
            "M\tCargo.lock",
            "D\tsrc/auth.test.ts",
            "R087\ttests/login.rs\ttests/old_login.rs",
            "A\tdocs/CLAUDE.md",
            "M\t.gitattributes",
        ])
        .unwrap();
        assert_eq!(
            flag,
            "The change touches CI config (.github/workflows/ci.yml); dependency manifests, \
             lockfiles or toolchain pins (Cargo.toml, Cargo.lock); deleted or renamed tests \
             (src/auth.test.ts, tests/old_login.rs); instructions agents or reviewers read \
             (docs/CLAUDE.md); git hooks, attributes or shell setup (.gitattributes)."
        );
    }

    #[test]
    fn a_path_git_would_quote_still_matches() {
        for path in [
            ".github/workflows/c\u{e9}.yml",
            ".github/workflows/a\tb.yml",
            ".github/workflows/a\nb.yml",
            ".github/workflows/a\"b.yml",
        ] {
            let line = format!("A\t{path}");
            assert!(flag(&[&line]).unwrap().contains("CI config"), "{path:?}");
        }
        let text = changed_files_text(&raw(&["A\t.github/a\nb.yml"]));
        assert_eq!(text, "A\t.github/a\\nb.yml\n");
    }

    #[test]
    fn the_added_files_are_flagged_case_insensitively() {
        for path in [
            "build.rs",
            "crates/x/build.rs",
            ".cargo/config.toml",
            "Makefile",
            "docker/Dockerfile.dev",
            ".npmrc",
            ".yarnrc.yml",
            ".pnpmfile.cjs",
            "rust-toolchain.toml",
            ".devcontainer/devcontainer.json",
            ".vscode/tasks.json",
            "gems.rb",
            "gems.locked",
            ".mise.toml",
            "mise.local.toml",
            ".nvmrc",
            ".python-version",
            "CARGO.TOML",
            "CLAUDE.local.md",
            "GEMINI.md",
            ".cursor/rules/a.mdc",
            ".cursorrules",
            ".codex/config.toml",
            ".yarvis/brief.md",
            "src/features/agents/definitions/triage.md",
            "src/features/heads_down/routines/retro.md",
            "web/.husky/pre-commit",
            "tools/.githooks/pre-push",
            "lefthook-local.yml",
            ".lefthook.yml",
            ".gitea/workflows/a.yml",
            ".forgejo/workflows/a.yml",
            ".drone.yml",
            ".woodpecker/a.yml",
        ] {
            let line = format!("M\t{path}");
            assert!(flag(&[&line]).is_some(), "{path}");
        }
    }

    #[test]
    fn a_submodule_bump_and_a_binary_diff_of_an_unknown_type_are_flagged() {
        let flag = flag(&["MG\tvendor/lib"]).unwrap();
        assert!(flag.contains("submodules (vendor/lib)"), "{flag}");
        let changes = raw(&[
            "M\tsrc/a.rs",
            "M\tdata/blob.custom",
            "M\tlogo.png",
            "M\tdata.zip",
            "M\tlib/x.WASM",
        ]);
        let binary = binary_paths(
            "-\t-\tsrc/a.rs\0-\t-\tdata/blob.custom\0-\t-\tlogo.png\0-\t-\tdata.zip\0-\t-\tlib/x.WASM\0",
        );
        let flag = flag_of(&changes, &binary, false).unwrap();
        assert!(
            flag.contains(
                "files git shows as binary that aren't a known binary type (src/a.rs, data/blob.custom)"
            ),
            "{flag}"
        );
        assert!(
            !flag.contains("logo.png") && !flag.contains("data.zip"),
            "{flag}"
        );
        assert!(
            flag.contains("compiled or packaged code (lib/x.WASM)"),
            "{flag}"
        );
        assert!(
            !flag.contains("known binary type (src/a.rs, data/blob.custom, lib"),
            "{flag}"
        );
    }

    #[test]
    fn compiled_code_is_flagged_even_when_git_shows_it_as_text() {
        for path in [
            "app.jar", "A.class", "m.wasm", "lib.so", "x.dylib", "y.dll", "z.exe", "o.o", "l.a",
        ] {
            let line = format!("A\t{path}");
            let flag = flag(&[&line]).unwrap();
            assert!(flag.contains("compiled or packaged code"), "{path}: {flag}");
        }
    }

    #[test]
    fn paths_differing_only_in_case_are_found_folders_included() {
        assert_eq!(
            case_clashes([
                "src/a.rs",
                "README.md",
                "readme.md",
                "A",
                "a/x",
                "b/c",
                "B/d"
            ]),
            ["A and a", "README.md and readme.md", "b and B"]
        );
        assert!(case_clashes(["src/a.rs", "src/b.rs", "docs/a.md"]).is_empty());
        let flag = app_flag(&FloorInput {
            changes: &[],
            protected: &[],
            binary: &[],
            case_clashes: &["A and a".into()],
            diff_truncated: false,
        })
        .unwrap();
        assert!(
            flag.contains("paths that differ only in case (A and a)"),
            "{flag}"
        );
    }

    #[test]
    fn build_and_agent_config_of_every_listed_kind_is_flagged() {
        for path in [
            "vite.config.ts",
            "web/vitest.config.mjs",
            "src-tauri/tauri.conf.json",
            "src-tauri/tauri.conf.json5",
            "src-tauri/tauri.linux.conf.json",
            "src-tauri/tauri.release.conf.json",
            "src-tauri/tauri.conf.release.json",
            "src-tauri/Tauri.toml",
            "src-tauri/Tauri.macos.toml",
            "desktop/tauri.conf.json",
            "app/src-tauri/capabilities/default.json",
            "bunfig.toml",
            "tsconfig.json",
            "packages/a/tsconfig.build.json",
            "tests/conftest.py",
            "Justfile",
            "Taskfile.yml",
            "docker-compose.yml",
            "docker-compose.dev.yaml",
            "CMakeLists.txt",
            "tools/defs.bzl",
            ".windsurfrules",
            ".clinerules",
            ".clinerules/style.md",
        ] {
            let line = format!("M\t{path}");
            assert!(flag(&[&line]).is_some(), "{path}");
        }
        assert_eq!(flag(&["M\tsrc/tauri.conf.json.md"]), None);
        assert_eq!(flag(&["M\tsrc/lib/tauri.ts", "M\tdocs/tauri.json"]), None);
    }

    #[test]
    fn numstat_renames_give_the_new_path() {
        assert_eq!(
            binary_paths("1\t2\tsrc/a.rs\0-\t-\t\0old.rs\0new.rs\0"),
            ["new.rs"]
        );
    }

    #[test]
    fn an_added_or_edited_test_is_fine_but_a_rename_out_of_tests_is_not() {
        assert_eq!(flag(&["M\tsrc/a.test.ts", "A\ttests/b.rs"]), None);
        assert!(flag(&["R100\ttests/b.rs\tsrc/b.rs"]).is_some());
    }

    #[test]
    fn a_long_list_is_counted_and_a_cut_diff_is_flagged() {
        let changes = raw(&[
            "M\t.github/a.yml",
            "M\t.github/b.yml",
            "M\t.github/c.yml",
            "M\t.github/d.yml",
        ]);
        let flag = flag_of(&changes, &[], true).unwrap();
        assert!(flag.contains("(.github/a.yml, .github/b.yml, .github/c.yml and 1 more)"));
        assert!(flag.ends_with("The diff was too big for the reviewer to see whole."));
        assert_eq!(
            flag_of(&[], &[], true).as_deref(),
            Some("The diff was too big for the reviewer to see whole.")
        );
    }
}
