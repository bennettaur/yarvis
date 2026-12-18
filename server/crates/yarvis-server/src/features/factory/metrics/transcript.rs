//! Counts what a run's metrics need from Claude Code transcripts: tokens, the
//! first commit, and two best-effort friction counts.
//!
//! The formats are Claude Code's own and undocumented, pinned by
//! `fixtures/builder_session.jsonl`, which copies the shape of real lines.
//! A line that doesn't parse is skipped, so a format change undercounts
//! rather than failing the run's metrics.
//!
//! Hosts the sandbox's network proxy refused are not counted.
//! `fixtures/locked_builder_session.jsonl` is a real locked builder's session,
//! scrubbed, with such refusals in it: a refused command's line lists the
//! hosts in `sandboxViolations`, and its output ends in a
//! `<sandbox_violations>` block.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

/// What a Seatbelt refusal prints. Claude Code's sandbox wraps each command
/// in it, so a builder hitting a denied path sees this.
const SANDBOX_DENIAL: &str = "Operation not permitted";
/// What bash and zsh print for a program that isn't installed.
const MISSING_COMMAND: &str = "command not found";

/// The largest transcript read. A long build's session is a few megabytes,
/// so a file past this is skipped and the run's counts left null rather than
/// letting one file hold up the engine's tick.
pub const MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// A line longer than this is skipped unparsed. Usage and tool results sit
/// on short lines; a long one is a file a tool read back, or a pasted log.
const MAX_LINE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

impl Usage {
    fn add(&mut self, other: Usage) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
    }
}

/// Totals over every transcript of a run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    /// Files read to the end.
    pub transcripts: i32,
    /// Files skipped for size or cut off by an error, which make every count
    /// below partial.
    pub incomplete: i32,
    pub usage: Usage,
    pub sandbox_denials: i32,
    pub missing_tool_commands: i32,
    pub first_commit_at: Option<DateTime<Utc>>,
}

/// What one transcript's lines say before they're added to the tally.
#[derive(Default)]
struct Pass {
    /// Claude Code writes one line per content block, each repeating the
    /// message's usage, so a message counts once.
    usage_by_message: HashMap<String, Usage>,
    /// `git commit` calls waiting on their result, by tool_use id.
    pending_commits: HashMap<String, DateTime<Utc>>,
}

impl Tally {
    /// True when every file listed was read to the end, so the counts are
    /// whole. False with no files at all.
    pub fn complete(&self) -> bool {
        self.transcripts > 0 && self.incomplete == 0
    }

    /// Adds one transcript's lines.
    pub fn read(&mut self, mut reader: impl BufRead) -> io::Result<()> {
        let mut pass = Pass::default();
        let mut buf = Vec::new();
        loop {
            let (read, too_long) = read_bounded_line(&mut reader, &mut buf, MAX_LINE_BYTES)?;
            if read == 0 {
                break;
            }
            if too_long {
                continue;
            }
            let line = String::from_utf8_lossy(&buf);
            // Most lines are neither; skip them before parsing.
            if !line.contains("\"usage\"") && !line.contains("\"tool_result\"") {
                continue;
            }
            let Ok(entry) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match entry["type"].as_str() {
                Some("assistant") => pass.assistant_line(&entry),
                Some("user") => self.user_line(&entry, &mut pass),
                _ => {}
            }
        }
        for usage in pass.usage_by_message.into_values() {
            self.usage.add(usage);
        }
        self.transcripts = self.transcripts.saturating_add(1);
        Ok(())
    }

    fn user_line(&mut self, entry: &Value, pass: &mut Pass) {
        let Some(blocks) = entry["message"]["content"].as_array() else {
            return;
        };
        for block in blocks.iter().filter(|b| b["type"] == "tool_result") {
            let failed = block["is_error"] == true;
            if let Some(at) = block["tool_use_id"]
                .as_str()
                .and_then(|id| pass.pending_commits.remove(id))
                && !failed
                && self.first_commit_at.is_none_or(|first| at < first)
            {
                self.first_commit_at = Some(at);
            }
            let text = tool_result_text(&block["content"]);
            if text.contains(SANDBOX_DENIAL) {
                self.sandbox_denials = self.sandbox_denials.saturating_add(1);
            }
            if text.contains(MISSING_COMMAND) {
                self.missing_tool_commands = self.missing_tool_commands.saturating_add(1);
            }
        }
    }
}

