//! The commands mutation testing and repo verification may run, and how many
//! tests each one reports.
//!
//! An agent proposes the commands; the server runs one only when it starts
//! with a prefix below. The allowlist is about what the *agent* can make the
//! server start, not about the PR's code: every command here runs code from
//! the PR (a test file, a `package.json` script, a build script), which the
//! sandbox contains. What it rules out is a model choosing some other program,
//! loading code from somewhere the PR didn't put it (any flag beyond a short
//! list per runner), writing fixes over the code, or fetching a package (`npx`
//! of something not installed).
//!
//! Mutation testing scores tests, so it gets test runners only. Repo
//! verification also gets linters, type checkers, format checks and builds.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Family {
    Bun,
    Jest,
    Vitest,
    Mocha,
    Node,
    Pytest,
    Go,
    Cargo,
    Rspec,
    Mix,
    Dotnet,
    /// `npm test` and the like run a script whose runner we can't know, so
    /// their output is read by trying each family's summary in turn.
    Script,
    Nextest,
    SwiftTest,
    Gradle,
    /// A package script that checks or builds rather than testing.
    CheckScript,
    Tsc,
    Biome,
    Eslint,
    Prettier,
    RuffCheck,
    RuffFormat,
    CargoBuild,
    Clippy,
    CargoFmt,
    GoBuild,
    SwiftBuild,
}

/// Runner prefixes and which output they print.
const RUNNERS: &[(&[&str], Family)] = &[
    (&["bun", "test"], Family::Bun),
    (&["bun", "run", "test"], Family::Script),
    (&["bunx", "vitest"], Family::Vitest),
    (&["bunx", "jest"], Family::Jest),
    (&["npm", "test"], Family::Script),
    (&["npm", "run", "test"], Family::Script),
    (&["npx", "vitest"], Family::Vitest),
    (&["npx", "jest"], Family::Jest),
    (&["npx", "mocha"], Family::Mocha),
    (&["yarn", "test"], Family::Script),
    (&["yarn", "vitest"], Family::Vitest),
    (&["yarn", "jest"], Family::Jest),
    (&["pnpm", "test"], Family::Script),
    (&["pnpm", "vitest"], Family::Vitest),
    (&["pnpm", "jest"], Family::Jest),
    (&["pnpm", "exec", "vitest"], Family::Vitest),
    (&["pnpm", "exec", "jest"], Family::Jest),
    (&["node", "--test"], Family::Node),
    (&["pytest"], Family::Pytest),
    (&["python", "-m", "pytest"], Family::Pytest),
    (&["python3", "-m", "pytest"], Family::Pytest),
    (&["uv", "run", "pytest"], Family::Pytest),
    (&["poetry", "run", "pytest"], Family::Pytest),
    (&["go", "test"], Family::Go),
    (&["cargo", "test"], Family::Cargo),
    (&["bundle", "exec", "rspec"], Family::Rspec),
    (&["rspec"], Family::Rspec),
    (&["mix", "test"], Family::Mix),
    (&["dotnet", "test"], Family::Dotnet),
];

/// Prefixes only repo verification may run, beside the Node tools and package
/// scripts [`REPO_RUNNERS`] adds.
const REPO_ONLY: &[(&[&str], Family)] = &[
    (&["cargo", "nextest", "run"], Family::Nextest),
    (&["swift", "test"], Family::SwiftTest),
    (&["./gradlew", "test"], Family::Gradle),
    (&["ruff", "check"], Family::RuffCheck),
    (&["uv", "run", "ruff", "check"], Family::RuffCheck),
    (&["poetry", "run", "ruff", "check"], Family::RuffCheck),
    (&["python", "-m", "ruff", "check"], Family::RuffCheck),
    (&["python3", "-m", "ruff", "check"], Family::RuffCheck),
    (&["ruff", "format"], Family::RuffFormat),
    (&["uv", "run", "ruff", "format"], Family::RuffFormat),
    (&["poetry", "run", "ruff", "format"], Family::RuffFormat),
    (&["python", "-m", "ruff", "format"], Family::RuffFormat),
    (&["python3", "-m", "ruff", "format"], Family::RuffFormat),
    (&["cargo", "clippy"], Family::Clippy),
    (&["cargo", "fmt"], Family::CargoFmt),
    (&["cargo", "build"], Family::CargoBuild),
    (&["cargo", "check"], Family::CargoBuild),
    (&["go", "build"], Family::GoBuild),
    (&["go", "vet"], Family::GoBuild),
    (&["swift", "build"], Family::SwiftBuild),
];

const NODE_TOOLS: &[(&[&str], Family)] = &[
    (&["tsc"], Family::Tsc),
    (&["biome", "check"], Family::Biome),
    (&["biome", "lint"], Family::Biome),
    (&["biome", "format"], Family::Biome),
    (&["eslint"], Family::Eslint),
    (&["prettier"], Family::Prettier),
];
const NODE_LAUNCHERS: &[&[&str]] = &[
    &[],
    &["bunx"],
    &["npx"],
    &["pnpm"],
    &["pnpm", "exec"],
    &["yarn"],
];
const SCRIPT_LAUNCHERS: &[&[&str]] = &[
    &["bun", "run"],
    &["npm", "run"],
    &["pnpm"],
    &["pnpm", "run"],
    &["yarn"],
    &["yarn", "run"],
];
const CHECK_SCRIPTS: &[&str] = &["typecheck", "lint", "check", "build"];

type Runner = (Vec<&'static str>, Family);

/// Everything repo verification may run: mutation testing's runners first.
static REPO_RUNNERS: LazyLock<Vec<Runner>> = LazyLock::new(|| {
    let mut out: Vec<Runner> = RUNNERS
        .iter()
        .chain(REPO_ONLY)
        .map(|(prefix, family)| (prefix.to_vec(), *family))
        .collect();
    for launcher in NODE_LAUNCHERS {
        for (tool, family) in NODE_TOOLS {
            out.push(([*launcher, *tool].concat(), *family));
        }
    }
    for launcher in SCRIPT_LAUNCHERS {
        for script in CHECK_SCRIPTS {
            // Yarn 1's own `yarn check` compares node_modules with the
            // lockfile and never runs the script.
            if *launcher == ["yarn"] && *script == "check" {
                continue;
            }
            out.push(([*launcher, &[*script]].concat(), Family::CheckScript));
        }
    }
    out
});

/// Which commands an agent's plan may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowedCommands {
    /// Mutation testing's: runners that can report how many tests ran.
    TestRunners,
    /// Repo verification's: test runners, linters, type checkers, format
    /// checks and builds.
    RepoChecks,
}

impl AllowedCommands {
    /// The prefixes, for the agent's prompt, each with the flag it needs.
    pub fn prefixes(self) -> Vec<String> {
        match self {
            Self::TestRunners => RUNNERS.iter().map(|(p, _)| p.join(" ")).collect(),
            Self::RepoChecks => REPO_RUNNERS
                .iter()
                .map(|(prefix, family)| {
                    let needs = required_flags(*family).first();
                    let words: Vec<&str> = prefix.iter().chain(needs).copied().collect();
                    words.join(" ")
                })
                .collect(),
        }
    }

    /// The longest prefix `argv` starts with, so `bun run test` isn't read as
    /// `bun …`.
    fn runner_of(self, argv: &[String]) -> Option<(usize, Family)> {
        let runners = match self {
            Self::TestRunners => &REPO_RUNNERS[..RUNNERS.len()],
            Self::RepoChecks => &REPO_RUNNERS[..],
        };
        runners
            .iter()
            .filter(|(prefix, _)| {
                prefix.len() <= argv.len() && prefix.iter().zip(argv).all(|(p, a)| p == a)
            })
            .max_by_key(|(prefix, _)| prefix.len())
            .map(|(prefix, family)| (prefix.len(), *family))
    }

