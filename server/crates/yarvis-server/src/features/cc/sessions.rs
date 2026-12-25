//! Reads Claude Code's local data: session transcripts, plans and prompt
//! history under `~/.claude` (or `CLAUDE_HOME`). No database.
//!
//! Every function takes the Claude home directory and does its blocking file
//! work on the blocking pool, reading transcripts a line at a time.
//!
//! A project directory, session id or plan name from a request becomes a path
//! only through [`safe_name`] and [`join_checked`]: a single plain component,
//! so it can't climb out of the directory it is joined to. Symlinks are
//! followed, not refused: everything under `~/.claude` is the user's, Claude
//! Code never writes a link there, and one the user made is deliberate. A test
//! pins this, so changing it is a decision and not an accident.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use serde::Serialize;
use yarvis_db::Timestamp;

use super::parse::{
    ContextUse, HistoryEntry, RecentActivity, SessionSummary, TranscriptEntry, first_session_cwd,
    parse_context_use, parse_project_history, parse_recent_activity, parse_session_summary,
    parse_transcript, plan_heading,
};

/// `CLAUDE_HOME`, else `~/.claude`. A relative `HOME` is ignored, as
/// `socket_dir` does: it would name a different folder depending on where the
/// server was started.
pub fn default_claude_home() -> PathBuf {
    std::env::var_os("CLAUDE_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|home| home.is_absolute())
                .map(|home| home.join(".claude"))
        })
        .unwrap_or_else(|| PathBuf::from(".claude"))
}

fn projects_dir(home: &Path) -> PathBuf {
    home.join("projects")
}

fn plans_dir(home: &Path) -> PathBuf {
    home.join("plans")
}

/// Rejects names that could escape the intended directory: only ASCII
/// letters, digits, `.`, `_` and `-`, and never `..`.
fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn invalid_name() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid name")
}

/// `parent/file_name`, provided `file_name` is one plain component (a lone
/// `.` is `parent` itself). The second line of defense behind [`safe_name`].
fn join_checked(parent: &Path, file_name: &str) -> io::Result<PathBuf> {
    let mut components = Path::new(file_name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_) | Component::CurDir), None) => Ok(parent.join(file_name)),
        _ => Err(invalid_name()),
    }
}

/// `parent/name` for a [`safe_name`].
fn child_of(parent: &Path, name: &str) -> io::Result<PathBuf> {
    if !safe_name(name) {
        return Err(invalid_name());
    }
    join_checked(parent, name)
}

/// The file as a line reader. The first read happens here, so a directory
/// (which opens, then fails to read) is an error now, as `readFile` was.
fn open_lines(path: &Path) -> io::Result<BufReader<File>> {
    let mut reader = BufReader::new(File::open(path)?);
    reader.fill_buf()?;
    Ok(reader)
}

/// The names in `dir` ending in `suffix`, or none when it can't be read.
fn names_ending(dir: &Path, suffix: &str) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(suffix))
        .collect()
}

fn strip_jsonl(name: &str) -> &str {
    name.strip_suffix(".jsonl").unwrap_or(name)
}

/// Why a blocking task didn't finish: it panicked or was cancelled. Not the
/// caller's doing, so routes answer 500 for it (see [`is_task_failure`]).
#[derive(Debug)]
struct TaskFailed(String);

impl std::fmt::Display for TaskFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "file task failed: {}", self.0)
    }
}

impl std::error::Error for TaskFailed {}

pub(super) fn is_task_failure(error: &io::Error) -> bool {
    error.get_ref().is_some_and(|e| e.is::<TaskFailed>())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| io::Error::other(TaskFailed(e.to_string())))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    pub dir: String,
    pub path: Option<String>,
    pub session_count: usize,
    pub updated_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanInfo {
    pub name: String,
    pub title: Option<String>,
    pub updated_at: Timestamp,
    pub size: u64,
}

