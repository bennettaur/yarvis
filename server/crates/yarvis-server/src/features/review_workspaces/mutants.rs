//! The mutants a planning run proposes, and the server's own checks and edits
//! that apply them. The planner only ever proposes: an edit reaches the copy
//! once it is shown to touch one changed source file, inside the lines the PR
//! changed, at the place the planner named, and nothing else.
//!
//! The server writes these files unsandboxed, after the PR's tests have had
//! the run of the copy, so every write is made as if the file might have been
//! swapped for a link: the path must have no symlink anywhere in it, the file
//! must be the one recorded (same device and inode, one link), checked on the
//! open descriptor the content is then written through, and nothing is ever
//! created or unlinked by path. Anything unexpected fails closed.

use std::collections::{HashMap, HashSet};
use std::fs::{File, FileTimes, OpenOptions};
use std::future::Future;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::{Regex, RegexBuilder};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::git::assert_safe_repo_path;
use crate::features::workspaces::files::MAX_FILE_BYTES;

pub const MAX_PLANNED_MUTANTS: usize = 40;
const MAX_TEST_COMMANDS: usize = 10;
const MAX_POSITIVE_CONTROLS: usize = 10;

/// Positive controls are reported under ids with this prefix, so mutants may not use it.
pub const CONTROL_ID_PREFIX: &str = "control-";

/// How far from the named line, or from the PR's changed lines, an edit may start.
const LINE_SLACK: u64 = 3;

/// A test command a plan names: one per group of test files; each runs once
/// unmodified as a baseline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlannedTestCommand {
    #[schemars(regex(pattern = r"^[A-Za-z0-9_-]{1,40}$"))]
    pub id: String,
    #[schemars(length(min = 1, max = 40))]
    pub argv: Vec<String>,
    #[schemars(length(max = 50))]
    pub test_files: Vec<String>,
}

/// One edit to one changed source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlannedEdit {
    #[schemars(length(min = 1, max = 500))]
    pub path: String,
    #[schemars(range(min = 1))]
    pub line: u64,
    /// Text that occurs exactly once within a few lines of `line`.
    #[schemars(length(min = 1, max = 2000))]
    pub old_text: String,
    #[schemars(length(max = 2000))]
    pub new_text: String,
    /// What the change does, in a few words: "loosen the discount threshold".
    #[schemars(length(max = 300))]
    pub description: String,
    pub test_command_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PlannedMutant {
    #[schemars(regex(pattern = r"^[A-Za-z0-9_-]{1,40}$"))]
    pub id: String,
    #[serde(flatten)]
    pub edit: PlannedEdit,
    /// The specific test and assertion expected to catch it.
    #[schemars(length(max = 1000))]
    pub rationale: String,
    #[schemars(length(max = 20))]
    pub test_files: Vec<String>,
    /// Rare: behaves the same as the original for every input. Skipped, not scored.
    pub likely_equivalent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MutationPlan {
    #[schemars(length(max = 10))]
    pub test_commands: Vec<PlannedTestCommand>,
    /// One blatant mutant per test command, which its tests must kill: proof
    /// that they run the copy's code. A command whose control survives scores
    /// nothing.
    #[schemars(length(max = 10))]
    pub positive_controls: Vec<PlannedEdit>,
    #[schemars(length(max = 40))]
    pub mutants: Vec<PlannedMutant>,
    #[schemars(length(max = 2000))]
    pub notes: String,
}

static ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,40}$").expect("valid pattern"));

/// Lengths as JavaScript counts them (UTF-16 code units).
fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn check_len(what: &str, s: &str, min: usize, max: usize) -> Result<(), String> {
    let len = utf16_len(s);
    if len < min || len > max {
        return Err(format!("{what} must be {min} to {max} characters"));
    }
    Ok(())
}

fn check_id(what: &str, id: &str) -> Result<(), String> {
    if ID.is_match(id) {
        Ok(())
    } else {
        Err(format!("{what} {id:?} is not a valid id"))
    }
}

fn check_edit(edit: &PlannedEdit) -> Result<(), String> {
    check_len("path", &edit.path, 1, 500)?;
    if edit.line == 0 {
        return Err("line must be positive".into());
    }
    check_len("oldText", &edit.old_text, 1, 2_000)?;
    check_len("newText", &edit.new_text, 0, 2_000)?;
    check_len("description", &edit.description, 0, 300)?;
    if let Some(id) = &edit.test_command_id {
        check_id("testCommandId", id)?;
    }
    Ok(())
}

fn duplicates<'a>(ids: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut seen = HashSet::new();
    ids.filter(|id| !seen.insert(*id)).collect()
}