    /// Why `argv` may not run, or `None` when it may. Beyond the prefix, each
    /// argument must be a plain relative path, flag or filter: nothing
    /// absolute or home-relative, no `..`, no control characters. No shell
    /// ever sees it.
    pub fn problem(self, argv: &[String]) -> Option<String> {
        if argv.is_empty() {
            return Some("the command is empty".into());
        }
        if argv.len() > MAX_ARGS {
            return Some(format!("the command has more than {MAX_ARGS} arguments"));
        }
        let Some((prefix_length, family)) = self.runner_of(argv) else {
            let shown: Vec<&str> = argv.iter().take(3).map(String::as_str).collect();
            let what = match self {
                Self::TestRunners => "test runner",
                Self::RepoChecks => "command",
            };
            return Some(format!("`{}` is not an allowed {what}", shown.join(" ")));
        };
        for arg in argv {
            if arg.is_empty() || arg.encode_utf16().count() > MAX_ARG_CHARS {
                return Some("an argument is empty or too long".into());
            }
            if arg.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}') {
                return Some("an argument contains a control character".into());
            }
            // A flag's value counts as a path too: `--config=../x`.
            for part in arg.split('=') {
                if part.starts_with('/') || part.starts_with('~') {
                    return Some(format!("`{arg}` names a path outside the copy"));
                }
                if part.split(['\\', '/']).any(|segment| segment == "..") {
                    return Some(format!("`{arg}` climbs out of the copy"));
                }
            }
        }
        flag_problem(family, argv, prefix_length)
    }
}

const MAX_ARGS: usize = 40;
const MAX_ARG_CHARS: usize = 300;

/// How a flag is used: on its own; with a value (`--flag value`,
/// `--flag=value`, or attached to a short flag, `-kfee`); either; or with one
/// of a few values.
#[derive(Debug, Clone, Copy)]
enum Spec {
    Flag,
    Value,
    Optional,
    OneOf(&'static [&'static str]),
}

use Spec::{Flag, OneOf, Optional, Value};

type FlagSet = &'static [(&'static str, Spec)];

/// The flags each runner may be given, by name without dashes. Everything
/// else is refused, which is how flags that load code or configuration from a
/// path (`--require`, `--config`, `--setupFiles`, `-p` for a pytest plugin,
/// `-toolexec`, `--env-file` …) stay out without having to be listed: only
/// test selection, verbosity, timeouts, failure handling and parallelism are
/// here.
const BUN_FLAGS: FlagSet = &[
    ("t", Value),
    ("test-name-pattern", Value),
    ("timeout", Value),
    ("bail", Optional),
    ("only", Flag),
    ("todo", Flag),
    ("rerun-each", Value),
];
const JEST_FLAGS: FlagSet = &[
    ("t", Value),
    ("testNamePattern", Value),
    ("testPathPattern", Value),
    ("testPathIgnorePatterns", Value),
    ("i", Flag),
    ("runInBand", Flag),
    ("ci", Flag),
    ("silent", Flag),
    ("verbose", Flag),
    ("forceExit", Flag),
    ("detectOpenHandles", Flag),
    ("no-cache", Flag),
    ("no-watchman", Flag),
    ("bail", Optional),
    ("testTimeout", Value),
    ("maxWorkers", Value),
    ("w", Value),
];
const VITEST_FLAGS: FlagSet = &[
    ("t", Value),
    ("testNamePattern", Value),
    ("bail", Value),
    ("testTimeout", Value),
    ("maxWorkers", Value),
    ("minWorkers", Value),
    ("retry", Value),
    ("silent", Flag),
    ("no-isolate", Flag),
    ("no-file-parallelism", Flag),
];
const MOCHA_FLAGS: FlagSet = &[
    ("g", Value),
    ("grep", Value),
    ("f", Value),
    ("fgrep", Value),
    ("t", Value),
    ("timeout", Value),
    ("j", Value),
    ("jobs", Value),
    ("retries", Value),
    ("b", Flag),
    ("bail", Flag),
    ("exit", Flag),
    ("recursive", Flag),
    ("parallel", Flag),
    ("i", Flag),
    ("invert", Flag),
];
const NODE_FLAGS: FlagSet = &[
    ("test-name-pattern", Value),
    ("test-skip-pattern", Value),
    ("test-timeout", Value),
    ("test-concurrency", Value),
    ("test-only", Flag),
    ("test-reporter", OneOf(&["spec", "tap"])),
];
const PYTEST_FLAGS: FlagSet = &[
    ("k", Value),
    ("m", Value),
    ("maxfail", Value),
    ("r", Value),
    ("durations", Value),
    ("W", Value),
    ("timeout", Value),
    ("capture", OneOf(&["no", "sys", "fd", "tee-sys"])),
    (
        "tb",
        OneOf(&["short", "long", "line", "no", "native", "auto"]),
    ),
    ("x", Flag),
    ("exitfirst", Flag),
    ("q", Flag),
    ("quiet", Flag),
    ("v", Flag),
    ("verbose", Flag),
    ("s", Flag),
    ("l", Flag),
    ("showlocals", Flag),
    ("lf", Flag),
    ("last-failed", Flag),
    ("ff", Flag),
    ("failed-first", Flag),
    ("no-header", Flag),
    ("disable-warnings", Flag),
    ("strict-markers", Flag),
    ("runxfail", Flag),
];
const GO_FLAGS: FlagSet = &[
    ("v", Flag),
    ("short", Flag),
    ("failfast", Flag),
    ("race", Flag),
    ("run", Value),
    ("skip", Value),
    ("count", Value),
    ("timeout", Value),
    ("cpu", Value),
    ("parallel", Value),
    ("p", Value),
    ("tags", Value),
    ("shuffle", Value),
    ("vet", Value),
];
const CARGO_FLAGS: FlagSet = &[
    ("lib", Flag),
    ("bins", Flag),
    ("tests", Flag),
    ("doc", Flag),
    ("release", Flag),
    ("q", Flag),
    ("quiet", Flag),
    ("no-fail-fast", Flag),
    ("workspace", Flag),
    ("offline", Flag),
    ("locked", Flag),
    ("frozen", Flag),
    ("all-features", Flag),
    ("no-default-features", Flag),
    ("test", Value),
    ("bin", Value),
    ("p", Value),
    ("package", Value),
    ("features", Value),
    ("F", Value),
    ("j", Value),
    ("jobs", Value),
];
/// What follows `cargo test --`: the test binary's own flags.
const CARGO_BINARY_FLAGS: FlagSet = &[
    ("nocapture", Flag),
    ("exact", Flag),
    ("ignored", Flag),
    ("include-ignored", Flag),
    ("q", Flag),
    ("quiet", Flag),
    ("show-output", Flag),
    ("test-threads", Value),
    ("skip", Value),
];
const RSPEC_FORMATS: &[&str] = &["progress", "documentation", "p", "d"];
const RSPEC_FLAGS: FlagSet = &[
    ("e", Value),
    ("example", Value),
    ("t", Value),
    ("tag", Value),
    ("order", Value),
    ("seed", Value),
    ("fail-fast", Flag),
    ("no-color", Flag),
    ("only-failures", Flag),
    ("f", OneOf(RSPEC_FORMATS)),
    ("format", OneOf(RSPEC_FORMATS)),
];
const MIX_FLAGS: FlagSet = &[
    ("only", Value),
    ("exclude", Value),
    ("include", Value),
    ("seed", Value),
    ("max-failures", Value),
    ("max-cases", Value),
    ("trace", Flag),
    ("failed", Flag),
    ("stale", Flag),
];
const DOTNET_FLAGS: FlagSet = &[
    ("filter", Value),
    ("configuration", Value),
    ("c", Value),
    ("framework", Value),
    ("f", Value),
    ("verbosity", Value),
    ("v", Value),
    ("no-build", Flag),
    ("no-restore", Flag),
    ("nologo", Flag),
];
const SCRIPT_BEFORE_FLAGS: FlagSet = &[("s", Flag), ("silent", Flag)];
/// Shared by the cargo commands only repo verification runs. A crate in a
/// subfolder needs `--manifest-path`, since commands start at the repo's root.
const CARGO_REPO_FLAGS: FlagSet = &[
    ("manifest-path", Value),
    ("examples", Flag),
    ("benches", Flag),
    ("all-targets", Flag),
    ("all", Flag),
    ("v", Flag),
    ("verbose", Flag),
    ("exclude", Value),
];
const NEXTEST_FLAGS: FlagSet = &[
    ("fail-fast", Flag),
    ("no-capture", Flag),
    ("E", Value),
    ("filterset", Value),
    ("filter-expr", Value),
    ("retries", Value),
    ("test-threads", Value),
    (
        "run-ignored",
        OneOf(&["default", "ignored-only", "only", "all"]),
    ),
];
const CARGO_BUILD_FLAGS: FlagSet = &[("keep-going", Flag)];
const CLIPPY_FLAGS: FlagSet = &[("no-deps", Flag), ("keep-going", Flag)];
/// What follows `cargo clippy --`: lint levels.
const CLIPPY_LINT_FLAGS: FlagSet = &[
    ("D", Value),
    ("deny", Value),
    ("W", Value),
    ("warn", Value),
    ("A", Value),
    ("allow", Value),
    ("F", Value),
    ("forbid", Value),
];
const CARGO_FMT_FLAGS: FlagSet = &[
    ("check", Flag),
    ("all", Flag),
    ("manifest-path", Value),
    ("p", Value),
    ("package", Value),
    ("q", Flag),
    ("quiet", Flag),
    ("v", Flag),
    ("verbose", Flag),
];
const RUSTFMT_FLAGS: FlagSet = &[("check", Flag), ("l", Flag)];
const GO_BUILD_FLAGS: FlagSet = &[
    ("v", Flag),
    ("race", Flag),
    ("tags", Value),
    ("p", Value),
    ("mod", OneOf(&["readonly", "vendor"])),
];
const SWIFT_NO_SANDBOX: &str = "disable-sandbox";
const SWIFT_CONFIGURATIONS: &[&str] = &["debug", "release"];
const SWIFT_FLAGS: FlagSet = &[
    ("package-path", Value),
    ("c", OneOf(SWIFT_CONFIGURATIONS)),
    ("configuration", OneOf(SWIFT_CONFIGURATIONS)),
    ("target", Value),
    ("product", Value),
    ("j", Value),
    ("jobs", Value),
    ("v", Flag),
    ("verbose", Flag),
    ("q", Flag),
    ("quiet", Flag),
    ("build-tests", Flag),
    (SWIFT_NO_SANDBOX, Flag),
];
const SWIFT_TEST_FLAGS: FlagSet = &[
    ("filter", Value),
    ("skip", Value),
    ("parallel", Flag),
    ("no-parallel", Flag),
    ("num-workers", Value),
];
const GRADLE_FLAGS: FlagSet = &[
    ("tests", Value),
    ("offline", Flag),
    ("no-daemon", Flag),
    ("continue", Flag),
    ("parallel", Flag),
    ("no-parallel", Flag),
    ("no-build-cache", Flag),
    ("stacktrace", Flag),
    ("s", Flag),
    ("info", Flag),
    ("i", Flag),
    ("quiet", Flag),
    ("q", Flag),
    ("console", OneOf(&["plain"])),
];
const TSC_FLAGS: FlagSet = &[
    ("noEmit", Flag),
    ("p", Value),
    ("project", Value),
    ("pretty", Flag),
    ("skipLibCheck", Flag),
    ("strict", Flag),
];
const BIOME_FLAGS: FlagSet = &[
    ("diagnostic-level", OneOf(&["info", "warn", "error"])),
    ("max-diagnostics", Value),
    ("error-on-warnings", Flag),
    ("no-errors-on-unmatched", Flag),
    ("colors", OneOf(&["off", "force"])),
    ("verbose", Flag),
];
/// ESLint's own formats: any other value is a module it loads.
const ESLINT_FORMATS: &[&str] = &["stylish", "json", "html"];
const ESLINT_FLAGS: FlagSet = &[
    ("ext", Value),
    ("max-warnings", Value),
    ("quiet", Flag),
    ("no-color", Flag),
    ("no-error-on-unmatched-pattern", Flag),
    ("report-unused-disable-directives", Flag),
    ("f", OneOf(ESLINT_FORMATS)),
    ("format", OneOf(ESLINT_FORMATS)),
];
const PRETTIER_FLAGS: FlagSet = &[
    ("check", Flag),
    ("c", Flag),
    ("ignore-unknown", Flag),
    ("u", Flag),
    ("no-error-on-unmatched-pattern", Flag),
    (
        "log-level",
        OneOf(&["error", "warn", "log", "debug", "silent"]),
    ),
];
const RUFF_FLAGS: FlagSet = &[
    ("q", Flag),
    ("quiet", Flag),
    ("v", Flag),
    ("verbose", Flag),
    ("n", Flag),
    ("no-cache", Flag),
    ("preview", Flag),
    ("exclude", Value),
    ("extend-exclude", Value),
    ("line-length", Value),
    ("target-version", Value),
];
const RUFF_CHECK_FLAGS: FlagSet = &[
    ("select", Value),
    ("extend-select", Value),
    ("ignore", Value),
    ("no-fix", Flag),
    ("statistics", Flag),
    (
        "output-format",
        OneOf(&["concise", "full", "grouped", "json", "github"]),
    ),
];
const RUFF_FORMAT_FLAGS: FlagSet = &[("check", Flag), ("diff", Flag)];

