//! Nightly digest of the Claude Code sessions run on this machine.
//!
//! The transcripts under `~/.claude/projects` are the fullest record of what
//! the user did, including the reasoning and the corrections they gave an
//! agent, which no event log captures. This reads the ones that are new or
//! have grown since the last sweep and writes each as a `session-summary`.
//! When a session held guidance about how an agent should behave, that goes
//! in a separate `agent-feedback` memory, so it can surface again in a later
//! session instead of staying buried in one transcript.
//!
//! Runs before the day rollup so its summaries are part of the day's
//! material. Off until the user opts in: see the consent gate in the job.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::config::get_job_config;
use super::digest_scope::WorkspaceFolders;
use super::schedule::daily_at;
use super::scheduler::{JobContext, JobDefinition, JobLane, JobResult};
use crate::features::agents::run::{RunSpecialist, run_specialist};
use crate::features::cc::{
    TranscriptEntry, get_transcript, list_projects, list_session_files, session_cwd,
};
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::memory::MemoryKind;
use crate::features::memory::embedder::{Embedder, choose_embedder};
use crate::features::memory::store::{MemoryStore, MemoryWrite};
use crate::features::offload::harness::HANDOFF_LEAD;

/// Transcript modification times are fractional on APFS and the column is
/// an integer. Both the write and the "unchanged since the last sweep" check
/// go through this: a stored integer never equals a raw fractional mtime, so
/// every session would look grown and be re-summarized nightly.
///
/// Floor, not round, so the stamp is never later than the file: a stamp in
/// the future would make a session that did grow look unchanged.
fn mtime_stamp(mtime_ms: f64) -> i64 {
    mtime_ms.floor() as i64
}

/// Sessions summarized per run, newest first.
const MAX_RECENT_PER_RUN: usize = 12;

/// Then this many more, oldest first. Newest first alone would never reach an
/// old session on days with a full batch of new ones, and Claude Code deletes
/// old transcripts (after 30 days by default).
const MAX_BACKLOG_PER_RUN: usize = 12;

/// No summary starts after this long, so the last one ends within [`LEASE`].
const START_WINDOW: Duration = Duration::from_secs(25 * 60);

/// Ceiling on a digested section. The answer is model-composed from an
/// untrusted transcript, and the `agent-feedback` section becomes a memory
/// the chat agent reads as guidance about its own behaviour, so its size is
/// bounded here rather than trusting the prompt to have been followed.
const MAX_SECTION_CHARS: usize = 2_000;

/// A transcript shorter than this was an aborted session, not work.
const MIN_TRANSCRIPT_CHARS: usize = 400;

/// Cap on transcript text handed to the summarizer, in characters.
const MAX_TRANSCRIPT_CHARS: usize = 20_000;

/// How long a crashed sweep blocks the next one. A live one renews it.
const LEASE: Duration = Duration::from_secs(30 * 60);

/// A transcript as material. Tool traffic is already reduced to markers by
/// the transcript parser, so this keeps the turns and drops the empty ones.
pub fn transcript_material(entries: &[TranscriptEntry]) -> String {
    let joined = entries
        .iter()
        .filter(|entry| !entry.text.trim().is_empty())
        .map(|entry| format!("{}: {}", entry.role, entry.text.trim()))
        .collect::<Vec<_>>()
        .join("\n\n");
    let count = joined.chars().count();
    if count <= MAX_TRANSCRIPT_CHARS {
        return joined;
    }
    // Keep both ends: the opening states the task, the end holds the outcome
    // and whatever the user said last, which is where corrections live.
    let half = MAX_TRANSCRIPT_CHARS / 2;
    let head: String = joined.chars().take(half).collect();
    let tail: String = joined.chars().skip(count - half).collect();
    format!("{head}\n\n…(middle omitted)…\n\n{tail}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDigest {
    pub work: String,
    pub decisions: Option<String>,
    pub feedback: Option<String>,
}

/// A section label at the start of the answer or of a line.
static SECTION_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|\n)\s*(WORK|DECISIONS|FEEDBACK):").expect("a valid pattern")
});

static NONE_ANSWER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^none\.?$").expect("a valid pattern"));

