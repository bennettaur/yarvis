//! Tells a command that failed on the PR's code from one this machine
//! couldn't run: its tool or a dependency isn't installed, or it needed the
//! network the sandbox blocks.
//!
//! The PR's code writes the output this reads, so it can always fake the
//! answer. That gains it little: the result is shown as "couldn't run" with
//! the output, and never counts as a pass. An unclear case is a failure.

use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::test_commands::parse_test_counts;
use super::test_sandbox::SandboxedRun;

/// The shell's exit code for a program that doesn't exist, and the sandbox
/// helper's for one it can't start.
const COMMAND_NOT_FOUND: i32 = 127;
const PACKAGE_SCRIPTS: [&str; 5] = ["test", "typecheck", "lint", "check", "build"];
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

/// Messages naming a tool that isn't installed. The first group is its name.
static MISSING_TOOL: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        re(
            r"(?m)^(?:\S*/)?(?:ba|da|z)?sh: (?:line \d+: |\d+: )?([\w@./+-]{1,80}): (?:command )?not found\s*$",
        ),
        re(r#"(?m)Command "([\w@./+-]{1,80})" not found"#),
        re(r"(?m)^error: no such command: `([\w-]{1,80})`"),
        re(r"(?m)^error: '([\w.-]{1,80})' is not installed for the toolchain"),
        // The interpreter's own message for `python -m <tool>`.
        re(r"(?m)^\S*python[\d.]*: No module named ([\w-]{1,80})\s*$"),
    ]
});

/// The same without the shell's name, which a test's own message could match,
/// so it counts only with the shell's exit code.
static NOT_FOUND: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?m)(?:^|: )([\w@./+-]{1,80}): (?:command )?not found\s*$"));

/// Messages naming a tool or set of dependencies without a name to quote.
const MISSING_SETUP: &[(&str, &str)] = &[
    ("Unable to locate a Java Runtime", "Java isn't installed"),
    (
        "xcrun: error: invalid active developer path",
        "the Xcode command line tools aren't installed",
    ),
    (
        "Run `bundle install` to install missing gems",
        "its gems aren't installed",
    ),
    (
        "the dependency is not available, run \"mix deps.get\"",
        "its Mix dependencies aren't installed",
    ),
];

const NETWORK_BLOCKED: &[&str] = &[
    "getaddrinfo ENOTFOUND",
    "getaddrinfo EAI_AGAIN",
    "Could not resolve host",
    "Couldn't resolve host",
    "failed to lookup address information",
    "dial tcp: lookup ",
    "java.net.UnknownHostException",
    "Temporary failure in name resolution",
    "nodename nor servname provided, or not known",
];

static MISSING_NODE_MODULE: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    vec![
        // Not `error TS2307: Cannot find module`, which can be the PR's mistake.
        re(r#"(?:Error|error): Cannot find (?:module|package) ['"]([^'"\n]{1,200})['"]"#),
        re(r"(?m)^\s*Cannot find module '([^'\n]{1,200})' from '"),
    ]
});
static MISSING_PYTHON_MODULE: LazyLock<Regex> =
    LazyLock::new(|| re(r"ModuleNotFoundError: No module named '([\w.]{1,200})'"));
static PACKAGE_NAME: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(?:@[a-z0-9_.-]+/)?[a-z0-9_-][a-z0-9_.-]*"));

const PYTHON_MANIFESTS: [&str; 6] = [
    "pyproject.toml",
    "requirements.txt",
    "requirements-dev.txt",
    "setup.cfg",
    "setup.py",
    "Pipfile",
];

