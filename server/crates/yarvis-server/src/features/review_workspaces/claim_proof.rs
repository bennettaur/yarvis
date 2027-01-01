//! Proves a claim by running its test on the PR's base and head. The claim
//! ledger's matcher names a test; the server builds the command, runs it in
//! `test_sandbox` and decides from the results, so no model says a claim is proved.
//!
//! Running a PR's code is the user's decision. Only the route below starts a
//! run, behind mutation testing's gate: nothing in review prep, a specialist or
//! a replay may call [`start_claim_proof`].
//!
//! The PR's code writes the output the results are read from, so a proof guards
//! against a mistaken claim, not a hostile author.

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State as AxumState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_git::GitRunOptions;

use super::checklist::newest_claims;
use super::git::{ChangeStatus, ChangedFileWithSizes, ReviewGit, read_whole_file};
use super::mutant_copy::{
    AGENT_FILES, CopiedPr, create_mutant_copy, mutant_copy_path, remove_any, remove_mutant_copy,
};
use super::mutants::{PlannedTestCommand, is_test_path};
use super::mutation_report::BaselineResult;
use super::mutation_testing::{GatedPr, mutation_testing_gate};
use super::progress::RunHandle;
use super::repo_commands::{run_commands, sandbox_for, test_timeout_cap};
use super::routes_support::{fail, pr_ids};
use super::service::{
    ReadyPr, ReviewDeps, ReviewResult, ReviewWorkspaceError, changed_files, get_review_pr,
    ready_from, require_active_workspace, review_deps, safe_message,
};
use super::test_commands::{AllowedCommands, parse_ran_counts};
use super::test_sandbox::SandboxPaths;
use super::verification::answer::{Claim, Place, ProofTest};
use super::verification::second_opinion::cited_file;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::lib::keyed_lock::KeyedLock;
use crate::features::pr::types::is_commit_sha;

/// Each test runs this many times on each side: a result that changes is no proof.
const ROUNDS: usize = 2;

// ---------------------------------------------------------------------------
// The test
// ---------------------------------------------------------------------------

/// A language whose tests Yarvis can find and run one of.
#[derive(Clone, Copy)]
enum Language {
    JavaScript,
    Python,
    Go,
}

impl Language {
    fn of(path: &str) -> Option<Self> {
        match path.rsplit('.').next()? {
            "js" | "jsx" | "ts" | "tsx" | "mjs" | "mts" | "cjs" | "cts" => Some(Self::JavaScript),
            "py" => Some(Self::Python),
            "go" => Some(Self::Go),
            _ => None,
        }
    }
}