fn first_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Splits the summarizer's answer into its three labelled sections. The
/// prompt asks for the labels, but a model can still answer in prose; then
/// the whole answer is the work section, which beats dropping the digest.
pub fn parse_session_digest(text: &str) -> SessionDigest {
    let trimmed = text.trim();
    let headers: Vec<(usize, usize, String)> = SECTION_HEADER
        .captures_iter(trimmed)
        .map(|c| {
            let whole = c.get(0).expect("the whole match");
            (whole.start(), whole.end(), c[1].to_ascii_uppercase())
        })
        .collect();
    let section = |name: &str| -> Option<String> {
        let at = headers.iter().position(|(_, _, n)| n == name)?;
        let start = headers[at].1;
        let end = headers.get(at + 1).map_or(trimmed.len(), |next| next.0);
        let body = trimmed[start..end].trim();
        if body.is_empty() || NONE_ANSWER.is_match(body) {
            return None;
        }
        Some(first_chars(body, MAX_SECTION_CHARS))
    };
    SessionDigest {
        work: section("WORK").unwrap_or_else(|| first_chars(trimmed, MAX_SECTION_CHARS * 2)),
        decisions: section("DECISIONS"),
        feedback: section("FEEDBACK"),
    }
}

struct Candidate {
    project_dir: String,
    session_id: String,
    mtime_ms: f64,
}

/// Takes the next session to summarize from `queue`, which is newest first.
/// `None` once the run's share is used up.
fn next_candidate(queue: &mut VecDeque<Candidate>, summarized: usize) -> Option<Candidate> {
    if summarized < MAX_RECENT_PER_RUN {
        queue.pop_front()
    } else if summarized < MAX_RECENT_PER_RUN + MAX_BACKLOG_PER_RUN {
        queue.pop_back()
    } else {
        None
    }
}

async fn ran_in(
    folders: &WorkspaceFolders,
    home: &Path,
    project_dir: &str,
    session_id: &str,
) -> bool {
    session_cwd(home, project_dir, session_id)
        .await
        .is_some_and(|cwd| folders.contains(Path::new(&cwd)))
}

/// Whether a model wrote the session's task. The digest reads user turns as
/// the user's instructions, and nobody typed any here.
fn is_offloaded_task(entries: &[TranscriptEntry]) -> bool {
    entries
        .iter()
        .find(|entry| entry.role == "user")
        .is_some_and(|entry| entry.text.trim_start().starts_with(HANDOFF_LEAD))
}

fn cc_session_digest_job() -> JobDefinition {
    JobDefinition {
        name: "cc-session-digest".into(),
        description: "Overnight, summarize new or extended Claude Code sessions into memories, including any feedback about how the agent should behave.".into(),
        // An hour before the day rollup, so the day summary can include these.
        schedule: daily_at(2),
        lease: Some(LEASE),
        lane: JobLane::Memory,
        run: Arc::new(|ctx| Box::pin(digest_sessions(ctx))),
    }
}

fn skipped(detail: &str) -> JobResult {
    JobResult {
        skipped: true,
        detail: Some(detail.into()),
        ..Default::default()
    }
}