impl Pass {
    fn assistant_line(&mut self, entry: &Value) {
        let message = &entry["message"];
        if let (Some(id), Some(usage)) = (message["id"].as_str(), message.get("usage")) {
            let count = |key: &str| usage[key].as_i64().unwrap_or(0).max(0);
            self.usage_by_message.insert(
                id.to_string(),
                Usage {
                    input: count("input_tokens"),
                    output: count("output_tokens"),
                    cache_read: count("cache_read_input_tokens"),
                    cache_write: count("cache_creation_input_tokens"),
                },
            );
        }
        let Some(at) = entry["timestamp"]
            .as_str()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        else {
            return;
        };
        let Some(blocks) = message["content"].as_array() else {
            return;
        };
        for block in blocks {
            let commits = block["type"] == "tool_use"
                && block["name"] == "Bash"
                && block["input"]["command"]
                    .as_str()
                    .is_some_and(|command| command.contains("git commit"));
            if commits && let Some(id) = block["id"].as_str() {
                self.pending_commits
                    .insert(id.to_string(), at.with_timezone(&Utc));
            }
        }
    }
}

/// Reads one line into `buf`, keeping it only if it fits in `max` bytes, so a
/// huge line never sits in memory whole. Returns the bytes consumed (0 at the
/// end) and whether the line was too long.
fn read_bounded_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    max: usize,
) -> io::Result<(usize, bool)> {
    buf.clear();
    let mut consumed = 0;
    let mut too_long = false;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok((consumed, too_long));
        }
        let end = chunk.iter().position(|&b| b == b'\n');
        let part = &chunk[..end.map_or(chunk.len(), |i| i + 1)];
        let len = part.len();
        if !too_long {
            if buf.len() + len > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(part);
            }
        }
        reader.consume(len);
        consumed += len;
        if end.is_some() {
            return Ok((consumed, too_long));
        }
    }
}

/// A tool result's content is a string, or a list of blocks whose text ones
/// carry the output.
fn tool_result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// The transcript files of one session: the session's own, and its
/// subagents'. `project_dir` is a name [`crate::features::cc::cc_project_dir_for`]
/// made, which holds only letters, digits and dashes; the session id is
/// parsed as a UUID and written back out, so neither can climb out of the
/// projects folder.
pub fn session_files(projects: &Path, project_dir: &str, session_id: Uuid) -> Vec<PathBuf> {
    if project_dir.is_empty()
        || !project_dir
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Vec::new();
    }
    let dir = projects.join(project_dir);
    if !is_plain_dir(&dir) {
        return Vec::new();
    }
    let id = session_id.to_string();
    let mut files = Vec::new();
    let main = dir.join(format!("{id}.jsonl"));
    if is_plain_file(&main) {
        files.push(main);
    }
    let session_dir = dir.join(&id);
    let subagents = session_dir.join("subagents");
    if !is_plain_dir(&session_dir) || !is_plain_dir(&subagents) {
        return files;
    }
    if let Ok(entries) = std::fs::read_dir(&subagents) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let plain = name
                .strip_prefix("agent-")
                .and_then(|n| n.strip_suffix(".jsonl"));
            if plain.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric()))
                && is_plain_file(&entry.path())
            {
                files.push(entry.path());
            }
        }
    }
    files
}

// No link is followed in the projects folder. A locked builder's sandbox
// can't write there, but a host builder runs as the user and can, and a link
// would make the count read whatever it points at.

fn is_plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn is_plain_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

/// Reads every file into one tally. A file gone since it was listed is
/// skipped; one too big, not a regular file, or failing partway counts as
/// incomplete.
pub fn tally_files(files: &[PathBuf]) -> Tally {
    tally_files_capped(files, MAX_FILE_BYTES)
}

fn tally_files_capped(files: &[PathBuf], max_bytes: u64) -> Tally {
    let mut tally = Tally::default();
    for path in files {
        match read_file(&mut tally, path, max_bytes) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                tally.incomplete = tally.incomplete.saturating_add(1);
                tracing::warn!("[factory] couldn't read transcript {}: {e}", path.display());
            }
        }
    }
    tally
}