impl MutationPlan {
    /// The bounds and rules the plan's schema can't say: lengths, ids, and no
    /// duplicate or reserved id.
    pub fn check(&self) -> Result<(), String> {
        if self.test_commands.len() > MAX_TEST_COMMANDS {
            return Err(format!("at most {MAX_TEST_COMMANDS} test commands"));
        }
        if self.positive_controls.len() > MAX_POSITIVE_CONTROLS {
            return Err(format!("at most {MAX_POSITIVE_CONTROLS} positive controls"));
        }
        if self.mutants.len() > MAX_PLANNED_MUTANTS {
            return Err(format!("at most {MAX_PLANNED_MUTANTS} mutants"));
        }
        check_len("notes", &self.notes, 0, 2_000)?;
        for command in &self.test_commands {
            check_id("test command id", &command.id)?;
            if command.argv.is_empty() || command.argv.len() > 40 {
                return Err("a test command's argv must hold 1 to 40 entries".into());
            }
            for arg in &command.argv {
                check_len("an argument", arg, 1, 300)?;
            }
            if command.test_files.len() > 50 {
                return Err("a test command lists at most 50 test files".into());
            }
            for path in &command.test_files {
                check_len("a test file", path, 1, 500)?;
            }
        }
        for control in &self.positive_controls {
            check_edit(control)?;
        }
        for mutant in &self.mutants {
            check_id("mutant id", &mutant.id)?;
            check_edit(&mutant.edit)?;
            check_len("rationale", &mutant.rationale, 0, 1_000)?;
            if mutant.test_files.len() > 20 {
                return Err("a mutant lists at most 20 test files".into());
            }
            for path in &mutant.test_files {
                check_len("a test file", path, 1, 500)?;
            }
        }
        let mut problems = Vec::new();
        for dup in duplicates(self.test_commands.iter().map(|c| c.id.as_str())) {
            problems.push(format!("test command id {dup} is used twice"));
        }
        for dup in duplicates(self.mutants.iter().map(|m| m.id.as_str())) {
            problems.push(format!("mutant id {dup} is used twice"));
        }
        for mutant in &self.mutants {
            if mutant.id.starts_with(CONTROL_ID_PREFIX) {
                problems.push(format!("mutant id {} is reserved", mutant.id));
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("; "))
        }
    }
}

/// Parses and checks a planning run's answer; what is kept is the plan
/// serialized again, so fields it doesn't know are dropped.
pub fn parse_plan(value: Value) -> Result<Value, String> {
    let plan: MutationPlan = serde_json::from_value(value).map_err(|e| e.to_string())?;
    plan.check()?;
    serde_json::to_value(plan).map_err(|e| e.to_string())
}

fn patterns(list: &[&str]) -> Vec<Regex> {
    list.iter()
        .map(|p| {
            RegexBuilder::new(p)
                .case_insensitive(true)
                .build()
                .expect("valid pattern")
        })
        .collect()
}

/// Tests, and the fixtures and setup they load.
static TEST_FILES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"(^|/)(tests?|__tests__|__mocks__|specs?|testdata|fixtures?)/",
        r"\.(test|spec)\.[^/]+$",
        r"_test\.(go|py|rb|exs?)$",
        r"_spec\.rb$",
        r"(^|/)test_[^/]+\.py$",
        r"(^|/)conftest\.py$",
        // Test setup that every test loads.
        r"(^|/)(jest|vitest|karma|mocha)\.setup\.[^/]+$",
        r"(^|/)setup-?tests?\.[^/]+$",
        r"(^|/)test-?setup\.[^/]+$",
    ])
});

/// Configuration, docs and generated code: never mutated.
static NOT_MUTABLE: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    patterns(&[
        r"(^|/)package(-lock)?\.json$",
        r"(^|/)(yarn\.lock|pnpm-lock\.yaml|bun\.lockb?|Cargo\.(toml|lock)|go\.(mod|sum)|Gemfile(\.lock)?|poetry\.lock|uv\.lock|mix\.(exs|lock))$",
        r"(^|/)(pyproject\.toml|setup\.(py|cfg)|tox\.ini|pytest\.ini|Makefile|Dockerfile)$",
        r"(^|/)tsconfig[^/]*\.json$",
        r"(^|/)[^/]+\.config\.[cm]?[jt]s$",
        // Dotfiles (.babelrc, .env, .eslintrc …) and anything under a dot folder.
        r"(^|/)\.[^/]+$",
        r"(^|/)\.[^/]+/",
        r"\.(json|ya?ml|toml|ini|lock|csproj|sln)$",
        // Code that runs at import or build time rather than being tested.
        r"(^|/)__init__\.py$",
        r"(^|/)build\.rs$",
        r"\.d\.[cm]?ts$",
        // Docs, generated output and third-party code: no test of the PR's covers them.
        r"\.(md|mdx|rst|txt|adoc)$",
        r"(^|/)(vendor|node_modules|third_party|dist|build)/",
        r"\.(generated|gen)\.[^/]+$",
        r"\.pb\.go$",
        r"_pb2(_grpc)?\.py$",
        r"\.min\.[cm]?js$",
    ])
});