/// What the machine lacked for `run` of `argv` in the copy, or `None` when it
/// passed, was stopped, or failed for any other reason or an unclear one.
pub fn what_was_missing(argv: &[String], run: &SandboxedRun, copy_root: &Path) -> Option<String> {
    let exit_code = run.exit_code.filter(|code| *code != 0)?;
    let output = &run.output;
    // Some tests passed, so what they need is here and a failure is real.
    if parse_test_counts(argv, output).is_some_and(|counts| counts.total > counts.failed) {
        return None;
    }
    if let Some(tool) = MISSING_TOOL
        .iter()
        .find_map(|pattern| pattern.captures(output))
        // Package managers say the same of a script the PR took away.
        .filter(|tool| !PACKAGE_SCRIPTS.contains(&&tool[1]))
    {
        return Some(format!("`{}` isn't installed", &tool[1]));
    }
    if exit_code == COMMAND_NOT_FOUND {
        return Some(match NOT_FOUND.captures(output) {
            Some(tool) => format!("`{}` isn't installed", &tool[1]),
            None => "a program it needs isn't installed".into(),
        });
    }
    if let Some((_, reason)) = MISSING_SETUP
        .iter()
        .find(|(message, _)| output.contains(message))
    {
        return Some((*reason).into());
    }
    if let Some(package) = missing_package(output, copy_root) {
        return Some(format!("the package `{package}` isn't installed"));
    }
    NETWORK_BLOCKED
        .iter()
        .any(|message| output.contains(message))
        .then(|| "it needed the network, which the sandbox blocks".into())
}

/// The first package the output says is missing, when every module it names is
/// one the PR's manifests ask for and the copy lacks. A module that is one of
/// the PR's own files, or that no manifest names, is the PR's mistake.
fn missing_package(output: &str, copy_root: &Path) -> Option<String> {
    let mut first = None;
    for pattern in MISSING_NODE_MODULE.iter() {
        for caps in pattern.captures_iter(output) {
            let package = PACKAGE_NAME.find(&caps[1])?.as_str();
            if !node_package_missing(package, copy_root) {
                return None;
            }
            first.get_or_insert_with(|| package.to_string());
        }
    }
    for caps in MISSING_PYTHON_MODULE.captures_iter(output) {
        let package = caps[1].split('.').next()?;
        if !python_package_declared(package, copy_root) {
            return None;
        }
        first.get_or_insert_with(|| package.to_string());
    }
    first
}

fn node_package_missing(package: &str, copy_root: &Path) -> bool {
    let installed = copy_root.join("node_modules").join(package);
    if std::fs::symlink_metadata(installed).is_ok() {
        return false;
    }
    let Some(manifest) = read_manifest(&copy_root.join("package.json")) else {
        return false;
    };
    let manifest: serde_json::Value = serde_json::from_str(&manifest).unwrap_or_default();
    ["dependencies", "devDependencies", "optionalDependencies"]
        .iter()
        .any(|key| manifest[key].get(package).is_some())
}

fn python_package_declared(package: &str, copy_root: &Path) -> bool {
    let normal = |text: &str| text.to_lowercase().replace('_', "-");
    let name = re(&format!(
        r"(?m)(?:^|[^\w.-]){}(?:$|[^\w.-])",
        regex::escape(&normal(package))
    ));
    PYTHON_MANIFESTS
        .iter()
        .filter_map(|file| read_manifest(&copy_root.join(file)))
        .any(|text| name.is_match(&normal(&text)))
}

