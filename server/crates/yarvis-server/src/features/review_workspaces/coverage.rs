//! Which changed files a review run actually examined, from the Read calls it
//! made: the server's own count, so a report never reads as covering files its
//! agents didn't open.
//!
//! A file counts as examined when at least one agent read every line of its
//! patch, in one Read or in pages. Reading the file itself in the checkout
//! counts too, but only for a change that removes nothing (a removed line isn't
//! in the head file), and only when the reads cover every head line the patch
//! adds or keeps. What can't be shown to have been seen counts for nothing:
//!  - a read that failed (a file too big for one Read, say), or whose `offset`
//!    or `limit` wasn't a number;
//!  - a path with a `..` segment, and anything whose real path isn't the
//!    patch's or the head file's (both sides are resolved through symlinks);
//!  - a patch with lines longer than a Read shows, however much of it was read.
//!
//! Bulk ([`PatchIndexEntry::skim`]) is "skimmed" once its first [`SKIM_LINES`]
//! lines were read. A file with no line changes, or a binary file the PR
//! deletes, has nothing to read and counts as examined; a binary file the PR
//! adds or changes counts once it was opened; and a patch cut off for its size
//! never counts, unless it is a pure addition whose head file was read.
//!
//! For a verification run it also says, per check, which patches the check
//! itself didn't read, which the overall count hides when another check read
//! them. A check's agents are handed every patch between them to read whole
//! (bulk aside), so any file it skipped is a gap, whatever kind of file it is.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use yarvis_agent_cli::stream_json::FileRead;

use crate::features::agent_runs::service::RunActivity;
use crate::features::review_workspaces::patch_files::{
    GroupItem, NO_LINE_CHANGES, PATCH_LIMITS, PatchIndexEntry, SKIM_LINES, size_text,
};

/// Lines a Read returns when it gives no `limit`: Claude Code's default.
pub const READ_DEFAULT_LIMIT: i64 = 2000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkimmedFile {
    pub path: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotExamined {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaneGap {
    pub check: String,
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Coverage {
    /// Files at least one agent read in full.
    pub examined: usize,
    pub total: usize,
    /// Bulk whose first page was read, which is all it is owed.
    pub skimmed: Vec<SkimmedFile>,
    /// In the index's order.
    pub not_examined: Vec<NotExamined>,
    /// Per check: patches it didn't read, though another check did.
    pub lane_gaps: Vec<LaneGap>,
}

/// Coverage as a run stores it: counted, or `{ "unknown": true }` when
/// counting failed and the answer was kept without it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StoredCoverage {
    Counted(Coverage),
    Unknown { unknown: bool },
}

/// Bytes of patch one agent (or the main thread) read, re-reads included: how
/// close it came to compacting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadVolume {
    pub subagent_id: Option<String>,
    pub name: String,
    pub bytes: u64,
}

/// The verification checks that read every patch, by their subagent type, in
/// the order their gaps are listed.
pub const LANE_CHECKS: [(&str, &str); 13] = [
    ("yarvis-review:risk-reviewer", "Risk"),
    ("yarvis-review:intent-reviewer", "Malicious intent"),
    ("yarvis-review:security-reviewer", "Security"),
    ("yarvis-review:rollout-reviewer", "Rollout"),
    (
        "yarvis-review:external-services-reviewer",
        "External services",
    ),
    ("yarvis-review:test-reviewer", "Test quality"),
    ("yarvis-review:complexity-reviewer", "Complexity"),
    ("yarvis-review:performance-reviewer", "Performance"),
    ("yarvis-review:comment-reviewer", "Comment quality"),
    ("yarvis-review:observability-reviewer", "Observability"),
    ("yarvis-review:quality-reviewer", "Code quality"),
    ("yarvis-review:bug-hunter", "Bugs"),
    ("yarvis-review:improvement-reviewer", "Improvements"),
];

/// A path's canonical form: resolved against `cwd`, through symlinks when it
/// exists, else with macOS's `/private` temp prefix taken off. `None` for a
/// path with a `..` segment, which never counts.
fn canonical(path: &str, cwd: &str) -> Option<String> {
    if path.split(['/', '\\']).any(|s| s == "..") {
        return None;
    }
    let joined = Path::new(cwd).join(path);
    // `path.resolve`: drop `.` segments and doubled slashes.
    let absolute: PathBuf = joined
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();
    if let Ok(real) = std::fs::canonicalize(&absolute) {
        return Some(real.to_string_lossy().into_owned());
    }
    let absolute = absolute.to_string_lossy().into_owned();
    for temp in ["/private/var/", "/private/tmp/"] {
        if absolute.starts_with(temp) {
            return Some(absolute["/private".len()..].to_string());
        }
    }
    Some(absolute)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    start: i64,
    end: i64,
}

#[derive(Default)]
struct ReadMap {
    /// Merged line ranges read, per canonical path.
    ranges: HashMap<String, Vec<Range>>,
    /// Canonical paths a read of failed.
    failed: HashSet<String>,
}

fn read_map<'a>(reads: impl IntoIterator<Item = &'a FileRead>, cwd: &str) -> ReadMap {
    let mut map = ReadMap::default();
    for read in reads {
        let Some(key) = canonical(&read.path, cwd) else {
            continue;
        };
        if read.malformed {
            continue;
        }
        if read.failed {
            map.failed.insert(key);
            continue;
        }
        let start = read.offset.unwrap_or(1.0).floor().max(1.0) as i64;
        let limit = read.limit.map_or(READ_DEFAULT_LIMIT, |l| l.floor() as i64);
        if limit < 1 {
            continue;
        }
        map.ranges.entry(key).or_default().push(Range {
            start,
            end: start.saturating_add(limit - 1),
        });
    }
    for list in map.ranges.values_mut() {
        list.sort_by_key(|r| r.start);
        let mut merged: Vec<Range> = Vec::with_capacity(list.len());
        for r in list.iter() {
            match merged.last_mut() {
                Some(last) if r.start <= last.end + 1 => last.end = last.end.max(r.end),
                _ => merged.push(*r),
            }
        }
        *list = merged;
    }
    map
}