fn read_file(tally: &mut Tally, path: &Path, max_bytes: u64) -> io::Result<()> {
    // Opened without following a link or blocking on a FIFO, then checked
    // through the same descriptor, so the file can't be swapped in between.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    if meta.len() > max_bytes {
        return Err(io::Error::other(format!(
            "{} bytes, over the {max_bytes} byte limit",
            meta.len()
        )));
    }
    let mut capped = BufReader::new(file.take(max_bytes + 1));
    let mut whole = Tally::default();
    whole.read(&mut capped)?;
    // The file grew past the limit after the size check.
    if capped.into_inner().limit() == 0 {
        return Err(io::Error::other("grew past the size limit while read"));
    }
    tally.transcripts = tally.transcripts.saturating_add(whole.transcripts);
    tally.usage.add(whole.usage);
    tally.sandbox_denials = tally.sandbox_denials.saturating_add(whole.sandbox_denials);
    tally.missing_tool_commands = tally
        .missing_tool_commands
        .saturating_add(whole.missing_tool_commands);
    if let Some(at) = whole.first_commit_at
        && tally.first_commit_at.is_none_or(|first| at < first)
    {
        tally.first_commit_at = Some(at);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("fixtures/builder_session.jsonl");

    fn tally_of(text: &str) -> Tally {
        let mut tally = Tally::default();
        tally.read(text.as_bytes()).unwrap();
        tally
    }

    #[test]
    fn counts_each_message_s_usage_once() {
        let tally = tally_of(FIXTURE);
        assert_eq!(
            tally.usage,
            Usage {
                input: 6,
                output: 1720,
                cache_read: 350_100,
                cache_write: 32_010,
            }
        );
        assert_eq!(tally.transcripts, 1);
    }

    #[test]
    fn reads_a_real_locked_builder_session() {
        let tally = tally_of(include_str!("fixtures/locked_builder_session.jsonl"));
        assert_eq!(tally.transcripts, 1);
        assert!(tally.usage.output > 0);
        // `~/.ssh` and the write outside the workspace.
        assert_eq!(tally.sandbox_denials, 2);
        assert_eq!(tally.first_commit_at, None);
    }

    #[test]
    fn counts_tool_results_only_not_prompts() {
        let tally = tally_of(FIXTURE);
        // The prompt says "command not found" too; only the two shell
        // outputs count.
        assert_eq!(tally.missing_tool_commands, 2);
        // One as a plain string, one inside a text block.
        assert_eq!(tally.sandbox_denials, 2);
    }

    #[test]
    fn finds_the_first_git_commit_that_did_not_fail() {
        // The 22:45 commit was refused (`is_error`), so the amend at 22:50
        // is the first that went through.
        let tally = tally_of(FIXTURE);
        assert_eq!(
            tally.first_commit_at,
            Some("2026-12-14T22:50:00Z".parse().unwrap())
        );
    }

    #[test]
    fn a_commit_with_no_result_does_not_count() {
        let only_call: String = FIXTURE
            .lines()
            .filter(|line| !line.contains("\"tool_use_id\":\"toolu_5\""))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(tally_of(&only_call).first_commit_at, None);
    }

    #[test]
    fn sums_across_transcripts() {
        let mut tally = tally_of(FIXTURE);
        tally.read(FIXTURE.as_bytes()).unwrap();
        assert_eq!(tally.transcripts, 2);
        assert_eq!(tally.usage.output, 2 * 1720);
        assert_eq!(tally.missing_tool_commands, 4);
    }

    #[test]
    fn negative_counts_are_zero_and_sums_saturate() {
        let line = |id: &str, n: i64| {
            format!(
                r#"{{"type":"assistant","message":{{"id":"{id}","usage":{{"input_tokens":{n},"output_tokens":1}}}}}}"#
            )
        };
        let text = [line("a", -5), line("b", i64::MAX), line("c", i64::MAX)].join("\n");
        let tally = tally_of(&text);
        assert_eq!(tally.usage.input, i64::MAX);
        assert_eq!(tally.usage.output, 3);
    }

    #[test]
    fn a_line_past_the_limit_is_skipped_and_bad_utf8_still_reads() {
        let huge = format!(
            r#"{{"type":"assistant","message":{{"id":"big","usage":{{"input_tokens":7}}}},"pad":"{}"}}"#,
            "x".repeat(MAX_LINE_BYTES)
        );
        let mut bytes = huge.into_bytes();
        bytes.push(b'\n');
        bytes.extend_from_slice(
            br#"{"type":"assistant","message":{"id":"ok","usage":{"output_tokens":4}},"note":"#,
        );
        bytes.extend_from_slice(b"\"\xff\"}\n");
        let mut tally = Tally::default();
        tally.read(bytes.as_slice()).unwrap();
        assert_eq!(tally.usage.input, 0);
        assert_eq!(tally.usage.output, 4);
    }

    #[test]
    fn a_file_over_the_cap_leaves_the_tally_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("small.jsonl");
        let big = dir.path().join("big.jsonl");
        std::fs::write(&small, FIXTURE).unwrap();
        std::fs::write(&big, format!("{FIXTURE}{FIXTURE}")).unwrap();
        let cap = FIXTURE.len() as u64 + 10;

        let tally = tally_files_capped(std::slice::from_ref(&small), cap);
        assert!(tally.complete());
        let tally = tally_files_capped(&[small, big], cap);
        assert_eq!(tally.transcripts, 1);
        assert_eq!(tally.incomplete, 1);
        assert!(!tally.complete());
        assert!(!Tally::default().complete());
    }

    #[test]
    fn a_fifo_or_link_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.jsonl");
        std::fs::write(&real, FIXTURE).unwrap();
        let link = dir.path().join("link.jsonl");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let fifo = dir.path().join("fifo.jsonl");
        let c_path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid, NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);

        let tally = tally_files(&[link, fifo]);
        assert_eq!(tally.transcripts, 0);
        assert_eq!(tally.incomplete, 2);
    }

    #[test]
    fn session_files_take_the_session_and_its_subagents_but_no_links() {
        let projects = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let dir = projects.path().join("-w-root");
        std::fs::create_dir_all(dir.join(id.to_string()).join("subagents")).unwrap();
        std::fs::write(dir.join(format!("{id}.jsonl")), FIXTURE).unwrap();
        let subagents = dir.join(id.to_string()).join("subagents");
        std::fs::write(subagents.join("agent-a1.jsonl"), FIXTURE).unwrap();
        std::fs::write(subagents.join("agent-a1.meta.json"), "{}").unwrap();
        std::fs::write(subagents.join("notes.jsonl"), FIXTURE).unwrap();
        std::os::unix::fs::symlink(
            dir.join(format!("{id}.jsonl")),
            subagents.join("agent-link.jsonl"),
        )
        .unwrap();

        let mut files = session_files(projects.path(), "-w-root", id);
        files.sort();
        assert_eq!(
            files,
            vec![
                subagents.join("agent-a1.jsonl"),
                dir.join(format!("{id}.jsonl")),
            ]
        );
        assert_eq!(tally_files(&files).transcripts, 2);

        assert!(session_files(projects.path(), "../etc", id).is_empty());
        assert!(session_files(projects.path(), "-w-other", id).is_empty());
    }

    #[test]
    fn session_files_follow_no_linked_folder() {
        let projects = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let subagents = elsewhere.path().join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        std::fs::write(elsewhere.path().join(format!("{id}.jsonl")), FIXTURE).unwrap();
        std::fs::write(subagents.join("agent-a1.jsonl"), FIXTURE).unwrap();

        // The project folder itself is a link.
        std::os::unix::fs::symlink(elsewhere.path(), projects.path().join("-w-linked")).unwrap();
        assert!(session_files(projects.path(), "-w-linked", id).is_empty());

        // The session's folder is a link.
        let dir = projects.path().join("-w-root");
        std::fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), dir.join(id.to_string())).unwrap();
        assert!(session_files(projects.path(), "-w-root", id).is_empty());

        // The subagents folder is a link.
        let dir = projects.path().join("-w-sub");
        std::fs::create_dir_all(dir.join(id.to_string())).unwrap();
        std::os::unix::fs::symlink(&subagents, dir.join(id.to_string()).join("subagents")).unwrap();
        assert!(session_files(projects.path(), "-w-sub", id).is_empty());
    }
}