/// A call that declares a JavaScript test, up to where its name starts.
static JS_TEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^\w.$])(x?it|x?test|fit)((?:\.\w+)*)\s*(?:<[^<>()]*>\s*)?[(`]\s*")
        .expect("valid pattern")
});
static PY_TEST: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([ \t]*)(?:async[ \t]+)?def[ \t]+(test\w*)[ \t]*\(").expect("valid pattern")
});
static PY_BLOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([ \t]*)(?:class[ \t]+(\w+)|\S)").expect("valid pattern"));
static GO_TEST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^func (Test\w*)[ \t]*\(").expect("valid pattern"));

/// The test that holds line `line` of a test file, when a model called it
/// `name`: the nearest one declared at or above the line. Without this a claim
/// could be proved by a test that has nothing to do with its assertion.
pub fn test_at(path: &str, text: &[u8], line: u64, name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(text);
    let end = text
        .split_inclusive('\n')
        .take(line as usize)
        .map(str::len)
        .sum::<usize>();
    let declared = match Language::of(path)? {
        Language::JavaScript => js_test(&text, end, name)?,
        Language::Python => py_test(&text[..end], name)?,
        Language::Go => {
            let test = GO_TEST.captures_iter(&text[..end]).last()?;
            (&test[1] == name).then(|| name.to_string())?
        }
    };
    // It becomes an argument, so nothing that could be read as a flag.
    let plain = !declared.is_empty()
        && !declared.starts_with('-')
        && !declared.chars().any(char::is_control);
    plain.then_some(declared)
}

fn js_test(text: &str, end: usize, name: &str) -> Option<String> {
    let (known, at) = JS_TEST
        .captures_iter(text)
        .take_while(|c| c.get(1).is_some_and(|word| word.start() < end))
        .filter_map(|c| {
            let mut known = true;
            for part in c[2].split('.').skip(1) {
                match part {
                    "only" | "skip" | "concurrent" | "serial" | "sequential" | "failing"
                    | "fails" => {}
                    // Its name is built from a table, or comes after a condition.
                    "each" | "for" | "if" | "skipIf" | "runIf" | "todo" | "todoIf" => known = false,
                    // `test.describe` and the like declare no test.
                    _ => return None,
                }
            }
            Some((known, c.get(0)?.end()))
        })
        .last()?;
    let (declared, raw) = js_string(&text[at..]).filter(|_| known)?;
    (declared == name || raw == name).then_some(declared)
}

/// The string literal `text` opens with, as the runner sees it and as written.
/// `None` for one with a value or a control character in it.
fn js_string(text: &str) -> Option<(String, &str)> {
    let quote = text.chars().next().filter(|c| "'\"`".contains(*c))?;
    let mut value = String::new();
    let mut chars = text.char_indices().skip(1).peekable();
    while let Some((at, c)) = chars.next() {
        match c {
            '\n' => return None,
            '$' if quote == '`' && chars.peek().is_some_and(|(_, next)| *next == '{') => {
                return None;
            }
            '\\' => {
                let (_, escaped) = chars.next().filter(|(_, c)| !c.is_alphanumeric())?;
                value.push(escaped);
            }
            c if c == quote => return Some((value, &text[1..at])),
            c => value.push(c),
        }
    }
    None
}

/// pytest's id for the last test in `text`, with the classes around it.
fn py_test(text: &str, name: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let (at, test) = lines
        .iter()
        .enumerate()
        .rev()
        .find_map(|(at, line)| Some((at, PY_TEST.captures(line)?)))?;
    let mut indent = test[1].len();
    let mut id = test[2].to_string();
    for line in lines[..at].iter().rev() {
        let Some(block) = PY_BLOCK.captures(line) else {
            continue;
        };
        if block[1].len() >= indent || line.trim_start().starts_with('#') {
            continue;
        }
        indent = block[1].len();
        if let Some(class) = block.get(2) {
            id = format!("{}::{id}", class.as_str());
        } else if line.contains("def ") {
            // A function inside a function is no test.
            return None;
        }
    }
    (id == name || test[2] == *name).then_some(id)
}

/// The command that runs one test, from the copy's own files, or why there is
/// none. Read before any of the PR's code has run in the copy.
fn build_command(copy: &Path, place: &Place, name: &str) -> Result<Vec<String>, String> {
    let path = place.path.as_str();
    let language =
        Language::of(path).ok_or("running a test in this language isn't supported yet")?;
    let text = cited_file(copy, path).ok_or("the test isn't in the checkout")?;
    let name = &test_at(path, &text, place.line, name).ok_or("the test isn't in the checkout")?;
    if !is_test_path(path) {
        return Err("the test is in the same file as the code it tests".into());
    }
    if path.starts_with(['-', '@']) {
        return Err("the test's path can't be passed to a test runner".into());
    }
    let argv = |parts: &[&str]| Ok(parts.iter().map(|p| p.to_string()).collect());
    match language {
        Language::JavaScript => {
            let pattern = format!("(^| ){}$", escape_pattern(name));
            let manifest: Value = cited_file(copy, "package.json")
                .and_then(|text| serde_json::from_slice(&text).ok())
                .unwrap_or_default();
            let depends_on = |package: &str| {
                ["dependencies", "devDependencies"]
                    .iter()
                    .any(|group| manifest[group].get(package).is_some())
            };
            let bun_script = manifest["scripts"]["test"]
                .as_str()
                .is_some_and(|script| script.trim_start().starts_with("bun test"));
            let imports_bun = String::from_utf8_lossy(&text).contains("bun:test");
            if !imports_bun && depends_on("vitest") {
                argv(&["npx", "vitest", "run", path, "-t", &pattern])
            } else if !imports_bun && depends_on("jest") {
                let file = escape_pattern(path);
                argv(&["npx", "jest", &file, "--no-watchman", "-t", &pattern])
            } else if imports_bun || bun_script {
                argv(&["bun", "test", &format!("./{path}"), "-t", &pattern])
            } else {
                Err("no test runner Yarvis knows is in the repo's root package.json".into())
            }
        }
        Language::Python => {
            let test = format!("{path}::{name}");
            if cited_file(copy, "uv.lock").is_some() {
                argv(&["uv", "run", "pytest", &test])
            } else if cited_file(copy, "poetry.lock").is_some() {
                argv(&["poetry", "run", "pytest", &test])
            } else {
                argv(&["python3", "-m", "pytest", &test])
            }
        }
        Language::Go => {
            if cited_file(copy, "go.mod").is_none() {
                return Err("there is no go.mod at the repo's root".into());
            }
            let folder = path
                .rsplit_once('/')
                .map_or(".".into(), |(folder, _)| format!("./{folder}"));
            argv(&[
                "go",
                "test",
                "-v",
                "-count=1",
                "-run",
                &format!("^{name}$"),
                &folder,
            ])
        }
    }
}

/// `text` as a JavaScript regular expression that matches only it.
fn escape_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if r"\^$.*+?()[]{}|".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// ---------------------------------------------------------------------------
// Deciding
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProofOutcome {
    Proved,
    /// The test passes on the head and won't load on the base, so it shows the
    /// new behaviour without showing the old one was different.
    Weak,
    /// The claim is that behaviour stays the same, and the test passes on both sides.
    Unchanged,
    NotProved,
    /// The test fails on the head.
    Failed,
    Flaky,
    CouldntRun,
    /// The user stopped the run before this test had a result.
    NotRun,
}

impl ProofOutcome {
    /// How much it says, so a run that said nothing can't hide one that did.
    fn weight(self) -> u8 {
        match self {
            Self::NotRun => 0,
            Self::CouldntRun => 1,
            _ => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TestRun {
    Passed,
    Failed,
    /// The test uses something the base doesn't have.
    WontLoad,
    CouldntRun(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Runner {
    Bun,
    Vitest,
    Jest,
    Pytest,
    Go,
}

impl Runner {
    /// The runner of a command [`build_command`] made.
    fn of(argv: &[String]) -> Self {
        let has = |word: &str| argv.iter().take(3).any(|arg| arg == word);
        if has("vitest") {
            Self::Vitest
        } else if has("jest") {
            Self::Jest
        } else if has("pytest") {
            Self::Pytest
        } else if has("go") {
            Self::Go
        } else {
            Self::Bun
        }
    }

    /// Whether the runner itself says the test's file didn't load. A test's own
    /// output can hold any error's text, so only the runner's heading counts.
    fn says_unloaded(self, output: &str) -> bool {
        static HEADINGS: LazyLock<[Regex; 5]> = LazyLock::new(|| {
            [
                r"(?m)^# Unhandled error between tests\s*$",
                r"(?m)Failed Suites [0-9]+",
                r"(?m)^\s*● .*Test suite failed to run\s*$",
                r"(?m)^(?:_+ ERROR collecting .* _+|ImportError while loading conftest .*)\s*$",
                r"(?m)^FAIL\s+\S+ \[(?:build|setup) failed\]\s*$",
            ]
            .map(|heading| Regex::new(heading).expect("valid pattern"))
        });
        let heading = match self {
            Self::Bun => 0,
            Self::Vitest => 1,
            Self::Jest => 2,
            Self::Pytest => 3,
            Self::Go => 4,
        };
        HEADINGS[heading].is_match(output)
    }

    /// Why the run can't be put down to the file at `path` alone. Vitest and Jest
    /// take the path as a filter, which other files can match.
    fn other_files(self, output: &str, path: &str) -> Option<String> {
        static FILES: LazyLock<[Regex; 2]> = LazyLock::new(|| {
            [
                r"(?m)^\s*Test Files\s.*\(([0-9]+)\)\s*$",
                r"(?m)^Test Suites:.*?([0-9]+) total",
            ]
            .map(|files| Regex::new(files).expect("valid pattern"))
        });
        let files = match self {
            Self::Vitest => &FILES[0],
            Self::Jest => &FILES[1],
            _ => return None,
        };
        let Some(found) = files.captures_iter(output).last() else {
            return Some("its output doesn't say which files ran".into());
        };
        if &found[1] != "1" {
            return Some(format!("its path matches {} test files", &found[1]));
        }
        let named = output.match_indices(path).any(|(at, _)| {
            let after = output[at + path.len()..].chars().next();
            output[..at].ends_with(char::is_whitespace)
                && !after.is_some_and(|c| c.is_alphanumeric() || "._-/".contains(c))
        });
        (!named).then(|| "its output doesn't name the test's file".into())
    }
}

/// What a test prints when it uses something that isn't there. The name in the
/// first group, if any, is the type it was missing from.
static MISSING_API: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"TypeError: .* is not a (?:function|constructor)",
        r"|(?m:^\s*(?:error|Error): Cannot find (?:module|package) )",
        r"|Element type is invalid",
        r"|AttributeError: (?:module|type object) .* has no attribute",
        r"|AttributeError: '([^'\n]+)' object has no attribute",
        r"|TypeError: .* got an unexpected keyword argument",
        r"|(?m:^E\s+(?:ImportError|ModuleNotFoundError): )",
    ))
    .expect("valid pattern")
});

fn misses_an_api(output: &str) -> bool {
    // An attribute of `None` is a wrong value rather than a missing API.
    MISSING_API
        .captures_iter(output)
        .any(|c| c.get(1).is_none_or(|of| of.as_str() != "NoneType"))
}

/// Reads one run of the test in `path`. Only a run that says exactly how the
/// test went is a pass or a fail.
fn read_run(result: &BaselineResult, path: &str, on_base: bool) -> TestRun {
    if let Some(missing) = &result.missing {
        return TestRun::CouldntRun(missing.clone());
    }
    let Some(exit_code) = result.exit_code else {
        let why = result.problem.as_deref().unwrap_or("it was stopped");
        return TestRun::CouldntRun(why.into());
    };
    let runner = Runner::of(&result.argv);
    if let Some(why) = runner.other_files(&result.output, path) {
        return TestRun::CouldntRun(why);
    }
    if exit_code != 0 && runner.says_unloaded(&result.output) {
        // On the head that is the PR's own mistake: what this machine lacks is
        // `missing`, above.
        return if on_base {
            TestRun::WontLoad
        } else {
            TestRun::Failed
        };
    }
    let Some(counts) = parse_ran_counts(&result.argv, &result.output) else {
        return TestRun::CouldntRun("its output doesn't say how many tests ran".into());
    };
    // pytest and Go pick the test by its exact name, and may count its cases.
    let by_exact_name = matches!(runner, Runner::Pytest | Runner::Go);
    match (counts.total, counts.failed) {
        (0, _) => TestRun::CouldntRun("no test matched its name".into()),
        (n, _) if n > 1 && !by_exact_name => {
            TestRun::CouldntRun(format!("{n} tests match its name"))
        }
        (_, 0) if exit_code == 0 => TestRun::Passed,
        (_, failed) if exit_code != 0 && failed > 0 => {
            if on_base && misses_an_api(&result.output) {
                TestRun::WontLoad
            } else {
                TestRun::Failed
            }
        }
        _ => TestRun::CouldntRun("its exit code and its results disagree".into()),
    }
}

fn passes(runs: &[TestRun]) -> bool {
    runs.iter().all(|run| *run == TestRun::Passed)
}

/// How a test went on one side: the same every round, or why it can't be used.
fn settled(runs: &[TestRun], side: &str) -> Result<TestRun, (ProofOutcome, String)> {
    for run in runs {
        if let TestRun::CouldntRun(why) = run {
            return Err((ProofOutcome::CouldntRun, format!("On the {side}, {why}.")));
        }
    }
    match runs {
        [first, rest @ ..] if rest.iter().all(|run| run == first) => Ok(first.clone()),
        _ => Err((
            ProofOutcome::Flaky,
            format!("Its result changed between two runs on the {side}."),
        )),
    }
}

/// What the runs prove. `base` is empty when the head alone settled it.
fn decide(head: &[TestRun], base: &[TestRun], keeps_behaviour: bool) -> (ProofOutcome, String) {
    use ProofOutcome::{CouldntRun, Failed, NotProved, Proved, Unchanged, Weak};
    match settled(head, "head") {
        Err(outcome) => return outcome,
        Ok(TestRun::Passed) => {}
        Ok(_) => return (Failed, "Its test fails or won't load on this PR.".into()),
    }
    let base = match settled(base, "base") {
        Err(outcome) => return outcome,
        Ok(base) => base,
    };
    let (outcome, reason) = match (base, keeps_behaviour) {
        (TestRun::Passed, true) => (Unchanged, "Passes with and without the change."),
        (TestRun::Passed, false) => (NotProved, "Its test passes without the change too."),
        (TestRun::WontLoad, false) => (
            Weak,
            "The test uses something new, so on the base it breaks rather than showing the old behaviour.",
        ),
        (TestRun::WontLoad, true) => (
            CouldntRun,
            "The test uses something new, so it can't run on the base to compare.",
        ),
        (_, true) => (
            NotProved,
            "Its test fails without the change, so the behaviour isn't the same.",
        ),
        (_, false) => (Proved, "Fails without the change, passes with it."),
    };
    (outcome, reason.into())
}

// ---------------------------------------------------------------------------
// The base copy
// ---------------------------------------------------------------------------

/// A file to put back as the base has it.
struct BaseFile {
    path: String,
    bytes: Vec<u8>,
    executable: bool,
}

/// What turns a copy of the head into the base with the head's tests.
#[derive(Default)]
struct BaseEdits {
    remove: Vec<String>,
    write: Vec<BaseFile>,
}

impl BaseEdits {
    fn is_empty(&self) -> bool {
        self.remove.is_empty() && self.write.is_empty()
    }
}

/// Whether the base copy takes `path` from the base: not a test, and not what
/// a copy never holds.
fn from_base(path: &str) -> bool {
    let mut segments = path.split('/');
    let top = segments.next().unwrap_or_default();
    let is_git = |segment: &str| segment.eq_ignore_ascii_case(".git");
    !is_test_path(path) && !AGENT_FILES.contains(&top) && !is_git(top) && !segments.any(is_git)
}

async fn base_edits(
    git: &ReviewGit,
    clone_path: &Path,
    merge_base_sha: &str,
    files: &[ChangedFileWithSizes],
) -> Result<BaseEdits, String> {
    let mut edits = BaseEdits::default();
    for file in files {
        if file.status != ChangeStatus::Deleted && from_base(&file.path) {
            edits.remove.push(file.path.clone());
        }
        let old_path = file.old_path.as_deref().unwrap_or(&file.path);
        if file.status == ChangeStatus::Added || !from_base(old_path) {
            continue;
        }
        let read = read_whole_file(git, clone_path, merge_base_sha, old_path)
            .await
            .map_err(|e| safe_message(&e))?;
        // A base missing a file would fail the test for the wrong reason.
        let (bytes, executable) = read
            .filter(|(bytes, _)| !bytes.starts_with(b"version https://git-lfs.github.com/"))
            .ok_or_else(|| {
                format!(
                    "the base couldn't be rebuilt: {old_path} is a link, a submodule or in Git LFS"
                )
            })?;
        edits.write.push(BaseFile {
            path: old_path.to_string(),
            bytes,
            executable,
        });
    }
    Ok(edits)
}

/// `path` in the copy, refused when a folder on the way is a link the PR put
/// there. `None` when a folder is missing and `create` is off.
fn path_in_copy(copy: &Path, path: &str, create: bool) -> std::io::Result<Option<PathBuf>> {
    let mut at = copy.to_path_buf();
    let (folders, name) = path.rsplit_once('/').unwrap_or(("", path));
    for folder in folders.split('/').filter(|f| !f.is_empty()) {
        at.push(folder);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) if !create => return Ok(None),
            Ok(_) => {
                return Err(std::io::Error::other(format!(
                    "{folder} is not a plain folder"
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                std::fs::create_dir(&at)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(Some(at.join(name)))
}

/// Applied before any of the PR's code runs in the copy.
fn apply_base_edits(copy: &Path, edits: &BaseEdits) -> std::io::Result<()> {
    // Removed first, so a folder can replace a file of the same name.
    for path in &edits.remove {
        if let Some(target) = path_in_copy(copy, path, false)? {
            remove_any(&target)?;
            // The base may have a file where the PR made this folder. Only an
            // empty folder goes.
            let mut folder = target.parent();
            while let Some(at) = folder.filter(|at| *at != copy && std::fs::remove_dir(at).is_ok())
            {
                folder = at.parent();
            }
        }
    }
    for file in &edits.write {
        let Some(target) = path_in_copy(copy, &file.path, true)? else {
            continue;
        };
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(if file.executable { 0o755 } else { 0o644 })
            .open(&target)?
            .write_all(&file.bytes)?;
    }
    Ok(())
}

/// The changed packages other code loads from ignored build output, which the
/// base copy still has as the PR built it. Asked of a copy no PR code has run in.
async fn built_packages(git: &ReviewGit, copy: &Path, edits: &BaseEdits) -> Vec<String> {
    let changed = edits.write.iter().map(|file| &file.path);
    let packages: BTreeSet<&str> = edits
        .remove
        .iter()
        .chain(changed)
        .filter_map(|path| {
            Path::new(path)
                .ancestors()
                .skip(1)
                .filter_map(Path::to_str)
                .filter(|folder| !folder.is_empty())
                .find(|folder| cited_file(copy, &format!("{folder}/package.json")).is_some())
        })
        .collect();
    let mut built = Vec::new();
    for package in packages {
        let manifest: Value = cited_file(copy, &format!("{package}/package.json"))
            .and_then(|text| serde_json::from_slice(&text).ok())
            .unwrap_or_default();
        let mut entries = Vec::new();
        for field in ["main", "module", "exports"] {
            strings_in(&manifest[field], &mut entries);
        }
        for entry in entries {
            let path = format!("{package}/{}", entry.trim_start_matches("./"));
            let args = ["check-ignore", "-q", "--", &path].map(String::from);
            let ignored = copy.join(&path).is_file()
                && git
                    .local
                    .run(args.into(), GitRunOptions::in_dir(copy))
                    .await
                    .is_ok_and(|asked| asked.exit_code == 0);
            if ignored {
                built.push(package.to_string());
                break;
            }
        }
    }
    built
}

fn strings_in<'a>(value: &'a Value, found: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => found.push(text),
        Value::Array(items) => items.iter().for_each(|item| strings_in(item, found)),
        Value::Object(fields) => fields.values().for_each(|field| strings_in(field, found)),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// A run
// ---------------------------------------------------------------------------

/// A claim with a test to run.
struct Target {
    /// The claim's place in the ledger.
    index: usize,
    claim: String,
    place: Place,
    test: ProofTest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProofResult {
    index: usize,
    claim: String,
    outcome: ProofOutcome,
    reason: String,
}

impl Target {
    fn result(&self, outcome: ProofOutcome, reason: String) -> ProofResult {
        ProofResult {
            index: self.index,
            claim: self.claim.clone(),
            outcome,
            reason,
        }
    }
}

impl ProofResult {
    fn not_run(target: &Target) -> Self {
        target.result(
            ProofOutcome::NotRun,
            "Not run: you stopped the tests.".into(),
        )
    }
}

/// The claims whose tests can be run, from a stored claims section.
fn targets(claims: &Value) -> Vec<Target> {
    let items: Vec<Claim> = serde_json::from_value(claims["items"].clone()).unwrap_or_default();
    items
        .into_iter()
        .enumerate()
        .filter_map(|(index, claim)| {
            Some(Target {
                index,
                place: claim.test?,
                test: claim.proof_test?,
                claim: claim.claim,
            })
        })
        .collect()
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct ProofRow {
    id: Uuid,
    claims_run_id: Uuid,
    head_sha: String,
    status: String,
    results: Option<Value>,
    error: Option<String>,
}

async fn latest_proof(db: &PgPool, pr_id: Uuid) -> sqlx::Result<Option<ProofRow>> {
    sqlx::query_as(
        "SELECT id, claims_run_id, head_sha, status, results, error FROM claim_proofs \
         WHERE pr_id = $1 ORDER BY started_at DESC LIMIT 1",
    )
    .bind(pr_id)
    .fetch_optional(db)
    .await
}

/// A PR's newest proof run, as its checklist shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimProofRun {
    pub id: Uuid,
    pub status: String,
    /// Why no test ran.
    pub error: Option<String>,
    /// True when it ran on the PR's head now.
    pub current: bool,
}

/// The newest proof run of the claims `claims_run_id` answered, or the one still
/// going. Puts on each claim the newest result that says something about it, so
/// running the tests again and stopping, or failing to, clears nothing.
pub async fn attach_claim_proof(
    db: &PgPool,
    pr_id: Uuid,
    head_sha: Option<&str>,
    claims_run_id: &str,
    mut claims: Option<&mut Value>,
) -> sqlx::Result<Option<ClaimProofRun>> {
    let rows: Vec<ProofRow> = sqlx::query_as(
        "SELECT id, claims_run_id, head_sha, status, results, error FROM claim_proofs \
         WHERE pr_id = $1 AND (claims_run_id::text = $2 OR status = 'running') \
         ORDER BY started_at DESC",
    )
    .bind(pr_id)
    .bind(claims_run_id)
    .fetch_all(db)
    .await?;
    let is_current = |row: &ProofRow| head_sha == Some(row.head_sha.as_str());
    let run = rows.first().map(|row| ClaimProofRun {
        id: row.id,
        status: row.status.clone(),
        error: row.error.clone(),
        current: is_current(row),
    });
    let items = claims
        .as_mut()
        .and_then(|claims| claims["items"].as_array_mut());
    let Some(items) = items else {
        return Ok(run);
    };
    let mut weights: HashMap<usize, u8> = HashMap::new();
    for row in rows
        .iter()
        .filter(|row| row.claims_run_id.to_string() == claims_run_id)
    {
        let results: Vec<ProofResult> = row
            .results
            .clone()
            .and_then(|results| serde_json::from_value(results).ok())
            .unwrap_or_default();
        for result in results {
            let weight = result.outcome.weight();
            if weights
                .get(&result.index)
                .is_some_and(|shown| *shown >= weight)
            {
                continue;
            }
            let Some(item) = items
                .get_mut(result.index)
                .filter(|item| item["claim"] == result.claim.as_str())
                .and_then(Value::as_object_mut)
            else {
                continue;
            };
            weights.insert(result.index, weight);
            item.insert(
                "proof".into(),
                json!({
                    "outcome": result.outcome,
                    "reason": result.reason,
                    "current": is_current(row),
                }),
            );
        }
    }
    Ok(run)
}

struct ProofContext {
    id: Uuid,
    workspace_id: Uuid,
    claims_run_id: Uuid,
    head_sha: String,
    ready: ReadyPr,
    /// The head's copy, then the base's.
    copy_ids: [Uuid; 2],
    targets: Vec<Target>,
    cancel: CancellationToken,
}

/// One proof run at a time per PR.
static START_LOCK: LazyLock<KeyedLock> = LazyLock::new(KeyedLock::new);

pub struct StartProof {
    pub head_sha: String,
    /// The claims result the user was looking at.
    pub claims_run_id: Uuid,
    /// The user's yes to running the tests of a PR with no setup script.
    pub confirm_run_tests: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedProof {
    pub run_id: Uuid,
    /// True when one was already running.
    pub existing: bool,
}

/// Starts the tests behind a PR's claims. Called only from the user's own route.
pub async fn start_claim_proof(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    request: StartProof,
    deps: Arc<dyn ReviewDeps>,
) -> ReviewResult<StartedProof> {
    let conflict = |why: &str| ReviewWorkspaceError::conflict(why);
    let _guard = START_LOCK.lock(&pr_id.to_string()).await;
    let db = state.db.pool()?;
    require_active_workspace(db, workspace_id).await?;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    if let Some(latest) = latest_proof(db, pr.id).await?
        && latest.status == "running"
    {
        return Ok(StartedProof {
            run_id: latest.id,
            existing: true,
        });
    }
    let head_sha = mutation_testing_gate(GatedPr::from(&pr), request.confirm_run_tests)
        .map_err(|blocked| conflict(&blocked.reason))?;
    if request.head_sha != head_sha {
        return Err(conflict("the pull request has moved; look at it again"));
    }
    let claims = newest_claims(db, &pr.ref_key, &head_sha)
        .await?
        .filter(|claims| claims.run_id == request.claims_run_id.to_string())
        .ok_or_else(|| conflict("the claims have changed; look at them again"))?;
    if claims.head_sha.as_deref() != Some(head_sha.as_str()) {
        return Err(conflict(
            "the claims are from an earlier commit; run the claim ledger again",
        ));
    }
    let targets = targets(&claims.report["claims"]);
    if targets.is_empty() {
        return Err(conflict("no claim has a test to run"));
    }
    let ready = ready_from(state, pr.clone(), deps.as_ref()).await?;
    // Held until both copies are made, so nothing moves the worktree under them.
    let Some(claim) = state
        .review_workspaces
        .progress
        .claim_run(&pr.id.to_string())
    else {
        return Err(conflict("this pull request is still being updated"));
    };
    let id = Uuid::new_v4();
    // Mutation testing's registry: its keys are run ids, so the two never meet.
    let registry = &state.review_workspaces.mutation.registry;
    let cancel = match registry.start(&id.to_string()) {
        Ok(cancel) => cancel,
        Err(e) => {
            claim.finish();
            return Err(ReviewWorkspaceError::internal(e));
        }
    };
    let context = ProofContext {
        id,
        workspace_id,
        claims_run_id: request.claims_run_id,
        head_sha,
        ready,
        copy_ids: [Uuid::new_v4(), Uuid::new_v4()],
        targets,
        cancel,
    };
    // Its own task: a request dropped part way must not leave a row nothing is running.
    tokio::spawn(begin(state.clone(), context, claim))
        .await
        .map_err(ReviewWorkspaceError::internal)??;
    Ok(StartedProof {
        run_id: id,
        existing: false,
    })
}

/// Records the run and leaves it going in the background.
async fn begin(state: AppState, context: ProofContext, claim: RunHandle) -> ReviewResult<()> {
    let recorded = async {
        sqlx::query(
            "INSERT INTO claim_proofs \
               (id, workspace_id, pr_id, claims_run_id, head_sha, instance, copy_ids, started_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(context.id)
        .bind(context.workspace_id)
        .bind(context.ready.pr.id)
        .bind(context.claims_run_id)
        .bind(&context.head_sha)
        .bind(&state.instance.name)
        .bind(&context.copy_ids[..])
        // This process's clock, which the startup sweep compares with its boot time.
        .bind(Utc::now())
        .execute(state.db.pool()?)
        .await?;
        ReviewResult::Ok(())
    }
    .await;
    if let Err(e) = recorded {
        let registry = &state.review_workspaces.mutation.registry;
        registry.finish(&context.id.to_string());
        claim.finish();
        return Err(e);
    }
    tokio::spawn(run_proof(state, context, claim));
    Ok(())
}

/// `work`, with a panic as an error, so a run always gets to save how it ended.
pub(super) async fn caught<T>(work: impl Future<Output = Result<T, String>>) -> Result<T, String> {
    AssertUnwindSafe(work)
        .catch_unwind()
        .await
        .unwrap_or_else(|_| Err("Yarvis hit an error; see Settings → Diagnostics".into()))
}

/// Copies the checkout for the head, then for the base.
async fn make_copies(state: &AppState, context: &ProofContext) -> Result<[PathBuf; 2], String> {
    let copied = CopiedPr::from(&context.ready.pr);
    let copy = async |id: Uuid| {
        create_mutant_copy(
            state.workspaces.root(),
            &copied,
            id,
            &context.head_sha,
            &state.review_workspaces.mutation.deps.copy,
        )
        .await
        .map(|copy| copy.path)
    };
    let [head, base] = context.copy_ids;
    Ok([copy(head).await?, copy(base).await?])
}

async fn run_proof(state: AppState, context: ProofContext, claim: RunHandle) {
    let mutation = &state.review_workspaces.mutation;
    for id in context.copy_ids {
        mutation.mark_copy_in_use(id, true);
    }
    claim.log("Copying the checkout to run the claims' tests");
    // Dropping the copying kills its `cp`.
    let copies = tokio::select! {
        copies = caught(make_copies(&state, &context)) => copies,
        () = context.cancel.cancelled() => Err("stopped".into()),
    };
    claim.finish();
    let proved = match &copies {
        Ok([head, base]) => caught(prove(&state, &context, head, base)).await,
        Err(e) => Err(e.clone()),
    };
    // Stopping can break whatever was under way, which says nothing about a claim.
    let proved = match proved {
        Err(_) if context.cancel.is_cancelled() => {
            Ok(context.targets.iter().map(ProofResult::not_run).collect())
        }
        proved => proved,
    };
    let (status, results, error) = match proved {
        Ok(results) if results.iter().any(|r| r.outcome == ProofOutcome::NotRun) => {
            ("cancelled", Some(json!(results)), None)
        }
        Ok(results) => ("succeeded", Some(json!(results)), None),
        Err(e) => ("failed", None, Some(safe_message(&e))),
    };
    let saved = match state.db.pool() {
        Ok(db) => sqlx::query(
            "UPDATE claim_proofs SET status = $2, results = $3, error = $4, finished_at = now() \
             WHERE id = $1",
        )
        .bind(context.id)
        .bind(status)
        .bind(results)
        .bind(error)
        .execute(db)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    if let Err(e) = saved {
        tracing::error!("[claim-proof] could not save run {}: {e}", context.id);
    }
    mutation.registry.finish(&context.id.to_string());
    let root = state.workspaces.root();
    let copied = CopiedPr::from(&context.ready.pr);
    for id in context.copy_ids {
        let path = mutant_copy_path(root, &copied, id);
        if let Err(e) = remove_mutant_copy(root, context.workspace_id, &path).await {
            tracing::error!(
                "[claim-proof] could not remove a copy of {}: {e}",
                context.id
            );
        }
        mutation.mark_copy_in_use(id, false);
    }
}

/// How one side's commands went, by command and round.
#[derive(Default)]
struct Side {
    results: HashMap<String, BaselineResult>,
    /// What kept the rest from running.
    stopped: Option<String>,
}

impl Side {
    fn complete(&self, command: usize) -> bool {
        (0..ROUNDS).all(|round| self.results.contains_key(&command_id(command, round)))
    }

    fn runs(&self, command: usize, path: &str, on_base: bool) -> Vec<TestRun> {
        (0..ROUNDS)
            .map(
                |round| match self.results.get(&command_id(command, round)) {
                    Some(result) => read_run(result, path, on_base),
                    None => {
                        let why = self.stopped.as_deref();
                        TestRun::CouldntRun(why.unwrap_or("the run stopped before it").into())
                    }
                },
            )
            .collect()
    }
}

async fn prove(
    state: &AppState,
    context: &ProofContext,
    head_copy: &Path,
    base_copy: &Path,
) -> Result<Vec<ProofResult>, String> {
    let ready = &context.ready;
    let files = changed_files(
        state,
        &ready.runners,
        &ready.clone_path,
        &ready.merge_base_sha,
        &ready.head_sha,
    )
    .await
    .map_err(|e| safe_message(&e))?;
    let edits = base_edits(
        &ready.runners,
        &ready.clone_path,
        &ready.merge_base_sha,
        &files,
    )
    .await?;
    // The PR's own tests are on both sides, so a PR of only tests has no other side.
    let only_tests = edits.is_empty();
    let built = built_packages(&ready.runners, head_copy, &edits).await;
    let folder = base_copy.to_path_buf();
    tokio::task::spawn_blocking(move || apply_base_edits(&folder, &edits))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("the base couldn't be rebuilt: {e}"))?;

    // Claims often share a test, which then runs once for all of them.
    let mut commands: Vec<Vec<String>> = Vec::new();
    let targets: Vec<(&Target, Result<usize, String>)> = context
        .targets
        .iter()
        .map(|target| {
            let command = build_command(head_copy, &target.place, &target.test.name).map(|argv| {
                commands.iter().position(|c| *c == argv).unwrap_or_else(|| {
                    commands.push(argv);
                    commands.len() - 1
                })
            });
            (target, command)
        })
        .collect();
    let sandbox = sandbox_for(state).await.map_err(|e| e.to_string())?;
    let timeout_cap = test_timeout_cap(state).await?;
    let every: Vec<(usize, &Vec<String>)> = commands.iter().enumerate().collect();
    let cancel = &context.cancel;
    let on_head = run_side(
        state,
        head_copy,
        &every,
        timeout_cap,
        sandbox.clone(),
        cancel,
    )
    .await;
    if on_head.results.is_empty()
        && let Some(why) = &on_head.stopped
    {
        return Err(why.clone());
    }
    // The base only says something about a test that passes on the head.
    let compared: BTreeSet<usize> = targets
        .iter()
        .filter_map(|(target, command)| Some((target, *command.as_ref().ok()?)))
        .filter(|(target, command)| {
            !only_tests && passes(&on_head.runs(*command, &target.place.path, false))
        })
        .map(|(_, command)| command)
        .collect();
    let on_both: Vec<(usize, &Vec<String>)> =
        compared.iter().map(|i| (*i, &commands[*i])).collect();
    let on_base = run_side(state, base_copy, &on_both, timeout_cap, sandbox, cancel).await;

    Ok(targets
        .into_iter()
        .map(|(target, command)| {
            let command = match command {
                Ok(command) => command,
                Err(why) => {
                    return target.result(ProofOutcome::CouldntRun, format!("Not run: {why}."));
                }
            };
            // One round alone settles nothing, even one that failed.
            if context.cancel.is_cancelled()
                && !(on_head.complete(command)
                    && (!compared.contains(&command) || on_base.complete(command)))
            {
                return ProofResult::not_run(target);
            }
            let path = target.place.path.as_str();
            let head = on_head.runs(command, path, false);
            let base = on_base.runs(command, path, true);
            if passes(&head) && only_tests {
                return target.result(
                    ProofOutcome::CouldntRun,
                    "The PR changes only tests, so there is nothing to compare.".into(),
                );
            }
            // A test inside the package loads its source rather than its build.
            let stale = built.iter().find(|package| {
                let inside = path.strip_prefix(package.as_str());
                !inside.is_some_and(|rest| rest.starts_with('/'))
            });
            if passes(&head)
                && passes(&base)
                && let Some(package) = stale
            {
                return target.result(
                    ProofOutcome::CouldntRun,
                    format!("On the base, {package} still has the build made from this PR."),
                );
            }
            let (outcome, reason) = decide(&head, &base, target.test.keeps_behaviour);
            target.result(outcome, reason)
        })
        .collect())
}

fn command_id(test: usize, round: usize) -> String {
    format!("t{test}-{round}")
}

/// Runs each command in every round on one side.
async fn run_side(
    state: &AppState,
    copy: &Path,
    commands: &[(usize, &Vec<String>)],
    timeout_cap: Duration,
    sandbox: SandboxPaths,
    cancel: &CancellationToken,
) -> Side {
    if commands.is_empty() || cancel.is_cancelled() {
        return Side::default();
    }
    let planned = (0..ROUNDS)
        .flat_map(|round| {
            commands.iter().map(move |(i, argv)| PlannedTestCommand {
                id: command_id(*i, round),
                argv: argv.to_vec(),
                test_files: Vec::new(),
            })
        })
        .collect();
    let (results, stopped) = run_commands(
        state,
        copy,
        planned,
        AllowedCommands::TestRunners,
        timeout_cap,
        sandbox,
        cancel.clone(),
    )
    .await;
    Side {
        results: results.into_iter().map(|r| (r.id.clone(), r)).collect(),
        stopped: stopped.map(|e| safe_message(&e)),
    }
}

/// Fails the runs this instance left running when it last stopped. The mutant
/// copy sweep, which reads their status, then removes their copies.
pub async fn fail_interrupted_proofs(
    state: &AppState,
    booted_at: DateTime<Utc>,
) -> Result<usize, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    sqlx::query(
        "UPDATE claim_proofs SET status = 'failed', finished_at = now(), \
         error = 'interrupted: Yarvis stopped while this run was in progress' \
         WHERE status = 'running' AND instance = $1 AND started_at < $2",
    )
    .bind(&state.instance.name)
    .bind(booted_at)
    .execute(db)
    .await
    .map(|done| done.rows_affected() as usize)
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// The route
// ---------------------------------------------------------------------------

/// `…/prs/{pr_id}/claim-proofs`, for the review-workspace router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/{id}/prs/{pr_id}/claim-proofs", post(start_route))
        .route("/{id}/prs/{pr_id}/claim-proofs/cancel", post(cancel_route))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartBody {
    head_sha: String,
    claims_run_id: Uuid,
    #[serde(default)]
    confirm_run_tests: bool,
}

/// 202 with a new run's id, or 200 with the one already running for this PR.
async fn start_route(
    AxumState(state): AxumState<AppState>,
    UrlPath((id, pr_id)): UrlPath<(String, String)>,
    body: Bytes,
) -> ApiResult<Response> {
    let body: StartBody =
        serde_json::from_slice(&body).map_err(|e| ApiError::bad_request(e.to_string()))?;
    if !is_commit_sha(&body.head_sha) {
        return Err(ApiError::bad_request("headSha: not a commit id"));
    }
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let request = StartProof {
        head_sha: body.head_sha,
        claims_run_id: body.claims_run_id,
        confirm_run_tests: body.confirm_run_tests,
    };
    let started = start_claim_proof(&state, id, pr_id, request, review_deps(&state))
        .await
        .map_err(fail)?;
    let status = if started.existing {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    Ok((status, Json(started)).into_response())
}

/// Stops the running tests. A claim whose test has no result yet is left as not run.
async fn cancel_route(
    AxumState(state): AxumState<AppState>,
    UrlPath((id, pr_id)): UrlPath<(String, String)>,
) -> ApiResult<Response> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let db = state.db.pool()?;
    let pr = get_review_pr(db, id, pr_id).await.map_err(fail)?;
    let running = latest_proof(db, pr.id)
        .await
        .map_err(|e| fail(e.into()))?
        .filter(|row| row.status == "running");
    let refused = match running {
        None => "the claims' tests aren't running",
        Some(row) => {
            let registry = &state.review_workspaces.mutation.registry;
            if registry.cancel(&row.id.to_string()) {
                let body = json!({ "cancelling": true, "runId": row.id });
                return Ok((StatusCode::ACCEPTED, Json(body)).into_response());
            }
            "the claims' tests are running in another Yarvis instance"
        }
    };
    Err(fail(ReviewWorkspaceError::conflict(refused)))
}

#[cfg(test)]
#[path = "claim_proof_tests.rs"]
mod tests;