type Flags = HashMap<&'static str, Spec>;

fn flags(sets: &[FlagSet]) -> Flags {
    sets.iter().flat_map(|set| set.iter().copied()).collect()
}

/// Flags before and after a `--` separator, per family. A package script's
/// runner is unknown, so after `--` it takes what any of the node runners
/// allows; later sets win on a name.
static FLAGS: LazyLock<HashMap<Family, (Flags, Flags)>> = LazyLock::new(|| {
    let none = || flags(&[]);
    HashMap::from([
        (Family::Bun, (flags(&[BUN_FLAGS]), none())),
        (Family::Jest, (flags(&[JEST_FLAGS]), none())),
        (Family::Vitest, (flags(&[VITEST_FLAGS]), none())),
        (Family::Mocha, (flags(&[MOCHA_FLAGS]), none())),
        (Family::Node, (flags(&[NODE_FLAGS]), none())),
        (
            Family::Script,
            (
                flags(&[SCRIPT_BEFORE_FLAGS]),
                flags(&[MOCHA_FLAGS, BUN_FLAGS, VITEST_FLAGS, JEST_FLAGS, NODE_FLAGS]),
            ),
        ),
        (Family::Pytest, (flags(&[PYTEST_FLAGS]), none())),
        (Family::Go, (flags(&[GO_FLAGS]), none())),
        (
            Family::Cargo,
            (flags(&[CARGO_FLAGS]), flags(&[CARGO_BINARY_FLAGS])),
        ),
        (Family::Rspec, (flags(&[RSPEC_FLAGS]), none())),
        (Family::Mix, (flags(&[MIX_FLAGS]), none())),
        (Family::Dotnet, (flags(&[DOTNET_FLAGS]), none())),
        (
            Family::Nextest,
            (
                flags(&[CARGO_FLAGS, CARGO_REPO_FLAGS, NEXTEST_FLAGS]),
                flags(&[CARGO_BINARY_FLAGS]),
            ),
        ),
        (
            Family::SwiftTest,
            (flags(&[SWIFT_FLAGS, SWIFT_TEST_FLAGS]), none()),
        ),
        (Family::Gradle, (flags(&[GRADLE_FLAGS]), none())),
        // The script's tool is unknown, so a flag passed on to it could be
        // that tool's `--fix`.
        (Family::CheckScript, (flags(&[SCRIPT_BEFORE_FLAGS]), none())),
        (Family::Tsc, (flags(&[TSC_FLAGS]), none())),
        (Family::Biome, (flags(&[BIOME_FLAGS]), none())),
        (Family::Eslint, (flags(&[ESLINT_FLAGS]), none())),
        (Family::Prettier, (flags(&[PRETTIER_FLAGS]), none())),
        (
            Family::RuffCheck,
            (flags(&[RUFF_FLAGS, RUFF_CHECK_FLAGS]), none()),
        ),
        (
            Family::RuffFormat,
            (flags(&[RUFF_FLAGS, RUFF_FORMAT_FLAGS]), none()),
        ),
        (
            Family::CargoBuild,
            (
                flags(&[CARGO_FLAGS, CARGO_REPO_FLAGS, CARGO_BUILD_FLAGS]),
                none(),
            ),
        ),
        (
            Family::Clippy,
            (
                flags(&[CARGO_FLAGS, CARGO_REPO_FLAGS, CLIPPY_FLAGS]),
                flags(&[CLIPPY_LINT_FLAGS]),
            ),
        ),
        (
            Family::CargoFmt,
            (flags(&[CARGO_FMT_FLAGS]), flags(&[RUSTFMT_FLAGS])),
        ),
        (Family::GoBuild, (flags(&[GO_BUILD_FLAGS]), none())),
        (Family::SwiftBuild, (flags(&[SWIFT_FLAGS]), none())),
    ])
});

/// Flags a tool must be given one of, because without it the tool writes
/// files.
fn required_flags(family: Family) -> &'static [&'static str] {
    match family {
        Family::Tsc => &["--noEmit"],
        Family::Prettier => &["--check", "-c"],
        Family::RuffFormat => &["--check", "--diff"],
        Family::CargoFmt => &["--check"],
        _ => &[],
    }
}