/// A manifest's text. The PR's commands may have replaced it with a link or a
/// pipe, so neither is opened.
fn read_manifest(path: &Path) -> Option<String> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_MANIFEST_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, text) in files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn missing(argv: &str, code: i32, output: &str, copy: &tempfile::TempDir) -> Option<String> {
        let argv: Vec<String> = argv.split(' ').map(String::from).collect();
        let run = SandboxedRun {
            exit_code: Some(code),
            output: output.into(),
            duration_ms: 10,
            ..SandboxedRun::default()
        };
        what_was_missing(&argv, &run, copy.path())
    }

    #[test]
    fn names_a_tool_that_isnt_installed() {
        let copy = copy(&[]);
        for (argv, code, output, tool) in [
            (
                "bun run lint",
                127,
                "$ eslint .\nsh: eslint: command not found\n",
                "eslint",
            ),
            ("npm run lint", 127, "sh: 1: eslint: not found\n", "eslint"),
            (
                "yarn eslint .",
                1,
                "error Command \"eslint\" not found.\n",
                "eslint",
            ),
            (
                "cargo nextest run",
                101,
                "error: no such command: `nextest`\n",
                "nextest",
            ),
            (
                "cargo clippy",
                1,
                "error: 'cargo-clippy' is not installed for the toolchain 'stable'\n",
                "cargo-clippy",
            ),
            (
                "python3 -m pytest",
                1,
                "/usr/bin/python3: No module named pytest\n",
                "pytest",
            ),
        ] {
            assert_eq!(
                missing(argv, code, output, &copy),
                Some(format!("`{tool}` isn't installed")),
                "{output}"
            );
        }
        assert_eq!(
            missing(
                "ruff check",
                127,
                "cannot run ruff: No such file or directory\n",
                &copy
            )
            .as_deref(),
            Some("a program it needs isn't installed")
        );
    }

    #[test]
    fn says_when_the_network_was_needed() {
        let copy = copy(&[]);
        for output in [
            "error: failed to download\n  Could not resolve host: index.crates.io\n",
            "dial tcp: lookup proxy.golang.org: no such host\n",
        ] {
            assert_eq!(
                missing("cargo build", 101, output, &copy).as_deref(),
                Some("it needed the network, which the sandbox blocks")
            );
        }
    }

    #[test]
    fn names_a_declared_package_the_copy_lacks() {
        let node = copy(&[("package.json", r#"{"devDependencies":{"@scope/kit":"1"}}"#)]);
        assert_eq!(
            missing(
                "bun test",
                1,
                "error: Cannot find package '@scope/kit/sub' from 'a.test.ts'\n 0 pass\n 1 fail\nRan 1 tests across 1 file.",
                &node
            )
            .as_deref(),
            Some("the package `@scope/kit` isn't installed")
        );
        let python = copy(&[(
            "pyproject.toml",
            "dependencies = [\"typing-extensions>=4\"]",
        )]);
        assert_eq!(
            missing(
                "pytest",
                2,
                "E   ModuleNotFoundError: No module named 'typing_extensions'\n",
                &python
            )
            .as_deref(),
            Some("the package `typing_extensions` isn't installed")
        );
    }

    #[test]
    fn an_unclear_or_real_failure_isnt_excused() {
        let node = copy(&[
            (
                "package.json",
                r#"{"dependencies":{"here":"1","gone":"1"}}"#,
            ),
            ("node_modules/here/package.json", "{}"),
        ]);
        for (argv, code, output) in [
            // Passed.
            ("npm run build", 0, "sh: tsc: command not found\n"),
            // The PR has no such script.
            ("yarn lint", 1, "error Command \"lint\" not found.\n"),
            // A test's own message.
            (
                "go test ./...",
                1,
                "--- FAIL: TestLoad (0.00s)\n    store_test.go:12: user: not found\nFAIL\n",
            ),
            (
                "bun test",
                1,
                "error: Cannot find module './pricing' from 'a.ts'\n",
            ),
            (
                "bun test",
                1,
                "error: Cannot find package 'undeclared' from 'a.ts'\n",
            ),
            (
                "bun test",
                1,
                "error: Cannot find package 'here' from 'a.ts'\n",
            ),
            // One real mistake among missing packages.
            (
                "bun test",
                1,
                "error: Cannot find package 'gone' from 'a.ts'\nerror: Cannot find module './x' from 'a.ts'\n",
            ),
            (
                "npx tsc --noEmit",
                2,
                "a.ts(1,1): error TS2307: Cannot find module 'gone' or its types.\n",
            ),
            (
                "pytest",
                1,
                "ModuleNotFoundError: No module named 'app.typo'\n",
            ),
            // Some tests passed, so the tool and its packages are there.
            (
                "bun test",
                1,
                "error: Cannot find package 'gone' from 'a.ts'\n 2 pass\n 1 fail\nRan 3 tests across 1 file.",
            ),
            ("cargo test", 101, "error[E0308]: mismatched types\n"),
        ] {
            assert_eq!(missing(argv, code, output, &node), None, "{output}");
        }
    }

    #[test]
    fn reads_no_manifest_through_a_link() {
        let real = copy(&[("package.json", r#"{"dependencies":{"gone":"1"}}"#)]);
        let linked = copy(&[]);
        std::os::unix::fs::symlink(
            real.path().join("package.json"),
            linked.path().join("package.json"),
        )
        .unwrap();
        let output = "error: Cannot find package 'gone' from 'a.ts'\n";
        assert!(missing("bun test", 1, output, &real).is_some());
        assert_eq!(missing("bun test", 1, output, &linked), None);
    }
}
