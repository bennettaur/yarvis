//! The app's own reasons a person must look at a PR, from the files it
//! touches. This doesn't depend on the reviewer: a change to CI, the
//! dependencies, the tests that guard it or the instructions agents read
//! always goes to the user, whatever the reviewer answered.

use super::super::review_run::one_line;

/// How many paths a reason names before it says how many more there are.
const PATHS_SHOWN: usize = 3;
const MAX_PATH_CHARS: usize = 120;

/// Lockfiles: in the changed-file list but kept out of the diff body, where
/// they would crowd out the code.
pub const LOCKFILES: [&str; 16] = [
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
    "composer.lock",
    "go.sum",
    "flake.lock",
    "mix.lock",
    "Podfile.lock",
];

const MANIFESTS: [&str; 17] = [
    "Cargo.toml",
    "package.json",
    "go.mod",
    "Gemfile",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "Pipfile",
    "composer.json",
    "build.gradle",
    "build.gradle.kts",
    "settings.gradle",
    "pom.xml",
    "Package.swift",
    "Podfile",
    "mise.toml",
    ".tool-versions",
];

/// One kind of file a person must look at, in the order the reason lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sensitive {
    Ci,
    Dependencies,
    RemovedTests,
    AgentInstructions,
    GitAndShell,
}

impl Sensitive {
    const ALL: [Self; 5] = [
        Self::Ci,
        Self::Dependencies,
        Self::RemovedTests,
        Self::AgentInstructions,
        Self::GitAndShell,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Ci => "CI config",
            Self::Dependencies => "dependency manifests or lockfiles",
            Self::RemovedTests => "deleted or renamed tests",
            Self::AgentInstructions => "instructions agents or reviewers read",
            Self::GitAndShell => "git hooks, attributes or shell setup",
        }
    }
}

/// One line of `git diff --name-status`: its status letter, and the old and
/// new paths (the same path unless it was renamed or copied).
struct Change<'a> {
    status: char,
    old: &'a str,
    new: &'a str,
}

fn parse(line: &str) -> Option<Change<'_>> {
    let mut parts = line.split('\t');
    let status = parts.next()?.chars().next()?;
    let old = parts.next()?;
    let new = parts.next().unwrap_or(old);
    Some(Change { status, old, new })
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn is_ci(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".github/", ".gitlab/", ".circleci/", ".buildkite/"]
        .iter()
        .any(|dir| lower.starts_with(dir))
        || matches!(
            lower.as_str(),
            ".gitlab-ci.yml" | ".travis.yml" | "azure-pipelines.yml" | "bitbucket-pipelines.yml"
        )
        || file_name(&lower) == "jenkinsfile"
}

fn is_dependency(path: &str) -> bool {
    let name = file_name(path);
    LOCKFILES.contains(&name)
        || MANIFESTS.contains(&name)
        || (name.starts_with("requirements") && name.ends_with(".txt"))
}

fn is_test(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = file_name(&lower);
    lower
        .split('/')
        .any(|segment| matches!(segment, "test" | "tests" | "__tests__" | "spec" | "specs"))
        || [".test.", ".spec.", "_test."]
            .iter()
            .any(|marker| name.contains(marker))
        || name.starts_with("test_")
}

fn is_agent_instructions(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with(".claude/")
        || lower.contains("/.claude/")
        || matches!(
            file_name(&lower),
            "claude.md" | "agents.md" | "codeowners" | ".mcp.json"
        )
}

fn is_git_or_shell(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.starts_with(".githooks/")
        || lower.starts_with(".husky/")
        || matches!(
            file_name(&lower),
            ".gitattributes"
                | ".gitmodules"
                | "lefthook.yml"
                | "lefthook.yaml"
                | ".pre-commit-config.yaml"
                | ".envrc"
        )
}

