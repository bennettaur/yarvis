//! Counts what a run's metrics need from Claude Code transcripts: tokens, the
//! first commit, and two best-effort friction counts.
//!
//! The formats are Claude Code's own and undocumented, pinned by
//! `fixtures/builder_session.jsonl`, which copies the shape of real lines.
//! A line that doesn't parse is skipped, so a format change undercounts
//! rather than failing the run's metrics.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::Value;
use uuid::Uuid;

/// What a Seatbelt refusal prints. Claude Code's sandbox wraps each command
/// in it, so a builder hitting a denied path sees this.
const SANDBOX_DENIAL: &str = "Operation not permitted";
/// What bash and zsh print for a program that isn't installed.
const MISSING_COMMAND: &str = "command not found";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

impl Usage {
    fn add(&mut self, other: Usage) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
    }
}

/// Totals over every transcript of a run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    pub transcripts: i32,
    pub usage: Usage,
    pub sandbox_denials: i32,
    pub missing_tool_commands: i32,
    pub first_commit_at: Option<DateTime<Utc>>,
}

impl Tally {
    /// Adds one transcript's lines.
    pub fn read(&mut self, reader: impl BufRead) -> io::Result<()> {
        // Claude Code writes one line per content block, each repeating the
        // message's usage, so a message counts once.
        let mut usage_by_message: HashMap<String, Usage> = HashMap::new();
        for line in reader.lines() {
            let line = line?;
            // Most lines are neither; skip them before parsing.
            if !line.contains("\"usage\"") && !line.contains("\"tool_result\"") {
                continue;
            }
            let Ok(entry) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match entry["type"].as_str() {
                Some("assistant") => self.assistant_line(&entry, &mut usage_by_message),
                Some("user") => self.user_line(&entry),
                _ => {}
            }
        }
        for usage in usage_by_message.into_values() {
            self.usage.add(usage);
        }
        self.transcripts += 1;
        Ok(())
    }

    fn assistant_line(&mut self, entry: &Value, usage_by_message: &mut HashMap<String, Usage>) {
        let message = &entry["message"];
        if let (Some(id), Some(usage)) = (message["id"].as_str(), message.get("usage")) {
            let count = |key: &str| usage[key].as_i64().unwrap_or(0);
            usage_by_message.insert(
                id.to_string(),
                Usage {
                    input: count("input_tokens"),
                    output: count("output_tokens"),
                    cache_read: count("cache_read_input_tokens"),
                    cache_write: count("cache_creation_input_tokens"),
                },
            );
        }
        let commits = message["content"].as_array().is_some_and(|blocks| {
            blocks.iter().any(|block| {
                block["type"] == "tool_use"
                    && block["name"] == "Bash"
                    && block["input"]["command"]
                        .as_str()
                        .is_some_and(|command| command.contains("git commit"))
            })
        });
        if commits
            && let Some(at) = entry["timestamp"]
                .as_str()
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
        {
            let at = at.with_timezone(&Utc);
            if self.first_commit_at.is_none_or(|first| at < first) {
                self.first_commit_at = Some(at);
            }
        }
    }

    fn user_line(&mut self, entry: &Value) {
        let Some(blocks) = entry["message"]["content"].as_array() else {
            return;
        };
        for block in blocks.iter().filter(|b| b["type"] == "tool_result") {
            let text = tool_result_text(&block["content"]);
            if text.contains(SANDBOX_DENIAL) {
                self.sandbox_denials += 1;
            }
            if text.contains(MISSING_COMMAND) {
                self.missing_tool_commands += 1;
            }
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
    let id = session_id.to_string();
    let mut files = Vec::new();
    let main = dir.join(format!("{id}.jsonl"));
    if is_plain_file(&main) {
        files.push(main);
    }
    if let Ok(entries) = std::fs::read_dir(dir.join(&id).join("subagents")) {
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

/// A regular file, not a link: a builder's sandbox can't write these folders,
/// but a link would make the count read whatever it points at.
fn is_plain_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

/// Reads every file into one tally, skipping one that can't be opened.
pub fn tally_files(files: &[PathBuf]) -> Tally {
    let mut tally = Tally::default();
    for path in files {
        let read = File::open(path).and_then(|file| tally.read(BufReader::new(file)));
        if let Err(e) = read {
            tracing::warn!("[factory] couldn't read transcript {}: {e}", path.display());
        }
    }
    tally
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
                output: 1795,
                cache_read: 350_106,
                cache_write: 36_402,
            }
        );
        assert_eq!(tally.transcripts, 1);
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
    fn finds_the_first_git_commit() {
        let tally = tally_of(FIXTURE);
        assert_eq!(
            tally.first_commit_at,
            Some("2026-12-14T22:45:00Z".parse().unwrap())
        );
    }

    #[test]
    fn sums_across_transcripts() {
        let mut tally = tally_of(FIXTURE);
        tally.read(FIXTURE.as_bytes()).unwrap();
        assert_eq!(tally.transcripts, 2);
        assert_eq!(tally.usage.output, 2 * 1795);
        assert_eq!(tally.missing_tool_commands, 4);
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
}