/// Why an argument that isn't a flag isn't allowed. Most are paths and
/// filters, checked elsewhere; these tools read some as something more.
fn positional_problem(family: Family, arg: &str) -> Option<String> {
    let refused = match family {
        // Another task could publish or install.
        Family::Gradle => arg != "test" && !arg.ends_with(":test"),
        // `@file` reads more flags from a file, and `--noEmit false`
        // and `--noEmit null` emit.
        Family::Tsc => {
            arg.starts_with('@')
                || ["true", "false", "null"].contains(&arg.to_ascii_lowercase().as_str())
        }
        // The script's tool could read it as a subcommand.
        Family::CheckScript => true,
        _ => false,
    };
    refused.then(|| format!("`{arg}` isn't an allowed argument for this command"))
}

/// Launchers that would fetch a package that isn't installed; run only from
/// node_modules/.bin.
const PACKAGE_LAUNCHERS: [&str; 2] = ["npx", "bunx"];

fn refuse(arg: &str) -> String {
    format!("`{arg}` isn't an allowed flag for this runner")
}

fn check_value(arg: &str, spec: Spec, value: Option<&str>) -> Option<String> {
    match (spec, value) {
        (Flag, None) => None,
        (Flag, Some(_)) => Some(refuse(arg)),
        (Optional, None) => None,
        (_, None) => Some(format!("`{arg}` needs a value")),
        (OneOf(allowed), Some(v)) if !allowed.contains(&v) => Some(refuse(&format!("{arg} {v}"))),
        _ => None,
    }
}

fn takes_next(spec: Spec) -> bool {
    matches!(spec, Value | OneOf(_))
}

/// The argument at `i` as the value of the flag before it. Many parsers read
/// one that looks like a flag as a flag, so it is never taken as a value.
fn next_value(args: &[String], i: usize) -> Option<&str> {
    args.get(i)
        .map(String::as_str)
        .filter(|value| !value.starts_with('-'))
}

/// Tools that read more flags from a file given as `@file`. Clippy passes its
/// arguments to rustc, which does.
const READS_FLAG_FILES: [Family; 5] = [
    Family::Clippy,
    Family::RuffCheck,
    Family::RuffFormat,
    Family::Pytest,
    Family::Dotnet,
];

/// Why the arguments after the runner prefix aren't allowed, or `None`.
/// Arguments not starting with `-` are positional (test paths, filters) and
/// mostly checked as paths elsewhere; every flag must be on the runner's list, with
/// a value where it takes one. Bundled short flags (`-qx`, `-kfee`) are split
/// letter by letter.
fn flag_problem(family: Family, argv: &[String], prefix_length: usize) -> Option<String> {
    let args = &argv[prefix_length..];
    if READS_FLAG_FILES.contains(&family)
        && let Some(file) = args.iter().find(|arg| arg.starts_with('@'))
    {
        return Some(format!(
            "`{file}` isn't an allowed argument for this command"
        ));
    }
    let (before, after) = &FLAGS[&family];
    let mut allowed = before;
    let mut given: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        i += 1;
        if arg == "--" {
            allowed = after;
            continue;
        }
        if !arg.starts_with('-') || arg == "-" {
            if let Some(problem) = positional_problem(family, arg) {
                return Some(problem);
            }
            continue;
        }
        given.push(arg);
        if arg.starts_with("--") || matches!(family, Family::Go | Family::GoBuild) {
            let (name_part, inline) = match arg.find('=') {
                Some(eq) => (&arg[..eq], Some(&arg[eq + 1..])),
                None => (arg, None),
            };
            let name = name_part.trim_start_matches('-');
            let Some(&spec) = allowed.get(name) else {
                return Some(refuse(arg));
            };
            let mut value = inline;
            if value.is_none() && takes_next(spec) {
                value = next_value(args, i);
                i += 1;
            }
            if let Some(problem) = check_value(arg, spec, value) {
                return Some(problem);
            }
            continue;
        }
        let letters = &arg[1..];
        for (j, letter) in letters.char_indices() {
            let key = &letters[j..j + letter.len_utf8()];
            let Some(&spec) = allowed.get(key) else {
                return Some(refuse(arg));
            };
            if matches!(spec, Flag) {
                continue;
            }
            let rest = &letters[j + letter.len_utf8()..];
            let rest = rest.strip_prefix('=').unwrap_or(rest);
            let mut value = (!rest.is_empty()).then_some(rest);
            if value.is_none() && takes_next(spec) {
                value = next_value(args, i);
                i += 1;
            }
            if let Some(problem) = check_value(arg, spec, value) {
                return Some(problem);
            }
            break;
        }
    }
    let required = required_flags(family);
    if !required.is_empty() && !given.iter().any(|arg| required.contains(arg)) {
        return Some(format!(
            "`{}` needs `{}`, since it writes files without it",
            argv[..prefix_length].join(" "),
            required[0]
        ));
    }
    None
}

/// Why [`resolve_test_command`] won't start a command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unresolved {
    NotInstalled(String),
    Refused(String),
}

/// The argv to start once [`AllowedCommands::problem`] has passed it, or why
/// it can't run. `npx`/`bunx` would download a package that isn't installed,
/// so they are replaced by the copy's own `node_modules/.bin/<tool>`, which
/// must exist and stay inside the copy. SwiftPM wraps its compiles in a
/// sandbox of its own, which can't be applied inside this one, so it is told
/// not to. Ruff is told not to fix files, which a repo's config can turn on.
pub fn resolve_test_command(argv: &[String], copy_root: &Path) -> Result<Vec<String>, Unresolved> {
    let added = AllowedCommands::RepoChecks
        .runner_of(argv)
        .and_then(|(prefix_length, family)| match family {
            Family::SwiftBuild | Family::SwiftTest => {
                Some((prefix_length, format!("--{SWIFT_NO_SANDBOX}")))
            }
            Family::RuffCheck => Some((prefix_length, "--no-fix".into())),
            _ => None,
        });
    if let Some((prefix_length, flag)) = added {
        let mut resolved = argv.to_vec();
        if !resolved.contains(&flag) {
            resolved.insert(prefix_length, flag);
        }
        return Ok(resolved);
    }
    let (Some(launcher), Some(tool)) = (argv.first(), argv.get(1)) else {
        return Ok(argv.to_vec());
    };
    if !PACKAGE_LAUNCHERS.contains(&launcher.as_str()) {
        return Ok(argv.to_vec());
    }
    let missing = || {
        Unresolved::NotInstalled(format!(
            "{tool} isn't installed in the copy (no node_modules/.bin/{tool})"
        ))
    };
    let root = std::fs::canonicalize(copy_root).map_err(|_| missing())?;
    let bin: PathBuf = root.join("node_modules").join(".bin").join(tool);
    std::fs::symlink_metadata(&bin).map_err(|_| missing())?;
    let target = std::fs::canonicalize(&bin).map_err(|_| missing())?;
    if !target.starts_with(&root) {
        return Err(Unresolved::Refused(format!(
            "node_modules/.bin/{tool} leads outside the copy"
        )));
    }
    let mut resolved = vec![bin.to_string_lossy().into_owned()];
    resolved.extend(argv[2..].iter().cloned());
    Ok(resolved)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct TestCounts {
    /// Tests that ran.
    pub total: u64,
    pub failed: u64,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid pattern")
}

/// The last match of `pattern`, which runners print at the end.
fn last<'a>(output: &'a str, pattern: &Regex) -> Option<regex::Captures<'a>> {
    pattern.captures_iter(output).last()
}

fn num(caps: &Option<regex::Captures<'_>>, group: usize) -> Option<u64> {
    caps.as_ref()?.get(group)?.as_str().parse().ok()
}

fn count_in(text: &str, pattern: &Regex) -> Option<u64> {
    pattern.captures(text)?.get(1)?.as_str().parse().ok()
}

struct Patterns {
    bun_ran: Regex,
    bun_pass: Regex,
    bun_fail: Regex,
    jest: Regex,
    vitest: Regex,
    failed_word: Regex,
    passed_word: Regex,
    mocha_passing: Regex,
    mocha_failing: Regex,
    node_tests: Regex,
    node_fail: Regex,
    pytest: Regex,
    pytest_passed: Regex,
    pytest_failed: Regex,
    pytest_errors: Regex,
    go_pass: Regex,
    go_fail: Regex,
    cargo: Regex,
    rspec: Regex,
    mix: Regex,
    dotnet: Regex,
    nextest: Regex,
    nextest_failed: Regex,
    xctest: Regex,
    swift_testing: Regex,
    swift_testing_issues: Regex,
    gradle: Regex,
    gradle_ran: Regex,
    gradle_no_source: Regex,
}