pub async fn list_projects(home: &Path) -> io::Result<Vec<ProjectInfo>> {
    let dir = projects_dir(home);
    blocking(move || {
        let mut projects = Vec::new();
        for name in names_ending(&dir, "") {
            let full = dir.join(&name);
            let files = names_ending(&full, ".jsonl");
            // The newest session (the first, among equal times) decides the
            // project's time and its path. A file that can't be stat-ed is
            // skipped.
            let mut newest: Option<(&str, SystemTime)> = None;
            for file in &files {
                let Ok(mtime) = fs::metadata(full.join(file)).and_then(|m| m.modified()) else {
                    continue;
                };
                if newest.is_none_or(|(_, best)| mtime > best) {
                    newest = Some((file, mtime));
                }
            }
            let Some((newest, mtime)) = newest else {
                continue;
            };

            // Prefer the real cwd recorded in the newest session over
            // decoding the directory name.
            let cwd = open_lines(&full.join(newest))
                .ok()
                .and_then(first_session_cwd);
            projects.push(ProjectInfo {
                path: Some(cwd.unwrap_or_else(|| name.replace('-', "/"))),
                dir: name,
                session_count: files.len(),
                updated_at: Some(mtime.into()),
            });
        }
        projects.sort_by_key(|p| std::cmp::Reverse(p.updated_at));
        projects
    })
    .await
}

pub async fn list_sessions(home: &Path, project_dir: &str) -> io::Result<Vec<SessionSummary>> {
    let full = child_of(&projects_dir(home), project_dir)?;
    blocking(move || {
        let mut sessions = Vec::new();
        for file in names_ending(&full, ".jsonl") {
            // An unreadable session file is skipped, not an error, so one
            // bad file doesn't hide the rest.
            let Ok(reader) = open_lines(&full.join(&file)) else {
                continue;
            };
            let mut summary = parse_session_summary(reader);
            if summary.id.is_none() {
                summary.id = Some(strip_jsonl(&file).to_string());
            }
            sessions.push(summary);
        }
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        sessions
    })
    .await
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionFileInfo {
    pub session_id: String,
    pub mtime_ms: f64,
    pub bytes: u64,
}

/// The transcript files in a project with their modification times, so a
/// nightly digest can tell an untouched session from one that was resumed and
/// extended. Cheaper than [`list_sessions`], which parses every file to
/// summarize it.
pub async fn list_session_files(
    home: &Path,
    project_dir: &str,
) -> io::Result<Vec<SessionFileInfo>> {
    let full = child_of(&projects_dir(home), project_dir)?;
    blocking(move || {
        let mut infos: Vec<SessionFileInfo> = names_ending(&full, ".jsonl")
            .into_iter()
            .filter_map(|file| {
                // A file that vanished between listing and stat-ing is
                // simply skipped.
                let meta = fs::metadata(full.join(&file)).ok()?;
                let since_epoch = meta.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH);
                Some(SessionFileInfo {
                    session_id: strip_jsonl(&file).to_string(),
                    mtime_ms: since_epoch.map_or(0.0, |d| d.as_secs_f64() * 1000.0),
                    bytes: meta.len(),
                })
            })
            .collect();
        infos.sort_by(|a, b| b.mtime_ms.total_cmp(&a.mtime_ms));
        infos
    })
    .await
}

/// A project's most recently written transcript, or `None` when it has none.
pub async fn latest_session_file(
    home: &Path,
    project_dir: &str,
) -> io::Result<Option<SessionFileInfo>> {
    Ok(list_session_files(home, project_dir)
        .await?
        .into_iter()
        .next())
}

pub async fn get_transcript(
    home: &Path,
    project_dir: &str,
    session_id: &str,
) -> io::Result<Vec<TranscriptEntry>> {
    let file = session_path(home, project_dir, session_id)?;
    blocking(move || Ok(parse_transcript(open_lines(&file)?)))
        .await
        .and_then(|result| result)
}

/// The directory a session ran in, as its transcript records it. `None` when
/// the transcript can't be read or names none.
pub async fn session_cwd(home: &Path, project_dir: &str, session_id: &str) -> Option<String> {
    let file = session_path(home, project_dir, session_id).ok()?;
    blocking(move || first_session_cwd(open_lines(&file).ok()?))
        .await
        .ok()
        .flatten()
}