async fn digest_sessions(ctx: JobContext) -> Result<JobResult, String> {
    // Consent gate. This is the one job that sends local data to an LLM
    // provider (transcripts hold whatever was pasted into a session), so it
    // does nothing until the user turns it on and names the projects it may
    // read, or chooses all Yarvis workspaces. An empty allowlist means none,
    // not all.
    let config = get_job_config(&ctx.state.settings)
        .await
        .map_err(|e| e.to_string())?;
    if !config.cc_digest_enabled {
        return Ok(skipped("transcript digest is off (Settings → Assistant)"));
    }
    if config.cc_digest_project_dirs.is_empty() && !config.cc_digest_all_workspaces {
        return Ok(skipped(
            "no project directories are allowed for the digest yet",
        ));
    }
    let allowed: HashSet<&str> = config
        .cc_digest_project_dirs
        .iter()
        .map(String::as_str)
        .collect();
    let db = ctx.state.db.pool().map_err(|e| e.to_string())?.clone();
    let home = ctx.state.claude_home.clone();
    let workspaces = if config.cc_digest_all_workspaces {
        let folders = WorkspaceFolders::load(&db, ctx.state.workspaces.root())
            .await
            .map_err(|e| e.to_string())?;
        Some(folders)
    } else {
        None
    };

    let seen: HashMap<String, i64> =
        sqlx::query_as("SELECT session_id, source_mtime_ms FROM cc_session_digests")
            .fetch_all(&db)
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();

    let mut candidates = Vec::new();
    let projects = list_projects(&home).await.map_err(|e| e.to_string())?;
    for project in projects {
        let listed = allowed.contains(project.dir.as_str());
        // The folders to check a session against, when its project isn't listed.
        let folders = match &workspaces {
            _ if listed => None,
            Some(folders) => Some(folders),
            None => continue,
        };
        let files = match list_session_files(&home, &project.dir).await {
            Ok(files) => files,
            Err(e) if listed => return Err(e.to_string()),
            // Not a folder the user named, so it can't cost them the run.
            Err(_) => continue,
        };
        for file in files {
            // Re-summarize a session that grew: a resumed session's later half
            // is often where the work landed.
            if seen
                .get(&file.session_id)
                .is_some_and(|&previous| previous >= mtime_stamp(file.mtime_ms))
            {
                continue;
            }
            // Asked of each session: two directories can share a project name.
            if let Some(folders) = folders
                && !ran_in(folders, &home, &project.dir, &file.session_id).await
            {
                continue;
            }
            candidates.push(Candidate {
                project_dir: project.dir.clone(),
                session_id: file.session_id,
                mtime_ms: file.mtime_ms,
            });
        }
    }
    if candidates.is_empty() {
        return Ok(skipped("no new sessions"));
    }

    candidates.sort_by(|a, b| b.mtime_ms.total_cmp(&a.mtime_ms));
    let mut queue = VecDeque::from(candidates);
    let started = Instant::now();
    let store = MemoryStore::new(db.clone());
    // Chosen on the first write, so a sweep of short sessions needs none.
    let mut embedder: Option<Embedder> = None;
    // Skipped sessions cost no model call, so they don't count as summarized.
    let (mut summarized, mut written, mut skipped_count) = (0, 0, 0);

    while started.elapsed() < START_WINDOW
        && let Some(candidate) = next_candidate(&mut queue, summarized)
    {
        let candidate = &candidate;
        let entries = get_transcript(&home, &candidate.project_dir, &candidate.session_id)
            .await
            .unwrap_or_default();
        let material = transcript_material(&entries);
        if material.chars().count() < MIN_TRANSCRIPT_CHARS || is_offloaded_task(&entries) {
            // Recorded as digested anyway: an abandoned transcript won't grow,
            // and re-reading it every night costs a file read for nothing.
            match record_digest(&db, candidate, entries.len(), None).await {
                Ok(()) => {}
                Err(e) => tracing::error!(
                    "[jobs] could not digest session {}: {e}",
                    candidate.session_id
                ),
            }
            skipped_count += 1;
            continue;
        }
        summarized += 1;
        match digest_one(
            &ctx,
            &db,
            &store,
            &mut embedder,
            candidate,
            &entries,
            material,
        )
        .await
        {
            Ok(true) => written += 1,
            Ok(false) => skipped_count += 1,
            Err(e) => {
                // One unreadable transcript or one summarizer failure must not
                // cost the rest of the night's batch. No digest row is written,
                // so it is retried tomorrow.
                tracing::error!(
                    "[jobs] could not digest session {}: {e}",
                    candidate.session_id
                );
                skipped_count += 1;
            }
        }
    }

    let remaining = queue.len();
    let mut detail = format!("digested {written} session(s), skipped {skipped_count}");
    if remaining > 0 {
        detail.push_str(&format!(", {remaining} left for tomorrow"));
    }
    Ok(JobResult {
        detail: Some(detail),
        ..Default::default()
    })
}