static PATTERNS: LazyLock<Patterns> = LazyLock::new(|| Patterns {
    bun_ran: re(r"Ran ([0-9]+) tests? across"),
    bun_pass: re(r"(?m)^\s*([0-9]+) pass\b"),
    bun_fail: re(r"(?m)^\s*([0-9]+) fail\b"),
    jest: re(r"(?m)^Tests:\s+(.*?)([0-9]+) total"),
    vitest: re(r"(?m)^\s*Tests\s+(.*)\(([0-9]+)\)\s*$"),
    failed_word: re(r"([0-9]+) failed"),
    passed_word: re(r"([0-9]+) passed"),
    mocha_passing: re(r"(?m)^\s*([0-9]+) passing"),
    mocha_failing: re(r"(?m)^\s*([0-9]+) failing"),
    node_tests: re(r"(?m)^(?:ℹ|#) tests ([0-9]+)"),
    node_fail: re(r"(?m)^(?:ℹ|#) fail ([0-9]+)"),
    // With or without the ===== rule: `-q` and some addopts print it bare.
    pytest: re(r"(?m)^(?:=+ )?([0-9]+ (?:passed|failed|errors?)\b.*?) in [0-9.]+s"),
    pytest_passed: re(r"([0-9]+) passed\b"),
    pytest_failed: re(r"([0-9]+) failed\b"),
    pytest_errors: re(r"([0-9]+) errors?\b"),
    go_pass: re(r"(?m)^\s*--- PASS: "),
    go_fail: re(r"(?m)^\s*--- FAIL: "),
    cargo: re(r"test result: \w+\. ([0-9]+) passed; ([0-9]+) failed"),
    rspec: re(r"([0-9]+) examples?, ([0-9]+) failures?"),
    mix: re(r"([0-9]+) tests?, ([0-9]+) failures?"),
    dotnet: re(r"Failed:\s+([0-9]+),\s+Passed:\s+([0-9]+),.*?Total:\s+([0-9]+)"),
    nextest: re(r"(?m)^\s*Summary \[[^\]]*\]\s+([0-9]+)(?:/[0-9]+)? tests? run:(.*)$"),
    nextest_failed: re(r"([0-9]+) (?:exec failed|failed|timed out)"),
    xctest: re(r"Executed ([0-9]+) tests?, with (?:[0-9]+ tests? skipped and )?([0-9]+) failures?"),
    swift_testing: re(r"Test run with ([0-9]+) tests?"),
    swift_testing_issues: re(r"Test run with .* with ([0-9]+) issues?"),
    gradle: re(r"([0-9]+) tests? completed, ([0-9]+) failed"),
    gradle_ran: re(r"(?m)^> Task :(?:\S+:)?test(?: FAILED| UP-TO-DATE| FROM-CACHE)?\s*$"),
    gradle_no_source: re(r"(?m)^> Task :(?:\S+:)?test NO-SOURCE\s*$"),
});

fn parse_family(family: Family, output: &str) -> Option<TestCounts> {
    let p = &*PATTERNS;
    match family {
        Family::Bun => {
            let total = num(&last(output, &p.bun_ran), 1)?;
            let failed = num(&last(output, &p.bun_fail), 1).unwrap_or(0);
            Some(TestCounts { total, failed })
        }
        Family::Jest | Family::Vitest => {
            let pattern = if family == Family::Jest {
                &p.jest
            } else {
                &p.vitest
            };
            let line = last(output, pattern)?;
            let total = line.get(2)?.as_str().parse().ok()?;
            let failed = count_in(line.get(1)?.as_str(), &p.failed_word).unwrap_or(0);
            Some(TestCounts { total, failed })
        }
        Family::Mocha => {
            let passing = num(&last(output, &p.mocha_passing), 1)?;
            let failing = num(&last(output, &p.mocha_failing), 1).unwrap_or(0);
            Some(TestCounts {
                total: passing + failing,
                failed: failing,
            })
        }
        Family::Node => {
            let total = num(&last(output, &p.node_tests), 1)?;
            let failed = num(&last(output, &p.node_fail), 1).unwrap_or(0);
            Some(TestCounts { total, failed })
        }
        Family::Pytest => {
            let line = last(output, &p.pytest)?;
            let summary = line.get(1)?.as_str();
            let count = |pattern: &Regex| count_in(summary, pattern).unwrap_or(0);
            let failed = count(&p.pytest_failed) + count(&p.pytest_errors);
            Some(TestCounts {
                total: count(&p.pytest_passed) + failed,
                failed,
            })
        }
        Family::Go => {
            // Only `-v` prints a line per test.
            let passed = p.go_pass.find_iter(output).count() as u64;
            let failed = p.go_fail.find_iter(output).count() as u64;
            (passed + failed > 0).then_some(TestCounts {
                total: passed + failed,
                failed,
            })
        }
        Family::Cargo => sum_counts(&p.cargo, output, |c| {
            let passed: u64 = c[1].parse().ok()?;
            let failed: u64 = c[2].parse().ok()?;
            Some((passed + failed, failed))
        }),
        Family::Rspec | Family::Mix => {
            let pattern = if family == Family::Rspec {
                &p.rspec
            } else {
                &p.mix
            };
            let line = last(output, pattern)?;
            Some(TestCounts {
                total: line[1].parse().ok()?,
                failed: line[2].parse().ok()?,
            })
        }
        // One summary per test project.
        Family::Dotnet => sum_counts(&p.dotnet, output, |c| {
            Some((c[3].parse().ok()?, c[1].parse().ok()?))
        }),
        Family::Nextest => {
            let line = last(output, &p.nextest)?;
            Some(TestCounts {
                total: line[1].parse().ok()?,
                failed: p
                    .nextest_failed
                    .captures_iter(&line[2])
                    .filter_map(|c| c[1].parse::<u64>().ok())
                    .sum(),
            })
        }
        Family::SwiftTest => {
            // XCTest and Swift Testing each print a summary, one of them
            // usually of no tests.
            let xctest = last(output, &p.xctest);
            let testing = last(output, &p.swift_testing);
            if xctest.is_none() && testing.is_none() {
                return None;
            }
            let issues = last(output, &p.swift_testing_issues);
            Some(TestCounts {
                total: num(&xctest, 1).unwrap_or(0) + num(&testing, 1).unwrap_or(0),
                failed: num(&xctest, 2).unwrap_or(0) + num(&issues, 1).unwrap_or(0),
            })
        }
        // Gradle prints counts only when a test fails.
        Family::Gradle => sum_counts(&p.gradle, output, |c| {
            Some((c[1].parse().ok()?, c[2].parse().ok()?))
        })
        .or_else(|| {
            let nothing_ran = p.gradle_no_source.is_match(output) && !p.gradle_ran.is_match(output);
            nothing_ran.then_some(TestCounts {
                total: 0,
                failed: 0,
            })
        }),
        Family::Script
        | Family::CheckScript
        | Family::Tsc
        | Family::Biome
        | Family::Eslint
        | Family::Prettier
        | Family::RuffCheck
        | Family::RuffFormat
        | Family::CargoBuild
        | Family::Clippy
        | Family::CargoFmt
        | Family::GoBuild
        | Family::SwiftBuild => None,
    }
}