/// How many of lines `range.start..=range.end` the ranges cover.
fn covered_lines(ranges: Option<&Vec<Range>>, range: Range) -> i64 {
    ranges
        .into_iter()
        .flatten()
        .map(|r| {
            let start = r.start.max(range.start);
            let end = r.end.min(range.end);
            if end >= start { end - start + 1 } else { 0 }
        })
        .sum()
}

fn covers(ranges: Option<&Vec<Range>>, range: Range) -> bool {
    covered_lines(ranges, range) == range.end - range.start + 1
}

/// The parts of `range` the merged `ranges` leave out, in order.
fn uncovered(ranges: Option<&Vec<Range>>, range: Range) -> Vec<Range> {
    let mut left = Vec::new();
    let mut start = range.start;
    for r in ranges.into_iter().flatten() {
        if r.start > range.end {
            break;
        }
        if r.start > start {
            let end = r.start - 1;
            left.push(Range { start, end });
        }
        start = start.max(r.end + 1);
    }
    if start <= range.end {
        let end = range.end;
        left.push(Range { start, end });
    }
    left
}

enum Verdict {
    Examined,
    Skimmed,
    Gap(String),
}

/// Where a run's reads are resolved: its checkout and its context folder.
#[derive(Debug, Clone, Copy)]
pub struct Where<'a> {
    pub cwd: &'a str,
    pub context_dir: &'a str,
}

struct Keys {
    patch: Option<String>,
    head: Option<String>,
}

/// The canonical paths an entry can be read at: its patch and its head file.
fn keys_of(entry: &PatchIndexEntry, at: Where<'_>) -> Keys {
    Keys {
        patch: entry
            .patch_file
            .as_ref()
            .and_then(|f| canonical(&format!("{}/{f}", at.context_dir), at.cwd)),
        head: canonical(&entry.path, at.cwd),
    }
}

/// Whether the head file, as read, shows everything the change did: only when
/// it removes nothing and every head line of its hunks was read.
fn head_shows_change(entry: &PatchIndexEntry, head_reads: Option<&Vec<Range>>) -> bool {
    let mut hunks = entry.hunks.iter().filter(|h| h.count > 0).peekable();
    entry.deletions == 0
        && hunks.peek().is_some()
        && hunks.all(|h| {
            let start = h.start as i64;
            let end = start + h.count as i64 - 1;
            covers(head_reads, Range { start, end })
        })
}