/// Summarizes one session. `Ok(false)` when the summarizer had nothing to say.
async fn digest_one(
    ctx: &JobContext,
    db: &PgPool,
    store: &MemoryStore,
    embedder: &mut Option<Embedder>,
    candidate: &Candidate,
    entries: &[TranscriptEntry],
    material: String,
) -> Result<bool, String> {
    let mut request = RunSpecialist::new(
        "session-summarizer",
        [
            format!(
                "Summarize this Claude Code session (project {}).",
                candidate.project_dir
            )
            .as_str(),
            "Answer with exactly three sections, each on its own line and labelled:",
            "WORK: what the session worked on and where it got to.",
            "DECISIONS: choices made and why, or 'none'.",
            "FEEDBACK: instructions the user gave about how the agent should behave in future, or 'none'.",
        ]
        .join(" "),
    );
    request.material = Some(material);
    let run = run_specialist(&ctx.state, request).await?;
    let digest = parse_session_digest(&run.text);
    if digest.work.trim().is_empty() {
        // Recorded, or it would take a place in every run from now on.
        record_digest(db, candidate, entries.len(), None)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(false);
    }

    let embedder = match embedder {
        Some(embedder) => embedder,
        None => embedder.insert(
            choose_embedder(&ctx.state)
                .await
                .map_err(|e| e.to_string())?,
        ),
    };
    let source_ref = json!({
        "type": "cc-session",
        "projectDir": candidate.project_dir,
        "sessionId": candidate.session_id,
    });
    let content = match &digest.decisions {
        Some(decisions) => format!("{}\n\nDecisions: {decisions}", digest.work),
        None => digest.work.clone(),
    };
    let summary = store
        .add(
            embedder,
            &content,
            MemoryWrite {
                kind: Some(MemoryKind::SessionSummary),
                source_ref: Some(source_ref.clone()),
                valid_from: Some(last_written(candidate)),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    if let Some(feedback) = &digest.feedback {
        // Stored on its own so it can be recalled as guidance in its own
        // right, not only as part of one session's story.
        store
            .add(
                embedder,
                feedback,
                MemoryWrite {
                    kind: Some(MemoryKind::AgentFeedback),
                    source_ref: Some(source_ref),
                    valid_from: Some(last_written(candidate)),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| e.to_string())?;
    }
    record_digest(db, candidate, entries.len(), Some(summary.id))
        .await
        .map_err(|e| e.to_string())?;
    emit_event(
        db,
        NewEvent {
            source: Some("jobs"),
            payload: Some(json!({
                "projectDir": candidate.project_dir,
                "sessionId": candidate.session_id,
                "memoryId": summary.id,
                "hadFeedback": digest.feedback.is_some(),
            })),
            ..NewEvent::new(EventType::CcSessionSummarized)
        },
    )
    .await;
    Ok(true)
}

/// When the session last wrote to its transcript, which can be weeks before
/// its digest. The day rollup files the summary under this day.
fn last_written(candidate: &Candidate) -> DateTime<Utc> {
    let now = Utc::now();
    DateTime::from_timestamp_millis(mtime_stamp(candidate.mtime_ms)).map_or(now, |t| t.min(now))
}

/// Marks a transcript digested at its current size.
async fn record_digest(
    db: &PgPool,
    candidate: &Candidate,
    entry_count: usize,
    memory_id: Option<Uuid>,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO cc_session_digests
           (session_id, project_dir, source_mtime_ms, entry_count, memory_id, updated_at)
         VALUES ($1, $2, $3, $4, $5, now())
         ON CONFLICT (session_id) DO UPDATE SET
           project_dir = excluded.project_dir,
           source_mtime_ms = excluded.source_mtime_ms,
           entry_count = excluded.entry_count,
           memory_id = excluded.memory_id,
           updated_at = excluded.updated_at",
    )
    .bind(&candidate.session_id)
    .bind(&candidate.project_dir)
    .bind(mtime_stamp(candidate.mtime_ms))
    .bind(i32::try_from(entry_count).unwrap_or(i32::MAX))
    .bind(memory_id)
    .execute(db)
    .await?;
    Ok(())
}

pub fn jobs() -> Vec<JobDefinition> {
    vec![cc_session_digest_job()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_run_takes_the_newest_sessions_then_the_oldest() {
        let mut queue: VecDeque<Candidate> = (0..40)
            .rev()
            .map(|day| Candidate {
                project_dir: "p".into(),
                session_id: day.to_string(),
                mtime_ms: f64::from(day),
            })
            .collect();
        let mut taken = Vec::new();
        while let Some(next) = next_candidate(&mut queue, taken.len()) {
            taken.push(next.mtime_ms as i32);
        }
        let expected: Vec<i32> = (28..40).rev().chain(0..12).collect();
        assert_eq!(taken, expected);
        assert_eq!(queue.len(), 16);
    }

    // session digest parsing

    #[test]
    fn splits_the_three_labelled_sections() {
        let digest = parse_session_digest(
            "WORK: Added the pgvector index.\n\
             DECISIONS: Kept 1536 dims because re-embedding is expensive.\n\
             FEEDBACK: Stop restating the code in comments.",
        );
        assert_eq!(digest.work, "Added the pgvector index.");
        assert!(digest.decisions.unwrap().contains("1536"));
        assert_eq!(
            digest.feedback.as_deref(),
            Some("Stop restating the code in comments.")
        );
    }

    #[test]
    fn keeps_a_multi_line_section_whole() {
        let digest = parse_session_digest("WORK: first line\nsecond line\nFEEDBACK: none");
        assert_eq!(digest.work, "first line\nsecond line");
        assert_eq!(digest.feedback, None);
    }

    #[test]
    fn takes_a_prose_answer_as_the_work_section() {
        let digest = parse_session_digest("  Just fixed a typo.  ");
        assert_eq!(digest.work, "Just fixed a typo.");
        assert_eq!(digest.decisions, None);
    }

    #[test]
    fn bounds_a_section_so_an_untrusted_transcript_cant_write_an_essay_as_guidance() {
        let digest = parse_session_digest(&format!("WORK: fine\nFEEDBACK: {}", "x".repeat(9_000)));
        assert!(digest.feedback.unwrap().chars().count() <= 2_000);
    }

    #[test]
    fn keeps_both_ends_of_a_transcript_too_long_to_send_whole() {
        let material = transcript_material(&[TranscriptEntry {
            role: "user".into(),
            text: format!("START {} END", "x".repeat(30_000)),
            timestamp: None,
        }]);
        assert!(material.contains("START"));
        assert!(material.contains("END"));
        assert!(material.contains("(middle omitted)"));
    }
}