fn session_path(home: &Path, project_dir: &str, session_id: &str) -> io::Result<PathBuf> {
    let dir = child_of(&projects_dir(home), project_dir)?;
    // The id is vetted on its own: `.jsonl` appended to it is a plain name
    // even when the id ends in a dot (`a.` is a fine id, `a..jsonl` a fine file).
    if !safe_name(session_id) {
        return Err(invalid_name());
    }
    join_checked(&dir, &format!("{session_id}.jsonl"))
}

/// Claude Code's project directory for a working directory: every character
/// outside `[A-Za-z0-9]` becomes `-` (one per UTF-16 unit, so an emoji is two: the names Claude Code made).
/// Assumes the path is short enough that Claude Code hasn't shortened the name.
pub fn cc_project_dir_for(cwd: &str) -> String {
    let mut out = String::with_capacity(cwd.len());
    for c in cwd.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else {
            out.extend(std::iter::repeat_n('-', c.len_utf16()));
        }
    }
    out
}

/// How much of a transcript's end to read for recent activity. A long
/// session's file runs to tens of megabytes, and the last few prompts are
/// near the end.
const ACTIVITY_TAIL_BYTES: u64 = 4 * 1024 * 1024;

/// The recent activity in one transcript, read from its last few megabytes.
pub async fn read_session_activity(
    home: &Path,
    project_dir: &str,
    session: &SessionFileInfo,
    prompt_limit: usize,
) -> io::Result<RecentActivity> {
    let file = session_path(home, project_dir, &session.session_id)?;
    let bytes = session.bytes;
    blocking(move || read_tail_activity(&file, bytes, prompt_limit))
        .await
        .and_then(|result| result)
}

/// Reads the last [`ACTIVITY_TAIL_BYTES`] of `bytes`, the length at listing
/// time, not the current one: a line
/// appended since shows up on the next listing.
fn read_tail_activity(file: &Path, bytes: u64, prompt_limit: usize) -> io::Result<RecentActivity> {
    let tail = read_tail(file, bytes, ACTIVITY_TAIL_BYTES)?;
    Ok(parse_recent_activity(&tail[..], prompt_limit))
}

/// The whole lines in the last `max` of a file's `bytes`.
fn read_tail(file: &Path, bytes: u64, max: u64) -> io::Result<Vec<u8>> {
    let mut handle = File::open(file)?;
    let start = bytes.saturating_sub(max);
    handle.seek(SeekFrom::Start(start))?;
    // The file may have shrunk since it was listed; use only what was read.
    let mut tail = Vec::with_capacity((bytes - start) as usize);
    handle.take(bytes - start).read_to_end(&mut tail)?;
    // Starting mid-file lands inside a line; drop it rather than parse half.
    if start > 0
        && let Some(newline) = tail.iter().position(|b| *b == b'\n')
    {
        tail.drain(..=newline);
    }
    Ok(tail)
}

/// Enough of a transcript's end to hold the last reply in nearly every
/// session. This is read on a poll, so [`ACTIVITY_TAIL_BYTES`] is only the
/// fallback for one that ends in a very long tool result.
const CONTEXT_TAIL_BYTES: u64 = 256 * 1024;

/// How full a session's context was at its last reply, located from the
/// directory it runs in and its id. `None` when there is no such transcript or
/// no reply in it yet.
pub async fn read_context_use(home: &Path, cwd: &str, session_id: &str) -> Option<ContextUse> {
    let file = session_path(home, &cc_project_dir_for(cwd), session_id).ok()?;
    blocking(move || {
        let bytes = fs::metadata(&file).ok()?.len();
        let read = |max| parse_context_use(&read_tail(&file, bytes, max).ok()?);
        let found = read(CONTEXT_TAIL_BYTES);
        if found.is_some() || bytes <= CONTEXT_TAIL_BYTES {
            return found;
        }
        read(ACTIVITY_TAIL_BYTES)
    })
    .await
    .ok()
    .flatten()
}

