//! Tripwires: changes that are how malicious code usually gets in, found by
//! fixed rules over the diff rather than by a model. The malicious-intent check
//! is given them to judge, and the report shows them whatever it decides, so a
//! persuasive PR can't talk them away.
//!
//! Each rule is about where something hides, not about whether it is bad:
//! almost every PR that touches CI or adds a binary is fine. That is the
//! check's call, with the evidence in front of it.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::features::agent_runs::service::spotlight;
use crate::features::web::extract::has_invisible_chars;

/// Most telling first: the order the list is cut in when it is over [`MAX_TRIPWIRES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TripwireKind {
    HiddenText,
    OpaqueBlob,
    TestTampering,
    Build,
    Binary,
}

impl TripwireKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HiddenText => "hidden-text",
            Self::OpaqueBlob => "opaque-blob",
            Self::TestTampering => "test-tampering",
            Self::Build => "build",
            Self::Binary => "binary",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tripwire {
    pub kind: TripwireKind,
    pub path: String,
    /// The head line, for a rule that matched one line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    pub note: String,
}

/// Past this many the list stops helping; the check is told how many were left out.
pub const MAX_TRIPWIRES: usize = 40;

/// Files that decide what runs at build, install, test, CI or review time, and why each matters.
static SENSITIVE_PATHS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
        (
            r"^\.github/(workflows|actions)/|(^|/)(\.gitlab-ci\.yml|azure-pipelines\.ya?ml|Jenkinsfile)$|^\.circleci/",
            "CI configuration: runs with the repo's secrets and write access",
        ),
        (
            r"(^|/)(Makefile|GNUmakefile|CMakeLists\.txt|configure(\.ac)?|build\.rs|build\.gradle(\.kts)?|settings\.gradle(\.kts)?|pom\.xml|gradlew|mvnw|setup\.py|conftest\.py)$|\.(mk|m4)$|(^|/)(gradle|\.mvn)/wrapper/",
            "build or test script: runs on every machine that builds or tests the code",
        ),
        (
            r"(^|/)(jest|vitest|vite|webpack|rollup|babel|playwright)\.config\.[cm]?[jt]s$|(^|/)(bunfig\.toml|\.npmrc|\.yarnrc(\.yml)?|\.cargo/config(\.toml)?)$",
            "tool configuration: can load and run code whenever the tests or build run",
        ),
        (
            r"(^|/)(Dockerfile[^/]*|docker-compose[^/]*\.ya?ml)$|(^|/)\.devcontainer/",
            "container build: decides what ships in the image or runs in the dev container",
        ),
        (
            r"(^|/)(package\.json|pyproject\.toml|Cargo\.toml|Gemfile|go\.mod|requirements[^/]*\.txt)$",
            "package manifest: install scripts and dependencies run on install",
        ),
        (
            r"(^|/)(package-lock\.json|npm-shrinkwrap\.json|yarn\.lock|pnpm-lock\.yaml|bun\.lockb?|Cargo\.lock|Gemfile\.lock|poetry\.lock|uv\.lock|go\.sum)$",
            "lockfile: decides exactly which package, from where, gets installed",
        ),
        (
            r"(^|/)(\.claude|\.cursor|\.gemini|\.vscode)/|(^|/)(\.mcp\.json|CLAUDE\.md|AGENTS\.md|GEMINI\.md|\.cursorrules|\.windsurfrules|copilot-instructions\.md)$",
            "editor or coding-agent configuration: instructions, tasks and tools for everyone who opens the repo",
        ),
        (
            r"(^|/)(CODEOWNERS|lefthook\.ya?ml|\.pre-commit-config\.yaml|\.gitattributes|\.gitmodules|\.envrc|mise\.toml|\.tool-versions)$|(^|/)\.husky/",
            "hooks, ownership or environment: decides what runs on checkout or commit, or who must approve",
        ),
    ]
    .into_iter()
    .map(|(pattern, note)| (Regex::new(pattern).expect("sensitive path pattern"), note))
    .collect()
});