/// Adds up every summary `pattern` finds; `None` when it finds none.
fn sum_counts(
    pattern: &Regex,
    output: &str,
    read: impl Fn(&regex::Captures<'_>) -> Option<(u64, u64)>,
) -> Option<TestCounts> {
    let mut seen = false;
    let mut counts = TestCounts {
        total: 0,
        failed: 0,
    };
    for caps in pattern.captures_iter(output) {
        let Some((total, failed)) = read(&caps) else {
            continue;
        };
        seen = true;
        counts.total += total;
        counts.failed += failed;
    }
    seen.then_some(counts)
}

/// Every family with a parser, in the order a script's output is tried.
const PARSED_FAMILIES: [Family; 11] = [
    Family::Bun,
    Family::Jest,
    Family::Vitest,
    Family::Mocha,
    Family::Node,
    Family::Pytest,
    Family::Go,
    Family::Cargo,
    Family::Rspec,
    Family::Mix,
    Family::Dotnet,
];

/// How many tests a run reported, or `None` when its output doesn't say or
/// the command isn't a test runner.
pub fn parse_test_counts(argv: &[String], output: &str) -> Option<TestCounts> {
    let (_, family) = AllowedCommands::RepoChecks.runner_of(argv)?;
    if family != Family::Script {
        return parse_family(family, output);
    }
    PARSED_FAMILIES
        .iter()
        .find_map(|family| parse_family(*family, output))
}

/// [`parse_test_counts`] without the skipped tests Bun, Jest and Vitest put in
/// their totals: a name filter that matches nothing skips every test and passes.
pub fn parse_ran_counts(argv: &[String], output: &str) -> Option<TestCounts> {
    let counts = parse_test_counts(argv, output)?;
    let (_, family) = AllowedCommands::RepoChecks.runner_of(argv)?;
    let p = &*PATTERNS;
    let passed = match family {
        Family::Bun => num(&last(output, &p.bun_pass), 1),
        Family::Jest => count_in(last(output, &p.jest)?.get(1)?.as_str(), &p.passed_word),
        Family::Vitest => count_in(last(output, &p.vitest)?.get(1)?.as_str(), &p.passed_word),
        _ => return Some(counts),
    };
    Some(TestCounts {
        total: passed.unwrap_or(0) + counts.failed,
        failed: counts.failed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filter_that_matches_nothing_ran_no_tests() {
        for (command, output, ran) in [
            ("npx jest a", "Tests:       6 skipped, 6 total", (0, 0)),
            (
                "npx jest a",
                "Tests:       1 failed, 5 skipped, 6 total",
                (1, 1),
            ),
            (
                "npx vitest run a",
                "      Tests  1 passed | 5 skipped (6)",
                (1, 0),
            ),
            ("npx vitest run a", "      Tests  6 skipped (6)", (0, 0)),
            (
                "bun test a",
                " 0 pass\n 1 skip\n 0 fail\nRan 1 test across 1 file.",
                (0, 0),
            ),
            ("python3 -m pytest a", "1 passed, 2 skipped in 0.1s", (1, 0)),
        ] {
            let command: Vec<String> = command.split(' ').map(String::from).collect();
            let counts = parse_ran_counts(&command, output).unwrap();
            assert_eq!((counts.total, counts.failed), ran, "{output}");
        }
    }

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn allows_the_listed_runners_with_relative_paths_flags_and_filters() {
        for a in [
            &["bun", "test", "test/pricing.test.ts"][..],
            &[
                "npx",
                "vitest",
                "run",
                "src/a.test.ts",
                "-t",
                "discount applies",
            ],
            &["python3", "-m", "pytest", "tests/test_a.py::test_b", "-q"],
            &["go", "test", "-v", "./pricing/..."],
            &["npm", "test", "--", "--runInBand"],
            &["cargo", "test", "discount"],
        ] {
            assert_eq!(
                AllowedCommands::TestRunners.problem(&argv(a)),
                None,
                "{a:?}"
            );
        }
    }

    #[test]
    fn refuses_other_programs_paths_out_of_the_copy_and_control_characters() {
        let long = "x".repeat(301);
        let mut many = vec!["bun", "test"];
        many.extend(std::iter::repeat_n("a", 39));
        let refused: Vec<(Vec<&str>, &str)> = vec![
            (vec![], "empty"),
            (vec!["sh", "-c", "bun test"], "not an allowed test runner"),
            (vec!["bun", "install"], "not an allowed test runner"),
            (vec!["bunx", "cowsay"], "not an allowed test runner"),
            (vec!["git", "push"], "not an allowed test runner"),
            (vec!["bun", "test", "/etc/passwd"], "outside the copy"),
            (vec!["bun", "test", "~/.ssh/id_rsa"], "outside the copy"),
            (vec!["bun", "test", "../other/test.ts"], "climbs out"),
            (vec!["npx", "vitest", "--config=../evil.ts"], "climbs out"),
            (vec!["npx", "jest", "--rootDir=/"], "outside the copy"),
            (vec!["bun", "test", "a\nb"], "control character"),
            (vec!["bun", "test", ""], "empty or too long"),
            (vec!["bun", "test", &long], "empty or too long"),
            (many, "more than 40"),
        ];
        for (a, problem) in refused {
            let got = AllowedCommands::TestRunners
                .problem(&argv(&a))
                .unwrap_or_default();
            assert!(got.contains(problem), "{a:?}: {got}");
        }
    }

    #[test]
    fn refuses_flags_beyond_each_runners_list() {
        let refused: &[&[&str]] = &[
            &["bun", "test", "--preload", "./x.ts"],
            &["bun", "test", "-r", "./x.ts"],
            &["node", "--test", "--require", "./x.js"],
            &["node", "--test", "--import=./x.mjs"],
            &["node", "--test", "--loader", "./x.mjs"],
            &["node", "--test", "-e", "1"],
            &["node", "--test", "--test-reporter=./r.mjs"],
            &["npx", "jest", "--config", "jest.config.js"],
            &["npx", "jest", "-c", "x.js"],
            &["npx", "jest", "--setupFiles=./s.js"],
            &["npx", "jest", "--testEnvironment", "./env.js"],
            &["npx", "jest", "--reporters=./r.js"],
            &["npx", "vitest", "run", "--config=v.ts"],
            &["npx", "vitest", "run", "--reporter", "./r.ts"],
            &["npx", "mocha", "--require", "./x.js"],
            &["npx", "mocha", "-rsetup.js"],
            &["npm", "test", "--script-shell=./sh"],
            &["npm", "test", "--userconfig", "./npmrc"],
            &["npm", "test", "--", "--require", "./x.js"],
            &["pytest", "-p", "evil_plugin"],
            &["pytest", "-pevil_plugin"],
            &["pytest", "-c", "other.ini"],
            &["pytest", "-o", "addopts=-p evil"],
            &["python3", "-m", "pytest", "--confcutdir", "."],
            &["go", "test", "-exec", "./wrapper"],
            &["go", "test", "-toolexec=./wrapper"],
            &["go", "test", "-overlay", "o.json"],
            &["cargo", "test", "--config", "target.x.runner='./r'"],
            &["cargo", "test", "-Z", "unstable-options"],
            &["rspec", "-r", "./x.rb"],
            &["dotnet", "test", "--logger", "x"],
            &["dotnet", "test", "--collect", "x"],
            &["dotnet", "test", "--test-adapter-path", "."],
            &["node", "--test", "--env-file=.env"],
            &["npx", "jest", "--moduleDirectories", "x"],
            &["npx", "vitest", "run", "--pool", "./pool.js"],
            &["pytest", "-qp", "evil"],
            &["pytest", "--tb=evil"],
            &["node", "--test", "--test-reporter", "./r.mjs"],
            &["bun", "test", "--bail=2", "--coverage"],
        ];
        for a in refused {
            let got = AllowedCommands::TestRunners
                .problem(&argv(a))
                .unwrap_or_default();
            assert!(got.contains("isn't an allowed flag"), "{a:?}: {got}");
        }
    }

    #[test]
    fn keeps_the_ordinary_filters_and_switches_bundled_or_not() {
        for a in [
            &[
                "pytest",
                "-qx",
                "-kfee",
                "--tb=short",
                "-vv",
                "--maxfail",
                "2",
            ][..],
            &[
                "node",
                "--test",
                "--test-reporter=spec",
                "--test-name-pattern",
                "fee",
                "node/",
            ],
            &["npm", "test", "--", "-t", "fee", "--runInBand"],
            &[
                "cargo",
                "test",
                "--lib",
                "fee",
                "--",
                "--nocapture",
                "--test-threads=1",
            ],
            &["bun", "test", "--bail", "--timeout", "5000"],
            &["go", "test", "-v", "-run", "TestFee", "-count=1", "./..."],
            &["pytest", "-q", "-x", "-k", "fee", "-rA"],
            &["npx", "jest", "-t", "fee", "--runInBand"],
            &["bun", "test", "-t", "fee"],
        ] {
            assert_eq!(
                AllowedCommands::TestRunners.problem(&argv(a)),
                None,
                "{a:?}"
            );
        }
    }

    #[test]
    fn needs_a_value_where_a_flag_takes_one_and_refuses_one_where_it_doesnt() {
        assert!(
            AllowedCommands::TestRunners
                .problem(&argv(&["pytest", "-k"]))
                .unwrap()
                .contains("needs a value")
        );
        assert!(
            AllowedCommands::TestRunners
                .problem(&argv(&["go", "test", "-v=true"]))
                .unwrap()
                .contains("isn't an allowed flag")
        );
        assert!(
            AllowedCommands::TestRunners
                .problem(&argv(&["npx", "jest", "--ci=false"]))
                .unwrap()
                .contains("isn't an allowed flag")
        );
    }

    fn copy_with_bins() -> tempfile::TempDir {
        let copy = tempfile::Builder::new()
            .prefix("yarvis-resolve-")
            .tempdir()
            .unwrap();
        let nm = copy.path().join("node_modules");
        std::fs::create_dir_all(nm.join("vitest")).unwrap();
        std::fs::write(nm.join("vitest/cli.js"), "").unwrap();
        std::fs::create_dir(nm.join(".bin")).unwrap();
        std::os::unix::fs::symlink("../vitest/cli.js", nm.join(".bin/vitest")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/true", nm.join(".bin/escape")).unwrap();
        copy
    }

    #[test]
    fn runs_an_installed_tool_straight_from_node_modules_bin() {
        let copy = copy_with_bins();
        let resolved =
            resolve_test_command(&argv(&["npx", "vitest", "run", "a.test.ts"]), copy.path());
        let bin = std::fs::canonicalize(copy.path())
            .unwrap()
            .join("node_modules/.bin/vitest");
        assert_eq!(
            resolved,
            Ok(vec![
                bin.to_string_lossy().into_owned(),
                "run".into(),
                "a.test.ts".into()
            ])
        );
    }

    #[test]
    fn refuses_a_tool_that_isnt_installed_or_whose_link_leaves_the_copy() {
        let copy = copy_with_bins();
        assert!(matches!(
            resolve_test_command(&argv(&["npx", "jest"]), copy.path()),
            Err(Unresolved::NotInstalled(why)) if why.contains("isn't installed")
        ));
        assert!(matches!(
            resolve_test_command(&argv(&["bunx", "escape"]), copy.path()),
            Err(Unresolved::Refused(why)) if why.contains("outside the copy")
        ));
    }

    #[test]
    fn leaves_other_runners_alone() {
        let copy = copy_with_bins();
        assert_eq!(
            resolve_test_command(&argv(&["bun", "test"]), copy.path()),
            Ok(argv(&["bun", "test"]))
        );
    }

    #[test]
    fn counts_tests_from_runner_output() {
        let tc = |total, failed| Some(TestCounts { total, failed });
        let cases: Vec<(&[&str], &str, Option<TestCounts>)> = vec![
            (
                &["bun", "test"],
                " 2 pass\n 1 fail\n 4 expect() calls\nRan 3 tests across 1 file. [5.00ms]",
                tc(3, 1),
            ),
            (
                &["bun", "test"],
                " 3 pass\n 0 fail\nRan 3 tests across 1 file.",
                tc(3, 0),
            ),
            (
                &["npx", "jest"],
                "Tests:       1 failed, 3 passed, 4 total\n",
                tc(4, 1),
            ),
            (
                &["npx", "vitest", "run"],
                " Tests  1 failed | 2 passed (3)\n",
                tc(3, 1),
            ),
            (&["npx", "vitest"], "      Tests  5 passed (5)\n", tc(5, 0)),
            (
                &["npx", "mocha"],
                "  4 passing (12ms)\n  2 failing\n",
                tc(6, 2),
            ),
            (
                &["node", "--test"],
                "ℹ tests 3\nℹ pass 3\nℹ fail 0\n",
                tc(3, 0),
            ),
            (
                &["pytest"],
                "======= 1 failed, 4 passed in 0.12s =======\n",
                tc(5, 1),
            ),
            (
                &["pytest"],
                "==== 2 passed, 1 error in 0.30s ====",
                tc(3, 1),
            ),
            (
                &["pytest", "-q"],
                ".F.\n1 failed, 2 passed in 0.05s\n",
                tc(3, 1),
            ),
            (&["pytest", "-q"], "...\n3 passed in 0.12s\n", tc(3, 0)),
            (
                &["go", "test", "-v"],
                "=== RUN   TestA\n--- PASS: TestA (0.00s)\n--- FAIL: TestB (0.00s)\nFAIL\n",
                tc(2, 1),
            ),
            (&["go", "test"], "ok  \texample.com/p\t0.01s\n", None),
            (
                &["cargo", "test"],
                "test result: ok. 3 passed; 0 failed; 0 ignored\ntest result: FAILED. 1 passed; 1 failed;",
                tc(5, 1),
            ),
            (&["rspec"], "6 examples, 2 failures\n", tc(6, 2)),
            (&["mix", "test"], "4 tests, 0 failures\n", tc(4, 0)),
            (
                &["dotnet", "test"],
                "Passed!  - Failed:     0, Passed:     3, Skipped:     0, Total:     3\nFailed!  - Failed:     1, Passed:     1, Skipped:     0, Total:     2",
                tc(5, 1),
            ),
            // A package script: whichever runner's summary it printed.
            (
                &["npm", "test"],
                "> bun test\n 1 pass\n 0 fail\nRan 1 tests across 1 file.",
                tc(1, 0),
            ),
            (&["npm", "test"], "Error: Cannot find module 'x'\n", None),
        ];
        for (a, output, expected) in cases {
            assert_eq!(parse_test_counts(&argv(a), output), expected, "{a:?}");
        }
    }

    #[test]
    fn lists_the_runner_prefixes() {
        let prefixes = AllowedCommands::TestRunners.prefixes();
        assert!(prefixes.contains(&"python3 -m pytest".to_string()));
        assert_eq!(prefixes.len(), RUNNERS.len());
        let repo = AllowedCommands::RepoChecks.prefixes();
        assert!(repo.starts_with(&prefixes));
        for shown in ["npx tsc --noEmit", "cargo fmt --check", "bun run lint"] {
            assert!(repo.contains(&shown.to_string()), "{shown}");
        }
    }

    fn repo_problem(parts: &[&str]) -> String {
        AllowedCommands::RepoChecks
            .problem(&argv(parts))
            .unwrap_or_default()
    }

    const REPO_COMMANDS: &[&[&str]] = &[
        &["tsc", "--noEmit"],
        &["npx", "tsc", "--noEmit", "-p", "tsconfig.app.json"],
        &["bunx", "biome", "check", "."],
        &["pnpm", "exec", "biome", "lint", "--error-on-warnings"],
        &["yarn", "biome", "format", "src"],
        &["pnpm", "eslint", ".", "--max-warnings", "0"],
        &["npx", "eslint", "--format=stylish", "src"],
        &["ruff", "check", "--select", "E,F", "src"],
        &["uv", "run", "ruff", "check", "--no-fix"],
        &["cargo", "clippy", "--all-targets", "--", "-D", "warnings"],
        &["cargo", "clippy", "--manifest-path", "server/Cargo.toml"],
        &["cargo", "fmt", "--check"],
        &["cargo", "fmt", "--all", "--", "--check"],
        &["npx", "prettier", "--check", "."],
        &["prettier", "-c", "src"],
        &["ruff", "format", "--check", "."],
        &["ruff", "format", "--diff"],
        &["cargo", "build", "--locked", "-p", "core"],
        &["cargo", "check", "--workspace"],
        &["go", "build", "./..."],
        &["go", "vet", "-tags", "integration", "./..."],
        &["swift", "build", "-c", "release"],
        &[
            "cargo",
            "nextest",
            "run",
            "--no-fail-fast",
            "-E",
            "test(fee)",
        ],
        &["swift", "test", "--package-path", "apps/macos"],
        &["./gradlew", "test", "--no-daemon", "--tests", "FeeTest"],
        &["./gradlew", "test", ":core:test"],
        &["bun", "run", "typecheck"],
        &["npm", "run", "lint"],
        &["pnpm", "run", "check"],
        &["pnpm", "build"],
        &["yarn", "typecheck"],
        &["yarn", "run", "check"],
    ];

    #[test]
    fn only_repo_verification_may_run_checks_and_builds() {
        for a in REPO_COMMANDS {
            assert_eq!(repo_problem(a), "", "{a:?}");
            let refused = AllowedCommands::TestRunners
                .problem(&argv(a))
                .unwrap_or_default();
            assert!(
                refused.contains("not an allowed test runner"),
                "{a:?}: {refused}"
            );
        }
        assert_eq!(repo_problem(&["npx", "vitest", "run"]), "");
    }

    #[test]
    fn mutation_testings_list_holds_only_test_runners() {
        let runners = [
            "test", "--test", "vitest", "jest", "mocha", "pytest", "rspec",
        ];
        for (prefix, _) in RUNNERS {
            assert!(runners.contains(prefix.last().unwrap()), "{prefix:?}");
        }
        assert_eq!(RUNNERS.len(), 29);
    }

    #[test]
    fn repo_checks_never_fix_write_or_load_code_and_config() {
        let flags: &[&[&str]] = &[
            &["npx", "tsc", "--noEmit", "--outDir", "x"],
            &["npx", "tsc", "--noEmit", "--watch"],
            &["npx", "biome", "check", "--write"],
            &["npx", "biome", "check", "--fix"],
            &["npx", "biome", "lint", "--apply-unsafe"],
            &["npx", "biome", "format", "--write", "."],
            &["npx", "biome", "check", "--config-path=other"],
            &["npx", "eslint", "--fix", "."],
            &["npx", "eslint", "--fix-dry-run", "."],
            &["npx", "eslint", "-c", "other.js", "."],
            &["npx", "eslint", "--rulesdir", "rules", "."],
            &["npx", "eslint", "--plugin", "x", "."],
            &["npx", "eslint", "--format", "./f.js", "."],
            &["npx", "eslint", "-o", "out.txt", "."],
            &["npx", "prettier", "--check", "--write", "."],
            &["npx", "prettier", "--check", "-w", "."],
            &["npx", "prettier", "--check", "--plugin=./p.js", "."],
            &["npx", "prettier", "--check", "--config", "p.json", "."],
            &["ruff", "check", "--fix"],
            &["ruff", "check", "--unsafe-fixes"],
            &["ruff", "check", "--add-noqa"],
            &["ruff", "check", "--exit-zero"],
            &["ruff", "check", "--config", "r.toml"],
            &["cargo", "clippy", "--fix"],
            &["cargo", "build", "--config", "x"],
            &["cargo", "build", "--target-dir", "x"],
            &["cargo", "check", "-Z", "unstable-options"],
            &["cargo", "clippy", "--", "--cfg", "x"],
            &["cargo", "fmt", "--check", "--", "--config", "x=y"],
            &["cargo", "nextest", "run", "--no-tests=pass"],
            &["cargo", "nextest", "run", "--config-file", "n.toml"],
            &["go", "build", "-o", "out"],
            &["go", "build", "-toolexec=./w"],
            &["go", "build", "-mod=mod"],
            &["go", "vet", "-vettool=./w"],
            &["swift", "build", "-Xswiftc", "-load-plugin"],
            &["swift", "build", "--scratch-path", "x"],
            &["swift", "test", "--toolchain", "x"],
            &["./gradlew", "test", "-I", "init.gradle"],
            &["./gradlew", "test", "--init-script", "i.gradle"],
            &["./gradlew", "test", "-Pversion=1"],
            &["npm", "run", "lint", "--", "--fix"],
            &["yarn", "lint", "--fix"],
            &["bun", "run", "build", "--watch"],
        ];
        for a in flags {
            let got = repo_problem(a);
            assert!(got.contains("isn't an allowed flag"), "{a:?}: {got}");
        }
        for a in [
            &["./gradlew", "test", "publish"][..],
            &["npx", "tsc", "@args.txt", "--noEmit"],
            &["npx", "tsc", "--noEmit", "false"],
            &["npx", "tsc", "--noEmit", "null"],
            &["cargo", "clippy", "--", "@flags.txt"],
            &["cargo", "clippy", "--", "-D", "@flags.txt"],
            &["ruff", "check", "@args.txt"],
            &["pytest", "@args.txt"],
            &["npm", "run", "build", "deploy"],
        ] {
            let got = repo_problem(a);
            assert!(got.contains("isn't an allowed argument"), "{a:?}: {got}");
        }
    }

    #[test]
    fn repo_checks_never_install_publish_or_run_other_tasks() {
        for a in [
            &["npm", "publish"][..],
            &["npm", "install"],
            &["npm", "run", "deploy"],
            &["yarn", "check"],
            &["gradle", "test"],
            &["./gradlew", "build"],
            &["cargo", "publish"],
            &["cargo", "install", "x"],
            &["cargo", "run"],
            &["go", "generate"],
            &["swift", "run"],
            &["biome", "migrate"],
        ] {
            let got = repo_problem(a);
            assert!(got.contains("not an allowed command"), "{a:?}: {got}");
        }
        for a in [
            &["bunx", "tsc", "--noEmit", "-p", "../other"][..],
            &["cargo", "check", "--manifest-path=../x/Cargo.toml"],
        ] {
            let got = repo_problem(a);
            assert!(got.contains("climbs out"), "{a:?}: {got}");
        }
    }

    #[test]
    fn a_formatter_must_be_told_only_to_check() {
        for a in [
            &["npx", "tsc"][..],
            &["npx", "tsc", "-p", "."],
            &["cargo", "fmt"],
            &["cargo", "fmt", "--all"],
            &["npx", "prettier", "."],
            &["ruff", "format", "."],
        ] {
            let got = repo_problem(a);
            assert!(got.contains("writes files without it"), "{a:?}: {got}");
        }
    }

    #[test]
    fn a_flag_is_never_taken_as_another_flags_value() {
        for a in [
            &["npx", "jest", "-t", "--config=./other.js"][..],
            &["npx", "vitest", "run", "-t", "--config=./other.ts"],
            &["./gradlew", "test", "--tests", "--init-script=x.gradle"],
            &["./gradlew", "test", "--tests", "-x", "test"],
            &["ruff", "format", "--exclude", "--check", "."],
            &["cargo", "fmt", "-p", "--check"],
        ] {
            let got = repo_problem(a);
            assert!(got.contains("needs a value"), "{a:?}: {got}");
        }
        assert_eq!(repo_problem(&["npx", "jest", "-t=-1 of 2"]), "");
    }

    #[test]
    fn some_tools_start_with_a_flag_of_ours() {
        let copy = copy_with_bins();
        for (given, started) in [
            (
                &["swift", "test", "--filter", "Fee"][..],
                &["swift", "test", "--disable-sandbox", "--filter", "Fee"][..],
            ),
            (
                &["swift", "build", "--disable-sandbox"],
                &["swift", "build", "--disable-sandbox"],
            ),
            (
                &["uv", "run", "ruff", "check", "src"],
                &["uv", "run", "ruff", "check", "--no-fix", "src"],
            ),
        ] {
            assert_eq!(
                resolve_test_command(&argv(given), copy.path()),
                Ok(argv(started))
            );
        }
    }

    #[test]
    fn counts_tests_for_repo_only_runners_and_none_for_checks() {
        let tc = |total, failed| Some(TestCounts { total, failed });
        let nextest = &["cargo", "nextest", "run"][..];
        let swift = &["swift", "test"][..];
        let gradle = &["./gradlew", "test"][..];
        let xctest_none = "Executed 0 tests, with 0 failures (0 unexpected)\n";
        let cases: Vec<(&[&str], String, Option<TestCounts>)> = vec![
            (
                nextest,
                "     Summary [   0.012s] 5 tests run: 4 passed, 1 failed, 2 skipped\n".into(),
                tc(5, 1),
            ),
            (
                nextest,
                "     Summary [   0.012s] 2/9 tests run: 0 passed, 1 failed, 1 timed out\n".into(),
                tc(2, 2),
            ),
            (
                nextest,
                "     Summary [   0.000s] 0 tests run: 0 passed, 3 skipped\n".into(),
                tc(0, 0),
            ),
            (
                swift,
                "Executed 3 tests, with 1 failure (0 unexpected) in 0.1 (0.1) seconds\nTest run with 0 tests in 0 suites passed after 0.001 seconds.\n".into(),
                tc(3, 1),
            ),
            (
                swift,
                format!("{xctest_none}Test run with 4 tests in 1 suite failed after 0.1 seconds with 2 issues.\n"),
                tc(4, 2),
            ),
            (
                swift,
                format!("{xctest_none}Test run with 0 tests in 0 suites passed after 0.001 seconds."),
                tc(0, 0),
            ),
            (gradle, "6 tests completed, 2 failed\n".into(), tc(6, 2)),
            (
                gradle,
                "> Task :test NO-SOURCE\nBUILD SUCCESSFUL\n".into(),
                tc(0, 0),
            ),
            (
                gradle,
                "> Task :a:test NO-SOURCE\n> Task :b:test\nBUILD SUCCESSFUL\n".into(),
                None,
            ),
            (
                &["npm", "run", "check"],
                "Ran 0 tests across 1 file.".into(),
                None,
            ),
            (
                &["cargo", "build"],
                "test result: ok. 0 passed; 0 failed;".into(),
                None,
            ),
        ];
        for (a, output, expected) in cases {
            assert_eq!(parse_test_counts(&argv(a), &output), expected, "{a:?}");
        }
    }
}