fn kinds(change: &Change<'_>) -> Vec<Sensitive> {
    let touched = [change.old, change.new];
    let any = |test: fn(&str) -> bool| touched.iter().any(|p| test(p));
    let mut kinds = Vec::new();
    if any(is_ci) {
        kinds.push(Sensitive::Ci);
    }
    if any(is_dependency) {
        kinds.push(Sensitive::Dependencies);
    }
    if matches!(change.status, 'D' | 'R') && is_test(change.old) {
        kinds.push(Sensitive::RemovedTests);
    }
    if any(is_agent_instructions) {
        kinds.push(Sensitive::AgentInstructions);
    }
    if any(is_git_or_shell) {
        kinds.push(Sensitive::GitAndShell);
    }
    kinds
}

/// The app's reason the PR needs a person, from `git diff --name-status`
/// output and whether the diff the reviewer got was cut short. `None` when
/// nothing calls for one.
pub fn app_flag(name_status: &str, diff_truncated: bool) -> Option<String> {
    let changes: Vec<Change<'_>> = name_status.lines().filter_map(parse).collect();
    let mut parts = Vec::new();
    for kind in Sensitive::ALL {
        let paths: Vec<String> = changes
            .iter()
            .filter(|c| kinds(c).contains(&kind))
            .map(|c| one_line(c.new, MAX_PATH_CHARS))
            .collect();
        if paths.is_empty() {
            continue;
        }
        let mut shown = paths
            .iter()
            .take(PATHS_SHOWN)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if paths.len() > PATHS_SHOWN {
            shown.push_str(&format!(" and {} more", paths.len() - PATHS_SHOWN));
        }
        parts.push(format!("{} ({shown})", kind.label()));
    }
    let mut reason = Vec::new();
    if !parts.is_empty() {
        reason.push(format!("The change touches {}.", parts.join("; ")));
    }
    if diff_truncated {
        reason.push("The diff was too big for the reviewer to see whole.".to_string());
    }
    (!reason.is_empty()).then(|| reason.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_code_changes_need_no_person() {
        assert_eq!(
            app_flag("M\tsrc/a.rs\nA\tsrc/b.rs\nA\ttests/new.rs\n", false),
            None
        );
    }

    #[test]
    fn each_sensitive_kind_is_named_with_its_paths() {
        let flag = app_flag(
            "M\t.github/workflows/ci.yml\n\
             M\tCargo.toml\nM\tCargo.lock\n\
             D\tsrc/auth.test.ts\n\
             R087\ttests/login.rs\ttests/old_login.rs\n\
             A\tdocs/CLAUDE.md\n\
             M\t.gitattributes\n",
            false,
        )
        .unwrap();
        assert_eq!(
            flag,
            "The change touches CI config (.github/workflows/ci.yml); dependency manifests or \
             lockfiles (Cargo.toml, Cargo.lock); deleted or renamed tests (src/auth.test.ts, \
             tests/old_login.rs); instructions agents or reviewers read (docs/CLAUDE.md); git \
             hooks, attributes or shell setup (.gitattributes)."
        );
    }

    #[test]
    fn an_added_or_edited_test_is_fine_but_a_rename_out_of_tests_is_not() {
        assert_eq!(app_flag("M\tsrc/a.test.ts\nA\ttests/b.rs\n", false), None);
        assert!(app_flag("R100\ttests/b.rs\tsrc/b.rs\n", false).is_some());
    }

    #[test]
    fn a_long_list_is_counted_and_a_cut_diff_is_flagged() {
        let flag = app_flag(
            "M\t.github/a.yml\nM\t.github/b.yml\nM\t.github/c.yml\nM\t.github/d.yml\n",
            true,
        )
        .unwrap();
        assert!(flag.contains("(.github/a.yml, .github/b.yml, .github/c.yml and 1 more)"));
        assert!(flag.ends_with("The diff was too big for the reviewer to see whole."));
        assert_eq!(
            app_flag("", true).as_deref(),
            Some("The diff was too big for the reviewer to see whole.")
        );
    }
}