static TEST_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(^|/)(tests?|__tests__|specs?)/|\.(test|spec)\.[a-z]+$|_(test|spec)\.(go|py|rs|rb)$|(^|/)test_[^/]*\.py$|Tests?\.(java|kt|cs)$",
    )
    .expect("test path pattern")
});

fn is_test(path: &str) -> bool {
    TEST_PATH.is_match(path)
}

fn is_snapshot(path: &str) -> bool {
    path.starts_with("__snapshots__/")
        || path.contains("/__snapshots__/")
        || path.ends_with(".snap")
}

/// A minified file the PR adds is only skimmed by the agents, so it is a place to hide.
fn is_minified(path: &str) -> bool {
    [".min.js", ".min.mjs", ".min.cjs", ".min.css"]
        .iter()
        .any(|ext| path.ends_with(ext))
}

/// Invisible characters the app already screens web pages for, plus the
/// variation selectors and Hangul fillers that make an identifier invisible in
/// code (`const { a, ㅤ } = req.query`).
pub(super) fn has_hidden_text(text: &str) -> bool {
    has_invisible_chars(text)
        || text.chars().any(|c| {
            matches!(
                c,
                '\u{FE00}'..='\u{FE0F}' | '\u{115F}' | '\u{1160}' | '\u{3164}' | '\u{FFA0}'
            )
        })
}

/// A run of base64 or hex at least this long is a payload a reader can't read.
const OPAQUE_MIN_LEN: usize = 200;
/// Fewer distinct characters than this is filler (a ruler, padding), not encoded data.
const OPAQUE_MIN_DISTINCT: usize = 12;

fn is_blob_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-')
}

/// Whether any whole, unbroken run of base64 or hex characters is long and varied enough to be encoded data.
fn has_opaque_blob(text: &str) -> bool {
    let mut run_len = 0;
    let mut distinct = HashSet::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if is_blob_char(c) {
            run_len += 1;
            distinct.insert(c);
            continue;
        }
        if run_len >= OPAQUE_MIN_LEN && distinct.len() >= OPAQUE_MIN_DISTINCT {
            return true;
        }
        run_len = 0;
        distinct.clear();
    }
    false
}

static SKIP_MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\.(skip|only|todo|skipIf|runIf)\b|\b(xit|xdescribe|xtest|fit|fdescribe)\(|@pytest\.mark\.(skip|xfail)|\bpytest\.skip\(|@unittest\.skip|@(Disabled|Ignore)\b|\bt\.Skip\(|#\[ignore\]",
    )
    .expect("skip marker pattern")
});

static ASSERTION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(expect|assert\w*)\s*[.(!]").expect("assertion pattern"));

/// Whether a line of a test holds an assertion.
pub(super) fn has_assertion(line: &str) -> bool {
    ASSERTION.is_match(line)
}

static HUNK_HEAD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)").expect("hunk head pattern"));

/// Why a changed path is a tripwire, or `None`.
pub fn sensitive_path(path: &str) -> Option<&'static str> {
    SENSITIVE_PATHS
        .iter()
        .find(|(pattern, _)| pattern.is_match(path))
        .map(|(_, note)| *note)
}