/// Test files, configuration, docs and generated code are never mutated.
pub fn is_test_or_config_path(path: &str) -> bool {
    is_test_path(path) || NOT_MUTABLE.iter().any(|re| re.is_match(path))
}

/// Whether `path` is a test, or a fixture or setup file for tests.
pub fn is_test_path(path: &str) -> bool {
    TEST_FILES.iter().any(|re| re.is_match(path))
}

/// A file's first and last changed line, on the head side.
pub type LineRange = (u64, u64);

/// Who a file is, as the server last left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    dev: u64,
    ino: u64,
}

#[derive(Debug, Clone)]
pub struct ValidEdit {
    /// The file inside the copy; no symlink anywhere on the way.
    pub file: PathBuf,
    pub original: Vec<u8>,
    pub mutated: Vec<u8>,
    pub mode: u32,
    /// The file as prepared; every later read and write must find the same one.
    identity: FileIdentity,
    /// The last mtime written, in seconds, so each write moves it on.
    mtime: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("could not restore {file} after a mutant ({why}); stopping")]
pub struct RevertError {
    pub file: String,
    pub why: String,
}

impl RevertError {
    fn new(file: &Path, why: impl Into<String>) -> Self {
        Self {
            file: file.display().to_string(),
            why: why.into(),
        }
    }
}

/// Opens the file and checks the descriptor is the recorded file: a regular
/// file with one link, the same device and inode. The check is on the
/// descriptor, not the path, so a swapped file, a hard link or a parent folder
/// replaced by a link (which `open` would follow) all fail here rather than
/// redirect a read or write. `O_NOFOLLOW` refuses a symlink at the leaf;
/// nothing is ever created, so a swap can't make the server create a file
/// somewhere else.
fn open_same_file(file: &Path, identity: FileIdentity, write: bool) -> Result<File, RevertError> {
    let opened = OpenOptions::new()
        .read(!write)
        .write(write)
        .custom_flags(libc::O_NOFOLLOW)
        .open(file);
    let handle = match opened {
        Ok(handle) => handle,
        Err(e) => {
            let why = match e.raw_os_error() {
                Some(libc::ELOOP) => "it was replaced by a link".to_string(),
                Some(libc::ENOENT) => "it was removed".to_string(),
                _ => format!("it can't be opened ({e})"),
            };
            return Err(RevertError::new(file, why));
        }
    };
    let stat = handle
        .metadata()
        .map_err(|e| RevertError::new(file, format!("it can't be read ({e})")))?;
    if !stat.is_file() {
        return Err(RevertError::new(file, "it was replaced by something else"));
    }
    if stat.nlink() != 1 {
        return Err(RevertError::new(file, "it was hard-linked"));
    }
    if stat.dev() != identity.dev || stat.ino() != identity.ino {
        return Err(RevertError::new(file, "it was replaced"));
    }
    Ok(handle)
}