/// The recent activity of one session, located from the directory it runs in
/// and its id. `None` when no such transcript exists, or the identifiers are
/// unusable.
pub async fn read_session_activity_by_id(
    home: &Path,
    cwd: &str,
    session_id: &str,
    prompt_limit: usize,
) -> io::Result<Option<RecentActivity>> {
    let project_dir = cc_project_dir_for(cwd);
    let Ok(file) = session_path(home, &project_dir, session_id) else {
        return Ok(None);
    };
    blocking(move || {
        let Ok(meta) = fs::metadata(&file) else {
            return Ok(None);
        };
        read_tail_activity(&file, meta.len(), prompt_limit).map(Some)
    })
    .await
    .and_then(|result| result)
}

pub async fn list_plans(home: &Path) -> io::Result<Vec<PlanInfo>> {
    let dir = plans_dir(home);
    blocking(move || {
        let mut plans: Vec<PlanInfo> = names_ending(&dir, ".md")
            .into_iter()
            .filter_map(|name| {
                // A plan that can't be read is left out of the list.
                let path = dir.join(&name);
                let meta = fs::metadata(&path).ok()?;
                let title = plan_title_of(&path).ok()?;
                Some(PlanInfo {
                    updated_at: meta.modified().ok()?.into(),
                    size: meta.len(),
                    title,
                    name,
                })
            })
            .collect();
        plans.sort_by_key(|p| std::cmp::Reverse(p.updated_at));
        plans
    })
    .await
}

/// A plan's first H1, reading only as far as it.
fn plan_title_of(path: &Path) -> io::Result<Option<String>> {
    let mut reader = open_lines(path)?;
    let mut line = Vec::new();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(None);
        }
        if line.last() == Some(&b'\n') {
            line.pop();
        }
        if let Some(title) = plan_heading(&String::from_utf8_lossy(&line)) {
            return Ok(Some(title));
        }
    }
}

pub async fn get_plan(home: &Path, name: &str) -> io::Result<String> {
    if !name.ends_with(".md") {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid plan"));
    }
    let file = child_of(&plans_dir(home), name)?;
    blocking(move || {
        let bytes = fs::read(file)?;
        Ok(String::from_utf8(bytes)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    })
    .await
    .and_then(|result| result)
}

/// Prompt history, newest first. `limit` is read as `slice(0, limit)` (see
/// [`parse_project_history`]). With a `project`, only that project's entries
/// among the newest 100,000 lines.
pub async fn recent_history(
    home: &Path,
    limit: i64,
    project: Option<&str>,
) -> io::Result<Vec<HistoryEntry>> {
    let file = home.join("history.jsonl");
    let project = project.filter(|p| !p.is_empty()).map(str::to_string);
    blocking(move || match open_lines(&file) {
        Ok(reader) => parse_project_history(reader, limit, project.as_deref()),
        // No history yet is an empty one.
        Err(_) => Vec::new(),
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_plain_components_only() {
        for ok in ["a", "A-b_c.1", ".", "-Users-me-proj", "a.jsonl"] {
            assert!(safe_name(ok), "{ok}");
        }
        for bad in [
            "", "..", "...", "a..b", "...x", "a/b", "a\\b", "/etc", "a b", "é", "a\0b", "a\n", "~",
        ] {
            assert!(!safe_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_child_stays_below_its_parent() {
        let parent = Path::new("/h/projects");
        assert_eq!(child_of(parent, "p").unwrap(), parent.join("p"));
        assert!(child_of(parent, "..").is_err());
        assert!(child_of(parent, "../x").is_err());
        assert!(child_of(parent, "/etc/passwd").is_err());
    }

    #[test]
    fn project_dirs_encode_every_character_outside_ascii_alphanumerics() {
        assert_eq!(
            cc_project_dir_for("/Users/me/dev/yarvis-workspaces/.repos/a_b"),
            "-Users-me-dev-yarvis-workspaces--repos-a-b"
        );
        // One hyphen per UTF-16 unit: an emoji is two, `é` one.
        assert_eq!(cc_project_dir_for("/é/😀"), "--".to_string() + "-" + "--");
    }
}