/// The patches, or the line ranges of them, that a reading group's `reads`
/// left out though a Read can show them: what is worth asking an agent for
/// again. A line too long to show whole counts as read once its page was.
pub fn unread_items(
    items: &[GroupItem],
    entries: &[PatchIndexEntry],
    reads: &[FileRead],
    at: Where<'_>,
) -> Vec<GroupItem> {
    let reads = read_map(reads, at.cwd);
    let ranges = |key: &Option<String>| key.as_ref().and_then(|k| reads.ranges.get(k));
    let unread = |item: &GroupItem| {
        let Some(entry) = entries.iter().find(|e| e.path == item.path) else {
            return Vec::new();
        };
        let keys = keys_of(entry, at);
        // A rename or mode change: the index says all of it.
        let nothing_to_read = entry.hunks.is_empty() && !entry.truncated;
        if nothing_to_read || head_shows_change(entry, ranges(&keys.head)) {
            return Vec::new();
        }
        let asked = Range {
            start: item.from as i64,
            end: item.to as i64,
        };
        uncovered(ranges(&keys.patch), asked)
            .into_iter()
            .map(|left| GroupItem {
                from: left.start as usize,
                to: left.end as usize,
                whole: item.whole && left == asked,
                ..item.clone()
            })
            .collect()
    };
    items.iter().flat_map(unread).collect()
}

/// Whether `reads` examined `entry`, by the rules in the module comment.
fn judge(entry: &PatchIndexEntry, reads: &ReadMap, at: Where<'_>) -> Verdict {
    let keys = keys_of(entry, at);
    let head_reads = keys.head.as_ref().and_then(|k| reads.ranges.get(k));
    if entry.binary {
        if entry.status == "deleted" || head_reads.is_some() {
            return Verdict::Examined;
        }
        return Verdict::Gap("binary: no diff to read, and the file wasn't opened".into());
    }
    if entry.patch_file.is_none() {
        return match entry.no_patch.as_deref() {
            Some(NO_LINE_CHANGES) => Verdict::Examined,
            other => Verdict::Gap(format!("no patch ({})", other.unwrap_or("null"))),
        };
    }
    // A rename or mode change: git's header says it all, and the index gives that.
    if entry.hunks.is_empty() && !entry.truncated {
        return Verdict::Examined;
    }

    let patch_reads = keys.patch.as_ref().and_then(|k| reads.ranges.get(k));
    let lines = entry.lines as i64;
    let read = covered_lines(
        patch_reads,
        Range {
            start: 1,
            end: lines,
        },
    );
    if let Some(skim) = &entry.skim {
        let first_page = Range {
            start: 1,
            end: lines.min(SKIM_LINES as i64),
        };
        return if covers(patch_reads, first_page) {
            Verdict::Skimmed
        } else {
            Verdict::Gap(format!("{skim}, and not even its first page was read"))
        };
    }
    // The head file shows everything a change that removes nothing did.
    if head_shows_change(entry, head_reads) && entry.long_lines == 0 {
        return Verdict::Examined;
    }
    if entry.truncated {
        let cut = format!(
            "its diff is over {} and was cut off",
            size_text(PATCH_LIMITS.max_patch_bytes)
        );
        return Verdict::Gap(if read == lines {
            format!("{cut}; only the part shown was read")
        } else {
            format!("{cut}, and the run didn't read all of the part shown")
        });
    }
    if read == lines {
        return if entry.long_lines > 0 {
            Verdict::Gap("long lines, only partly visible to a Read".into())
        } else {
            Verdict::Examined
        };
    }
    if read == 0 {
        let failed = keys
            .patch
            .as_ref()
            .is_some_and(|k| reads.failed.contains(k));
        return Verdict::Gap(
            if failed {
                "the read failed; it wasn't re-read in pages"
            } else {
                "its patch wasn't opened"
            }
            .into(),
        );
    }
    let long = if entry.long_lines > 0 {
        "; long lines, only partly visible"
    } else {
        ""
    };
    Verdict::Gap(format!(
        "only {read} of its patch's {lines} lines were read{long}"
    ))
}