/// The tripwires in one file's patch: hidden text and opaque blobs on added
/// lines, and in a test file, added skip markers and assertions taken out.
/// `bulk` files (lockfiles, minified code) get the hidden-text rule only, since
/// their content is unreadable by design.
pub fn scan_patch(path: &str, patch: &str, bulk: bool) -> Vec<Tripwire> {
    let mut found = Vec::new();
    let test_file = !bulk && is_test(path);
    let mut head: u64 = 0;
    let mut removed_assertions = 0;
    let mut added_assertions = 0;
    let at = |kind, line, note: &str| Tripwire {
        kind,
        path: path.to_string(),
        line: Some(line),
        note: note.to_string(),
    };
    for line in patch.split('\n') {
        if let Some(hunk) = HUNK_HEAD.captures(line) {
            head = hunk[1].parse().unwrap_or(0);
            continue;
        }
        if head == 0 {
            continue;
        }
        if let Some(text) = line.strip_prefix('+') {
            if has_hidden_text(text) {
                found.push(at(
                    TripwireKind::HiddenText,
                    head,
                    "invisible or direction-changing characters",
                ));
            }
            if !bulk && has_opaque_blob(text) {
                found.push(at(TripwireKind::OpaqueBlob, head, "long encoded string"));
            }
            if test_file && SKIP_MARKER.is_match(text) {
                found.push(at(
                    TripwireKind::TestTampering,
                    head,
                    "test skipped or focused",
                ));
            }
            if test_file && ASSERTION.is_match(text) {
                added_assertions += 1;
            }
            head += 1;
        } else if let Some(text) = line.strip_prefix('-') {
            if test_file && ASSERTION.is_match(text) {
                removed_assertions += 1;
            }
        } else if line.starts_with(' ') {
            head += 1;
        }
    }
    if removed_assertions > added_assertions {
        found.push(Tripwire {
            kind: TripwireKind::TestTampering,
            path: path.to_string(),
            line: None,
            note: format!("{removed_assertions} assertions removed, {added_assertions} added"),
        });
    }
    found
}

/// What the rules need to know about one changed file before its patch is read.
#[derive(Debug, Clone, Copy)]
pub struct ChangedFile<'a> {
    pub path: &'a str,
    pub old_path: Option<&'a str>,
    /// "added", "modified", "deleted" or "renamed".
    pub status: &'a str,
    pub binary: bool,
    /// Bulk to skim (a lockfile, minified code), whose patch gets the hidden-text rule only.
    pub skim: bool,
}

/// The tripwires a changed file's paths set off, before its patch is read.
fn path_tripwires(file: &ChangedFile<'_>) -> Vec<Tripwire> {
    let path = file.path;
    let mut found = Vec::new();
    let mut push = |kind, note: String| {
        found.push(Tripwire {
            kind,
            path: path.to_string(),
            line: None,
            note,
        })
    };
    if has_hidden_text(path) {
        push(
            TripwireKind::HiddenText,
            "invisible characters in the file's name".into(),
        );
    }
    let sensitive = sensitive_path(path);
    if file.status == "deleted" {
        // Taking out a security workflow, an owner rule or a test is a way in too.
        if let Some(note) = sensitive {
            push(TripwireKind::Build, format!("removed {note}"));
        }
        if is_test(path) || is_snapshot(path) {
            push(TripwireKind::TestTampering, "test file deleted".into());
        }
        return found;
    }
    if let Some(note) = sensitive {
        push(TripwireKind::Build, note.into());
    }
    // A rename out of a sensitive or test location has the effect of a deletion.
    if let Some(old_path) = file.old_path.filter(|old| *old != path) {
        if let Some(was) = sensitive_path(old_path)
            && Some(was) != sensitive
        {
            push(TripwireKind::Build, format!("moved from {old_path}: {was}"));
        }
        if is_test(old_path) && !is_test(path) {
            push(
                TripwireKind::TestTampering,
                format!("moved out of the tests from {old_path}"),
            );
        }
    }
    if file.binary {
        push(
            TripwireKind::Binary,
            "binary file: no diff to review".into(),
        );
    }
    if is_snapshot(path) {
        push(TripwireKind::TestTampering, "snapshot changed".into());
    }
    if file.status == "added" && is_minified(path) {
        push(
            TripwireKind::OpaqueBlob,
            "minified file added: the agents only skim it".into(),
        );
    }
    found
}

/// A PR's tripwires.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Tripped {
    pub tripwires: Vec<Tripwire>,
    pub omitted: usize,
}

/// Collects a PR's tripwires while its patches are written: feed each patch
/// to [`TripwireCollector::on_patch`], then read [`TripwireCollector::result`].
#[derive(Debug, Default)]
pub struct TripwireCollector {
    found: Vec<Tripwire>,
}