fn read_same_file(file: &Path, identity: FileIdentity) -> Result<Vec<u8>, RevertError> {
    let mut handle = open_same_file(file, identity, false)?;
    let mut bytes = Vec::new();
    handle
        .read_to_end(&mut bytes)
        .map_err(|e| RevertError::new(file, format!("it can't be read ({e})")))?;
    Ok(bytes)
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Rewrites the file's content in place, through a descriptor checked to be
/// the recorded file. Its mtime always moves forward, so a test runner's cache
/// keyed on mtime and size can't mistake the mutant for the original or the
/// reverse.
fn rewrite_file(edit: &mut ValidEdit, mutated: bool) -> Result<(), RevertError> {
    let mut handle = open_same_file(&edit.file, edit.identity, true)?;
    let bytes = if mutated {
        &edit.mutated
    } else {
        &edit.original
    };
    let failed =
        |e: std::io::Error| RevertError::new(&edit.file, format!("it can't be written ({e})"));
    handle.set_len(0).map_err(failed)?;
    handle.write_all(bytes).map_err(failed)?;
    let mtime = now_secs().max(edit.mtime + 1);
    let when = UNIX_EPOCH + Duration::from_secs(mtime.max(0) as u64);
    handle
        .set_times(FileTimes::new().set_accessed(when).set_modified(when))
        .map_err(failed)?;
    edit.mtime = mtime;
    Ok(())
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Where an edit may land: the copy, and what the PR changed.
pub struct EditContext<'a> {
    pub copy_root: &'a Path,
    pub changed_paths: &'a HashSet<String>,
    /// The head-side lines each file changed; a file with none listed isn't range-checked.
    pub changed_ranges: Option<&'a HashMap<String, Vec<LineRange>>>,
}

fn line_at(text: &str, index: usize) -> u64 {
    1 + text.as_bytes()[..index]
        .iter()
        .filter(|&&b| b == b'\n')
        .count() as u64
}

/// Checks a proposed edit against the copy and the PR, and builds the mutated
/// file. Errs with why it was refused when it doesn't hold up.
pub fn prepare_edit(edit: &PlannedEdit, context: &EditContext<'_>) -> Result<ValidEdit, String> {
    assert_safe_repo_path(&edit.path).map_err(|e| e.to_string())?;
    if !context.changed_paths.contains(&edit.path) {
        return Err(format!(
            "{} is not a file this pull request changes",
            edit.path
        ));
    }
    if is_test_or_config_path(&edit.path) {
        return Err(format!(
            "{} is a test, configuration, documentation or generated file",
            edit.path
        ));
    }
    if edit.old_text == edit.new_text {
        return Err("the edit changes nothing".into());
    }
    if let Some(ranges) = context.changed_ranges.and_then(|r| r.get(&edit.path))
        && !ranges.is_empty()
        && !ranges
            .iter()
            .any(|&(start, end)| edit.line + LINE_SLACK >= start && edit.line <= end + LINE_SLACK)
    {
        return Err(format!(
            "line {} is outside the lines this pull request changed",
            edit.line
        ));
    }

    let missing = || format!("{} does not exist in the copy", edit.path);
    let root = std::fs::canonicalize(context.copy_root).map_err(|_| missing())?;
    let file = root.join(&edit.path);
    // Equal only when no part of the path is a symlink.
    match std::fs::canonicalize(&file) {
        Ok(real) if real == file => {}
        Ok(_) => return Err(format!("{} goes through a link", edit.path)),
        Err(_) => return Err(missing()),
    }
    let stat = std::fs::symlink_metadata(&file).map_err(|_| missing())?;
    if !stat.is_file() {
        return Err(format!("{} is not a regular file", edit.path));
    }
    if stat.nlink() != 1 {
        return Err(format!("{} has other hard links", edit.path));
    }
    if stat.len() > MAX_FILE_BYTES {
        return Err(format!("{} is too large", edit.path));
    }
    let identity = FileIdentity {
        dev: stat.dev(),
        ino: stat.ino(),
    };

    let original = read_same_file(&file, identity).map_err(|e| e.to_string())?;
    let Ok(text) = std::str::from_utf8(&original) else {
        return Err(format!("{} is not UTF-8", edit.path));
    };
    let mut near = Vec::new();
    let mut from = 0;
    while let Some(found) = text[from..].find(&edit.old_text) {
        let at = from + found;
        if line_at(text, at).abs_diff(edit.line) <= LINE_SLACK {
            near.push(at);
        }
        // Overlapping matches count too: step one character, not the match.
        from = at + text[at..].chars().next().map_or(1, char::len_utf8);
    }
    if near.len() != 1 {
        return Err(if near.is_empty() {
            format!("the text to replace isn't near line {}", edit.line)
        } else {
            format!(
                "the text to replace occurs {} times near line {}",
                near.len(),
                edit.line
            )
        });
    }
    let at = near[0];
    let mutated = format!(
        "{}{}{}",
        &text[..at],
        edit.new_text,
        &text[at + edit.old_text.len()..]
    )
    .into_bytes();
    Ok(ValidEdit {
        file,
        original,
        mutated,
        mode: stat.mode() & 0o7777,
        identity,
        mtime: stat.mtime(),
    })
}

/// Applies an edit for the length of `run`, then puts the original bytes back
/// and checks them by hash, whether `run` succeeded or failed.
/// `before_revert` runs first, to make sure nothing the tests started is still
/// at work in the copy; when it fails the file is left as it is, since a
/// revert written under a running process can't be trusted. A file that can't
/// be restored exactly is a [`RevertError`]: every later result would be
/// measured against the wrong code.
pub async fn with_edit<T, E>(
    edit: &mut ValidEdit,
    run: impl Future<Output = Result<T, E>>,
    before_revert: impl Future<Output = Result<(), E>>,
) -> Result<T, E>
where
    E: From<RevertError>,
{
    let expected = sha256(&edit.original);
    if sha256(&read_same_file(&edit.file, edit.identity)?) != expected {
        return Err(
            RevertError::new(&edit.file, "it changed before the mutant was applied").into(),
        );
    }
    rewrite_file(edit, true)?;
    let result = run.await;
    before_revert.await?;
    rewrite_file(edit, false)?;
    if sha256(&read_same_file(&edit.file, edit.identity)?) != expected {
        return Err(
            RevertError::new(&edit.file, "its content didn't match after restoring").into(),
        );
    }
    result
}

#[cfg(test)]
#[path = "mutants_tests.rs"]
mod tests;