/// The bytes of patch each agent read, from its reads' line ranges, in the
/// order each agent first read a patch.
fn read_volumes(
    entries: &[PatchIndexEntry],
    activity: &RunActivity,
    at: Where<'_>,
) -> Vec<ReadVolume> {
    let patches: HashMap<String, &PatchIndexEntry> = entries
        .iter()
        .filter(|e| e.lines > 0)
        .filter_map(|e| keys_of(e, at).patch.map(|k| (k, e)))
        .collect();
    let mut totals: Vec<(Option<String>, u64)> = Vec::new();
    for read in &activity.reads {
        let Some(e) = canonical(&read.path, at.cwd).and_then(|k| patches.get(&k).copied()) else {
            continue;
        };
        if read.failed || read.malformed {
            continue;
        }
        let start = read.offset.unwrap_or(1.0).max(1.0);
        let asked = read.limit.map_or(READ_DEFAULT_LIMIT as f64, |l| l.max(0.0));
        let lines = asked.min(e.lines as f64 - start + 1.0).max(0.0);
        let bytes = (lines * e.bytes as f64 / e.lines as f64).round() as u64;
        match totals.iter_mut().find(|(id, _)| *id == read.subagent_id) {
            Some((_, total)) => *total += bytes,
            None => totals.push((read.subagent_id.clone(), bytes)),
        }
    }
    totals
        .into_iter()
        .map(|(subagent_id, bytes)| ReadVolume {
            name: match &subagent_id {
                None => "main".into(),
                Some(id) => activity
                    .subagents
                    .get(id)
                    .cloned()
                    .unwrap_or_else(|| "unknown".into()),
            },
            subagent_id,
            bytes,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct CoverageResult {
    pub coverage: Coverage,
    /// Each agent's patch reading, for the run's meta.
    pub volumes: Vec<ReadVolume>,
    /// Paths whose patch or head file was read at all.
    pub touched: BTreeSet<String>,
}

/// Which of `entries` the run examined. With `lanes` (the subagent types of the
/// checks that ran), also which patches each of those missed.
pub fn coverage_of(
    entries: &[PatchIndexEntry],
    activity: &RunActivity,
    at: Where<'_>,
    lanes: Option<&HashSet<String>>,
) -> CoverageResult {
    let all = read_map(&activity.reads, at.cwd);
    let mut skimmed = Vec::new();
    let mut not_examined = Vec::new();
    let mut examined: Vec<&PatchIndexEntry> = Vec::new();
    let mut touched = BTreeSet::new();
    for entry in entries {
        let keys = keys_of(entry, at);
        let was_read = |k: &Option<String>| k.as_ref().is_some_and(|k| all.ranges.contains_key(k));
        if was_read(&keys.patch) || was_read(&keys.head) {
            touched.insert(entry.path.clone());
        }
        match judge(entry, &all, at) {
            Verdict::Examined => examined.push(entry),
            Verdict::Skimmed => skimmed.push(SkimmedFile {
                path: entry.path.clone(),
                kind: entry.skim.clone().unwrap_or_default(),
            }),
            Verdict::Gap(reason) => not_examined.push(NotExamined {
                path: entry.path.clone(),
                reason,
            }),
        }
    }

    let mut lane_gaps = Vec::new();
    if let Some(lanes) = lanes {
        let to_read: Vec<&PatchIndexEntry> = examined
            .iter()
            .copied()
            .filter(|e| e.patch_file.is_some())
            .collect();
        for (kind, check) in LANE_CHECKS {
            if !lanes.contains(kind) {
                continue;
            }
            let ids: HashSet<&String> = activity
                .subagents
                .iter()
                .filter(|(_, name)| *name == kind)
                .map(|(id, _)| id)
                .collect();
            let own = read_map(
                activity
                    .reads
                    .iter()
                    .filter(|r| r.subagent_id.as_ref().is_some_and(|id| ids.contains(id))),
                at.cwd,
            );
            let missed: Vec<String> = to_read
                .iter()
                .filter(|e| !matches!(judge(e, &own, at), Verdict::Examined))
                .map(|e| e.path.clone())
                .collect();
            if !missed.is_empty() {
                lane_gaps.push(LaneGap {
                    check: check.into(),
                    paths: missed,
                });
            }
        }
    }

    CoverageResult {
        coverage: Coverage {
            examined: examined.len(),
            total: entries.len(),
            skimmed,
            not_examined,
            lane_gaps,
        },
        volumes: read_volumes(entries, activity, at),
        touched,
    }
}

/// A count a finishing step can store: the coverage, or unknown when counting failed.
#[derive(Debug, Clone, PartialEq)]
pub struct SafeCoverage {
    pub coverage: StoredCoverage,
    pub volumes: Vec<ReadVolume>,
    /// `None` when the count failed.
    pub touched: Option<BTreeSet<String>>,
}

/// [`coverage_of`] for a run's finishing step, which must not fail: a count
/// that panics leaves the paid-for answer in place with the coverage marked
/// unknown, and is logged.
pub fn safe_coverage(label: &str, count: impl FnOnce() -> CoverageResult) -> SafeCoverage {
    match catch_unwind(AssertUnwindSafe(count)) {
        Ok(result) => SafeCoverage {
            coverage: StoredCoverage::Counted(result.coverage),
            volumes: result.volumes,
            touched: Some(result.touched),
        },
        Err(_) => {
            tracing::error!("[{label}] could not count which files the run read");
            SafeCoverage {
                coverage: StoredCoverage::Unknown { unknown: true },
                volumes: Vec::new(),
                touched: None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::{Value, json};
    use tempfile::TempDir;
    use yarvis_agent_cli::stream_json::{ProcessParser, StreamJsonParser};

    use super::*;
    use crate::features::review_workspaces::patch_files::HeadHunk;

    // Real folders, so real paths resolve: the temp folder can sit behind a
    // symlink, as macOS's /var -> /private/var and /tmp -> /private/tmp do.
    struct Fixture {
        cwd: TempDir,
        context: TempDir,
        tool_id: std::cell::Cell<u32>,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                cwd: tempfile::Builder::new()
                    .prefix("yarvis-coverage-checkout-")
                    .tempdir()
                    .unwrap(),
                context: tempfile::Builder::new()
                    .prefix("yarvis-coverage-context-")
                    .tempdir()
                    .unwrap(),
                tool_id: 0.into(),
            }
        }

        fn cwd(&self) -> &str {
            self.cwd.path().to_str().unwrap()
        }

        fn ctx(&self) -> &str {
            self.context.path().to_str().unwrap()
        }

        fn at(&self) -> Where<'_> {
            Where {
                cwd: self.cwd(),
                context_dir: self.ctx(),
            }
        }

        fn entry(&self, path: &str, edit: impl FnOnce(&mut PatchIndexEntry)) -> PatchIndexEntry {
            let mut e = PatchIndexEntry {
                path: path.into(),
                old_path: None,
                status: "modified".into(),
                additions: 3,
                deletions: 1,
                binary: false,
                patch_file: Some(format!("patches/{path}.diff")),
                lines: 1200,
                bytes: 40_000,
                truncated: false,
                no_patch: None,
                hunks: vec![HeadHunk {
                    start: 10,
                    count: 5,
                }],
                skim: None,
                marked_by_pr: false,
                long_lines: 0,
            };
            edit(&mut e);
            if let Some(file) = &e.patch_file {
                touch(self.context.path(), file);
            }
            if e.status != "deleted" {
                touch(self.cwd.path(), path);
            }
            e
        }

        /// A stream-json `assistant` line making one tool call, as `parent`'s or the main agent's.
        fn call(&self, name: &str, input: Value, parent: Option<&str>) -> (String, String) {
            self.tool_id.set(self.tool_id.get() + 1);
            let id = format!("toolu_{}", self.tool_id.get());
            let line = json!({
                "type": "assistant",
                "parent_tool_use_id": parent,
                "message": { "id": format!("msg_{id}"), "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }] },
            });
            (id, line.to_string())
        }

        fn delegate(&self, kind: &str) -> (String, String) {
            self.call(
                "Agent",
                json!({ "subagent_type": format!("yarvis-review:{kind}"), "description": kind }),
                None,
            )
        }

        fn read(&self, input: Value) -> (String, String) {
            self.call("Read", input, None)
        }

        /// Feeds the lines through the run's own parser and returns what a finishing step gets.
        fn activity(&self, lines: &[String]) -> RunActivity {
            let mut parser = StreamJsonParser::new(self.cwd());
            for line in lines {
                parser.parse_line(line);
            }
            RunActivity {
                reads: parser.file_reads(),
                subagents: parser.subagents(),
                ..RunActivity::default()
            }
        }
    }

    fn touch(root: &Path, path: &str) {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, "x\n").unwrap();
    }

    fn failed(id: &str) -> String {
        json!({
            "type": "user",
            "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "is_error": true }] },
        })
        .to_string()
    }

    fn gap(path: &str, reason: &str) -> NotExamined {
        NotExamined {
            path: path.into(),
            reason: reason.into(),
        }
    }

    fn hunk(start: u64, count: u64) -> Vec<HeadHunk> {
        vec![HeadHunk { start, count }]
    }

    #[test]
    fn counts_a_patch_read_whole_or_in_pages_and_names_why_the_rest_werent() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let index = [
            fx.entry("src/a.ts", |_| {}),
            fx.entry("src/b.ts", |_| {}),
            fx.entry("src/c.ts", |_| {}),
            fx.entry("src/d.ts", |_| {}),
            fx.entry("src/new.ts", |e| {
                e.status = "added".into();
                e.deletions = 0;
                e.hunks = hunk(1, 40);
            }),
            fx.entry("src/escape.ts", |e| {
                e.status = "added".into();
                e.deletions = 0;
                e.hunks = hunk(1, 4);
            }),
        ];
        let a1 =
            fx.read(json!({ "file_path": format!("{ctx}/patches/src/a.ts.diff"), "limit": 800 }));
        // The same folder by its other spelling, and a page that overlaps.
        let a2 = fx.read(json!({
            "file_path": format!("/private{ctx}/patches/src/a.ts.diff"),
            "offset": 700,
            "limit": 800,
        }));
        // Whole in one go, but the tool refused it (too many tokens).
        let b = fx.read(json!({ "file_path": format!("{ctx}/patches/src/b.ts.diff") }));
        let c =
            fx.read(json!({ "file_path": format!("{ctx}/patches/src/c.ts.diff"), "limit": 600 }));
        // An offset that isn't a number: what it showed can't be known.
        let d =
            fx.read(json!({ "file_path": format!("{ctx}/patches/src/d.ts.diff"), "offset": "1" }));
        // An added file read in the checkout, by a relative path, covering its hunk.
        let fresh = fx.read(json!({ "file_path": "src/new.ts" }));
        // A path that climbs out and back in counts for nothing.
        let climb = fx.read(json!({ "file_path": format!("{}/src/../src/escape.ts", fx.cwd()) }));
        let activity = fx.activity(&[
            a1.1,
            a2.1,
            b.1.clone(),
            failed(&b.0),
            c.1,
            d.1,
            fresh.1,
            climb.1,
        ]);
        let result = coverage_of(&index, &activity, fx.at(), None);
        assert_eq!(
            result.coverage,
            Coverage {
                examined: 2,
                total: 6,
                skimmed: vec![],
                not_examined: vec![
                    gap("src/b.ts", "the read failed; it wasn't re-read in pages"),
                    gap("src/c.ts", "only 600 of its patch's 1200 lines were read"),
                    gap("src/d.ts", "its patch wasn't opened"),
                    gap("src/escape.ts", "its patch wasn't opened"),
                ],
                lane_gaps: vec![],
            }
        );
        assert_eq!(
            result.touched.into_iter().collect::<Vec<_>>(),
            ["src/a.ts", "src/c.ts", "src/new.ts"]
        );
    }

    #[test]
    fn asks_again_only_for_the_given_ranges_a_read_could_show_and_didnt() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let index = [
            fx.entry("src/read.ts", |_| {}),
            fx.entry("src/skipped.ts", |_| {}),
            fx.entry("src/renamed.ts", |e| e.hunks = vec![]),
            fx.entry("src/long.ts", |e| e.long_lines = 1),
            fx.entry("src/huge.ts", |_| {}),
            fx.entry("src/paged.ts", |_| {}),
            fx.entry("src/added.ts", |e| {
                e.deletions = 0;
                e.hunks = hunk(1, 40);
            }),
            fx.entry("src/removes.ts", |e| e.hunks = hunk(1, 40)),
        ];
        let item = |path: &str, from: usize, to: usize| GroupItem {
            path: path.into(),
            patch_file: format!("patches/{path}.diff"),
            from,
            to,
            whole: (from, to) == (1, 1200),
        };
        let group = [
            item("src/read.ts", 1, 1200),
            item("src/skipped.ts", 1, 1200),
            item("src/renamed.ts", 1, 1200),
            item("src/long.ts", 1, 1200),
            // Another agent has the rest of it.
            item("src/huge.ts", 1, 600),
            item("src/paged.ts", 1, 1200),
            item("src/added.ts", 1, 1200),
            item("src/removes.ts", 1, 1200),
        ];
        let patch = |path: &str| format!("{ctx}/patches/{path}.diff");
        let reads = [
            fx.read(json!({ "file_path": patch("src/read.ts") })).1,
            fx.read(json!({ "file_path": patch("src/long.ts") })).1,
            fx.read(json!({ "file_path": patch("src/huge.ts"), "limit": 600 }))
                .1,
            fx.read(json!({ "file_path": patch("src/paged.ts"), "offset": 101, "limit": 400 }))
                .1,
            // The head file shows an addition whole, but not what a change removed.
            fx.read(json!({ "file_path": format!("{}/src/added.ts", fx.cwd()) }))
                .1,
            fx.read(json!({ "file_path": format!("{}/src/removes.ts", fx.cwd()) }))
                .1,
        ];
        let activity = fx.activity(&reads);
        assert_eq!(
            unread_items(&group, &index, &activity.reads, fx.at()),
            [
                item("src/skipped.ts", 1, 1200),
                // Only the lines it didn't see, so what it did isn't reviewed twice.
                item("src/paged.ts", 1, 100),
                item("src/paged.ts", 501, 1200),
                item("src/removes.ts", 1, 1200),
            ]
        );
    }

    #[test]
    fn doesnt_count_the_head_file_for_a_change_that_removed_lines() {
        let fx = Fixture::new();
        let index = [fx.entry("src/removes.ts", |_| {})];
        let read = fx.read(json!({ "file_path": format!("{}/src/removes.ts", fx.cwd()) }));
        let result = coverage_of(&index, &fx.activity(&[read.1]), fx.at(), None);
        assert_eq!(
            result.coverage.not_examined,
            [gap("src/removes.ts", "its patch wasn't opened")]
        );
    }

    #[test]
    fn skims_bulk_on_its_first_page_and_never_counts_long_lines_or_a_cut_off_diff_as_read() {
        let fx = Fixture::new();
        let ctx = fx.ctx();
        let index = [
            fx.entry("package-lock.json", |e| {
                e.skim = Some("lockfile".into());
                e.lines = 9000;
            }),
            fx.entry("generated/api.ts", |e| {
                e.skim = Some("generated".into());
                e.lines = 9000;
            }),
            fx.entry("src/min.ts", |e| {
                e.lines = 100;
                e.long_lines = 3;
            }),
            fx.entry("src/huge.ts", |e| {
                e.truncated = true;
                e.lines = 500;
            }),
            // A pure addition, cut off: its head file shows it all.
            fx.entry("src/added.ts", |e| {
                e.status = "added".into();
                e.deletions = 0;
                e.truncated = true;
                e.lines = 500;
                e.hunks = hunk(1, 30_000);
            }),
            fx.entry("img.png", |e| {
                e.binary = true;
                e.status = "deleted".into();
                e.patch_file = None;
                e.no_patch = Some("binary".into());
            }),
            fx.entry("logo.png", |e| {
                e.binary = true;
                e.patch_file = None;
                e.no_patch = Some("binary".into());
                e.hunks = vec![];
            }),
        ];
        let activity = fx.activity(&[
            fx.read(json!({ "file_path": format!("{ctx}/patches/package-lock.json.diff"), "limit": 200 })).1,
            fx.read(json!({ "file_path": format!("{ctx}/patches/src/min.ts.diff") })).1,
            fx.read(json!({ "file_path": format!("{ctx}/patches/src/huge.ts.diff") })).1,
            fx.read(json!({ "file_path": format!("{}/src/added.ts", fx.cwd()), "limit": 30_000 })).1,
        ]);
        let coverage = coverage_of(&index, &activity, fx.at(), None).coverage;
        assert_eq!(
            coverage.skimmed,
            [SkimmedFile {
                path: "package-lock.json".into(),
                kind: "lockfile".into()
            }]
        );
        assert_eq!(coverage.examined, 2);
        assert_eq!(
            coverage.not_examined,
            [
                gap(
                    "generated/api.ts",
                    "generated, and not even its first page was read"
                ),
                gap("src/min.ts", "long lines, only partly visible to a Read"),
                gap(
                    "src/huge.ts",
                    "its diff is over 2 MB and was cut off; only the part shown was read"
                ),
                gap(
                    "logo.png",
                    "binary: no diff to read, and the file wasn't opened"
                ),
            ]
        );
    }

    #[test]
    fn says_which_patches_a_check_didnt_read_itself_tests_and_docs_included() {
        let fx = Fixture::new();
        let ctx = fx.ctx().to_string();
        let index = [
            fx.entry("src/core.ts", |_| {}),
            fx.entry("src/core.test.ts", |_| {}),
            fx.entry("docs/x.md", |_| {}),
            fx.entry("package-lock.json", |e| e.skim = Some("lockfile".into())),
        ];
        let tests = fx.delegate("test-reviewer");
        let perf = fx.delegate("performance-reviewer");
        let whole = |path: &str, parent: &str| {
            fx.call(
                "Read",
                json!({ "file_path": format!("{ctx}/patches/{path}.diff") }),
                Some(parent),
            )
            .1
        };
        let activity = fx.activity(&[
            tests.1.clone(),
            perf.1.clone(),
            whole("src/core.test.ts", &tests.0),
            whole("docs/x.md", &tests.0),
            whole("src/core.ts", &perf.0),
            fx.read(json!({ "file_path": format!("{ctx}/patches/package-lock.json.diff"), "limit": 200 }))
                .1,
        ]);
        let every: HashSet<String> = LANE_CHECKS.iter().map(|(k, _)| k.to_string()).collect();
        let result = coverage_of(&index, &activity, fx.at(), Some(&every));
        assert_eq!(result.coverage.not_examined, []);
        let gaps: HashMap<&str, Vec<&str>> = result
            .coverage
            .lane_gaps
            .iter()
            .map(|g| {
                (
                    g.check.as_str(),
                    g.paths.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(gaps["Test quality"], ["src/core.ts"]);
        assert_eq!(gaps["Performance"], ["src/core.test.ts", "docs/x.md"]);
        // A check that read nothing missed every patch; skimmed bulk is never owed a whole read.
        let everything = ["src/core.ts", "src/core.test.ts", "docs/x.md"];
        assert_eq!(gaps["Risk"], everything);
        // A lane per check that reads every patch, the bug and improvement hunts included.
        assert_eq!(gaps["Bugs"], everything);
        assert_eq!(gaps["Security"], everything);
        assert_eq!(gaps["Rollout"], everything);
        assert_eq!(gaps["External services"], everything);
        assert_eq!(gaps["Improvements"], everything);
        assert_eq!(gaps.len(), 13);
        // A check the run wasn't asked for has no lane to miss.
        let picked: HashSet<String> = [
            "yarvis-review:test-reviewer",
            "yarvis-review:performance-reviewer",
        ]
        .map(String::from)
        .into();
        let checks: Vec<String> = coverage_of(&index, &activity, fx.at(), Some(&picked))
            .coverage
            .lane_gaps
            .into_iter()
            .map(|g| g.check)
            .collect();
        assert_eq!(checks, ["Test quality", "Performance"]);
        // Each agent's reading: a whole 40 KB patch per Read, and the lockfile's first page.
        let volumes: Vec<(&str, u64)> = result
            .volumes
            .iter()
            .map(|v| (v.name.as_str(), v.bytes))
            .collect();
        assert_eq!(
            volumes,
            [
                ("yarvis-review:test-reviewer", 80_000),
                ("yarvis-review:performance-reviewer", 40_000),
                ("main", 6667),
            ]
        );
    }

    #[test]
    fn keeps_the_answer_with_the_coverage_unknown_when_counting_fails() {
        let counted = safe_coverage("test", || panic!("boom"));
        assert_eq!(
            counted,
            SafeCoverage {
                coverage: StoredCoverage::Unknown { unknown: true },
                volumes: vec![],
                touched: None,
            }
        );
        assert_eq!(
            serde_json::to_value(&counted.coverage).unwrap(),
            json!({ "unknown": true })
        );
    }
}