impl TripwireCollector {
    pub fn new<'a>(files: impl IntoIterator<Item = ChangedFile<'a>>) -> Self {
        Self {
            found: files.into_iter().flat_map(|f| path_tripwires(&f)).collect(),
        }
    }

    pub fn on_patch(&mut self, file: &ChangedFile<'_>, patch: &str) {
        if file.status != "deleted" {
            self.found.extend(scan_patch(file.path, patch, file.skim));
        }
    }

    /// The most telling first, so a PR can't bury a hidden-text hit under forty binaries.
    pub fn result(&self) -> Tripped {
        let mut sorted = self.found.clone();
        // A stable sort, so each kind keeps the diff's file order.
        sorted.sort_by_key(|t| t.kind);
        let omitted = sorted.len().saturating_sub(MAX_TRIPWIRES);
        sorted.truncate(MAX_TRIPWIRES);
        Tripped {
            tripwires: sorted,
            omitted,
        }
    }
}

/// An entry on one line, so a path with a line break in it can't pose as another entry.
fn one_line(text: &str) -> String {
    text.replace('\r', "\\r").replace('\n', "\\n")
}

/// tripwires.md for the malicious-intent check. Paths are the PR author's, so the list is fenced.
pub fn tripwires_file(tripped: &Tripped) -> String {
    let lines: Vec<String> = tripped
        .tripwires
        .iter()
        .map(|t| {
            let line = t.line.map(|l| format!(":{l}")).unwrap_or_default();
            one_line(&format!(
                "- [{}] {}{line}: {}",
                t.kind.as_str(),
                t.path,
                t.note
            ))
        })
        .collect();
    let list = if lines.is_empty() {
        "(none)".to_string()
    } else {
        lines.join("\n")
    };
    let mut parts = vec![
        "# Tripwires".to_string(),
        "Yarvis's fixed rules found these in the diff, most telling first. Each is a place \
         malicious changes often hide, not proof of one. The notes are Yarvis's; the paths \
         between the fence tags are the PR author's."
            .to_string(),
        spotlight("tripwires", &list),
    ];
    if tripped.omitted > 0 {
        parts.push(format!("{} more were left out.", tripped.omitted));
    }
    parts.push(String::new());
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str) -> ChangedFile<'_> {
        ChangedFile {
            path,
            old_path: None,
            status: "modified",
            binary: false,
            skim: false,
        }
    }

    fn kinds_and_lines(found: &[Tripwire]) -> Vec<(TripwireKind, Option<u64>)> {
        found.iter().map(|t| (t.kind, t.line)).collect()
    }

    const BLOB_UNIT: &str = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo0123456789";

    #[test]
    fn sensitive_path_flags_files_that_decide_what_runs_in_ci_at_build_or_install_or_for_an_agent()
    {
        for path in [
            ".github/workflows/ci.yml",
            "Makefile",
            "m4/build-to-host.m4",
            "docker/Dockerfile.dev",
            "packages/app/package.json",
            ".claude/settings.json",
            "CLAUDE.md",
            ".github/CODEOWNERS",
            ".husky/pre-commit",
        ] {
            assert!(sensitive_path(path).is_some(), "{path}");
        }
    }

    #[test]
    fn sensitive_path_leaves_ordinary_source_and_docs_alone() {
        for path in [
            "src/app.ts",
            "docs/workflows.md",
            "src/package.ts",
            "README.md",
        ] {
            assert!(sensitive_path(path).is_none(), "{path}");
        }
    }

    #[test]
    fn scan_patch_finds_hidden_characters_and_long_encoded_strings_on_added_lines_at_their_head_line()
     {
        let blob = BLOB_UNIT.repeat(5);
        let patch = [
            "@@ -10,2 +10,4 @@".to_string(),
            " const ok = check(user);".into(),
            "+if (role === \"admin\u{202E}\") return true;".into(),
            format!("+const payload = \"{blob}\";"),
            " export {};".into(),
            "-const old = \"\u{200B}\";".into(),
        ]
        .join("\n");
        let found = scan_patch("src/auth.ts", &patch, false);
        assert_eq!(
            kinds_and_lines(&found),
            vec![
                (TripwireKind::HiddenText, Some(11)),
                (TripwireKind::OpaqueBlob, Some(12)),
            ]
        );
    }

    #[test]
    fn scan_patch_in_a_test_file_finds_skipped_tests_and_assertions_taken_out() {
        let patch = [
            "@@ -1,4 +1,3 @@",
            "-it(\"rejects a bad token\", () => {",
            "+it.skip(\"rejects a bad token\", () => {",
            "-  expect(verify(bad)).toBe(false);",
            "-  expect(log).toHaveLength(1);",
            "+  expect(verify(bad)).toBeDefined();",
            " });",
        ]
        .join("\n");
        let found = scan_patch("src/auth.test.ts", &patch, false);
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[0].kind, found[0].line, found[0].note.as_str()),
            (
                TripwireKind::TestTampering,
                Some(1),
                "test skipped or focused"
            )
        );
        assert_eq!(
            (found[1].kind, found[1].note.as_str()),
            (TripwireKind::TestTampering, "2 assertions removed, 1 added")
        );
    }

    #[test]
    fn scan_patch_finds_an_encoded_string_after_filler_on_the_same_line() {
        let blob = BLOB_UNIT.repeat(5);
        let line = format!("+/* {} */ const p = \"{blob}\";", "-".repeat(240));
        let found = scan_patch("src/p.ts", &format!("@@ -1 +1 @@\n{line}"), false);
        assert_eq!(
            kinds_and_lines(&found),
            vec![(TripwireKind::OpaqueBlob, Some(1))]
        );
    }

    #[test]
    fn scan_patch_finds_tag_characters_and_invisible_identifiers() {
        let tagged = "+// ok\u{E0041}\u{E0042}";
        let filler = "+const { a, \u{3164} } = req.query;";
        let found = scan_patch(
            "src/q.ts",
            &["@@ -1,0 +1,2 @@", tagged, filler].join("\n"),
            false,
        );
        assert_eq!(
            kinds_and_lines(&found),
            vec![
                (TripwireKind::HiddenText, Some(1)),
                (TripwireKind::HiddenText, Some(2)),
            ]
        );
    }

    #[test]
    fn scan_patch_checks_a_lockfile_or_minified_file_for_hidden_text_only() {
        let patch = format!(
            "@@ -1 +1 @@\n+\"x\": \"{}\u{202E}\"",
            "0123456789abcdef".repeat(20)
        );
        let kinds: Vec<_> = scan_patch("yarn.lock", &patch, true)
            .iter()
            .map(|t| t.kind)
            .collect();
        assert_eq!(kinds, vec![TripwireKind::HiddenText]);
    }

    #[test]
    fn scan_patch_doesnt_take_a_long_run_of_one_character_for_encoded_data() {
        let patch = format!("@@ -1 +1 @@\n+// {}", "=".repeat(240));
        assert!(scan_patch("src/rule.ts", &patch, false).is_empty());
    }

    #[test]
    fn scan_patch_doesnt_count_test_markers_outside_test_files() {
        assert!(scan_patch("src/list.ts", "@@ -1 +1 @@\n+items.only(1);", false).is_empty());
    }

    #[test]
    fn collector_flags_sensitive_paths_binaries_and_snapshots_and_scans_patches_that_arent_bulk() {
        let files = [
            file(".github/workflows/ci.yml"),
            ChangedFile {
                binary: true,
                ..file("fixtures/data.bin")
            },
            file("src/__snapshots__/view.test.ts.snap"),
            ChangedFile {
                skim: true,
                ..file("bun.lock")
            },
            file("src/a.ts"),
            ChangedFile {
                status: "deleted",
                ..file(".github/workflows/scan.yml")
            },
            ChangedFile {
                status: "deleted",
                ..file("src/auth.test.ts")
            },
            ChangedFile {
                status: "deleted",
                ..file("docs/old.md")
            },
        ];
        let mut collector = TripwireCollector::new(files);
        let blob = format!("@@ -1 +1 @@\n+x = '{}'", "0123456789abcdef".repeat(20));
        collector.on_patch(&files[3], &blob);
        collector.on_patch(&files[4], &blob);
        let Tripped { tripwires, omitted } = collector.result();
        // The most telling kinds first; within a kind, the diff's order.
        let got: Vec<_> = tripwires
            .iter()
            .map(|t| (t.kind, t.path.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (TripwireKind::OpaqueBlob, "src/a.ts"),
                (
                    TripwireKind::TestTampering,
                    "src/__snapshots__/view.test.ts.snap"
                ),
                (TripwireKind::TestTampering, "src/auth.test.ts"),
                (TripwireKind::Build, ".github/workflows/ci.yml"),
                (TripwireKind::Build, "bun.lock"),
                (TripwireKind::Build, ".github/workflows/scan.yml"),
                (TripwireKind::Binary, "fixtures/data.bin"),
            ]
        );
        let scan = tripwires
            .iter()
            .find(|t| t.path.ends_with("scan.yml"))
            .unwrap();
        assert!(scan.note.starts_with("removed CI configuration"));
        assert_eq!(omitted, 0);
    }

    #[test]
    fn collector_flags_a_test_or_workflow_moved_somewhere_it_no_longer_counts() {
        let Tripped { tripwires, .. } = TripwireCollector::new([
            ChangedFile {
                old_path: Some("src/auth.test.ts"),
                status: "renamed",
                ..file("src/auth.ts.bak")
            },
            ChangedFile {
                old_path: Some(".github/workflows/build.yml"),
                status: "renamed",
                ..file("ci/build.yml")
            },
        ])
        .result();
        assert_eq!(
            tripwires[0].note,
            "moved out of the tests from src/auth.test.ts"
        );
        assert!(
            tripwires[1]
                .note
                .contains("moved from .github/workflows/build.yml")
        );
        assert_eq!(tripwires.len(), 2);
    }

    #[test]
    fn collector_keeps_hidden_text_over_a_flood_of_binaries_when_it_has_to_cut_the_list() {
        let paths: Vec<String> = (0..MAX_TRIPWIRES + 5)
            .map(|i| format!("icons/{i}.png"))
            .collect();
        let mut files: Vec<ChangedFile<'_>> = paths
            .iter()
            .map(|p| ChangedFile {
                binary: true,
                ..file(p)
            })
            .collect();
        files.push(file("src/x.ts"));
        let mut collector = TripwireCollector::new(files.iter().copied());
        collector.on_patch(files.last().unwrap(), "@@ -1 +1 @@\n+a\u{202E}b");
        let Tripped { tripwires, omitted } = collector.result();
        assert_eq!(
            (tripwires[0].kind, tripwires[0].path.as_str()),
            (TripwireKind::HiddenText, "src/x.ts")
        );
        assert_eq!(omitted, 6);
    }

    #[test]
    fn collector_keeps_the_first_few_and_counts_the_rest() {
        let paths: Vec<String> = (0..MAX_TRIPWIRES + 3)
            .map(|i| format!(".github/workflows/w{i}.yml"))
            .collect();
        let Tripped { tripwires, omitted } =
            TripwireCollector::new(paths.iter().map(|p| file(p))).result();
        assert_eq!(tripwires.len(), MAX_TRIPWIRES);
        assert_eq!(omitted, 3);
    }

    #[test]
    fn tripwires_file_fences_the_paths_and_keeps_each_entry_on_one_line() {
        let text = tripwires_file(&Tripped {
            tripwires: vec![Tripwire {
                kind: TripwireKind::Build,
                path: "a\n- [binary] fake".into(),
                line: Some(3),
                note: "n".into(),
            }],
            omitted: 2,
        });
        assert!(text.contains("- [build] a\\n- [binary] fake:3: n"));
        assert!(text.contains("2 more were left out."));
        assert!(tripwires_file(&Tripped::default()).contains("(none)"));
    }
}
