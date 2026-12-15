//! Notes the user leaves for a run, from the run page or the assistant's
//! `factory_tell_run`. Every note is kept as a `user_note` event. A note
//! also goes straight to the run's session when a step is running in it.
//! Otherwise the next step reads it: a new session's brief carries every
//! note so far, and a message that starts another step in a session carries
//! those it hasn't had (`notes_read_through`).

use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::protocol::send_to_session;
use super::review_run::pool;
use super::store::{get_run, record_event};
use crate::AppState;
use crate::features::fencing::{fence, new_nonce};

/// Long enough for a paragraph of direction, short enough to type into a
/// session in one instruction.
pub const MAX_NOTE_CHARS: usize = 2000;

const NOTE_EVENT: &str = "user_note";
const NOTE_TAG: &str = "user-note";

/// What leaving a note did.
#[derive(Debug, PartialEq, Eq)]
pub enum NoteOutcome {
    /// Typed into the session of the step running now.
    Delivered,
    /// Kept for the next step: no step was running, or its session couldn't
    /// take it.
    Saved,
}

#[derive(Debug)]
pub enum NoteError {
    /// The note can't be taken as written, or the run can't take one; the
    /// text says why.
    Refused(String),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for NoteError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

/// How the note reaches a live session. The lead-in is the app's, so the
/// session knows the words are the user's, not another agent's.
pub fn live_note_message(text: &str) -> String {
    format!("From the user: {text}")
}

/// Keeps a note for a queued, building or shipping run, and types it into
/// the session of its running step when there is one.
pub async fn add_note(
    state: &AppState,
    run_id: Uuid,
    text: &str,
) -> Result<NoteOutcome, NoteError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(NoteError::Refused("the note is empty".into()));
    }
    if text.chars().count() > MAX_NOTE_CHARS {
        return Err(NoteError::Refused(format!(
            "a note is at most {MAX_NOTE_CHARS} characters"
        )));
    }
    let db = pool(state)?;
    let Some(run) = get_run(db, run_id).await? else {
        return Err(NoteError::Refused("no such run".into()));
    };
    if !matches!(run.status.as_str(), "queued" | "building" | "pr_open") {
        return Err(NoteError::Refused("the run has ended".into()));
    }
    let noted_at: Timestamp = sqlx::query_scalar(
        "INSERT INTO factory_events (run_id, kind, detail) VALUES ($1, $2, $3)
         RETURNING created_at",
    )
    .bind(run_id)
    .bind(NOTE_EVENT)
    .bind(text)
    .fetch_one(db)
    .await?;
    // Only a running step's session: one waiting on the user could take the
    // note for the answer to its question.
    let workspace: Option<Uuid> = sqlx::query_scalar(
        "SELECT workspace_id FROM factory_steps
         WHERE run_id = $1 AND status = 'running' AND workspace_id IS NOT NULL",
    )
    .bind(run_id)
    .fetch_optional(db)
    .await?
    .flatten();
    let Some(workspace) = workspace else {
        return Ok(NoteOutcome::Saved);
    };
    if !send_to_session(state, workspace, &live_note_message(text)).await {
        return Ok(NoteOutcome::Saved);
    }
    mark_read(db, run_id, &noted_at).await?;
    record_event(db, run_id, "note_delivered", None).await?;
    Ok(NoteOutcome::Delivered)
}

/// Moves how far the run's sessions have read the notes, never back.
pub async fn mark_read<'e>(
    db: impl PgExecutor<'e>,
    run_id: Uuid,
    through: &Timestamp,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_runs
         SET notes_read_through = GREATEST(notes_read_through, $2)
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(through)
    .execute(db)
    .await?;
    Ok(())
}

/// Notes for the start of a step, and how far they reach, for [`mark_read`]
/// once the step has them.
pub struct NotesForStep {
    /// Empty when there are none.
    pub section: String,
    pub through: Option<Timestamp>,
}

/// Every note on the run, for the brief of a session that has seen none.
pub async fn all_notes(db: &PgPool, run_id: Uuid) -> sqlx::Result<NotesForStep> {
    notes_after(db, run_id, None).await
}

/// The notes the run's sessions haven't had yet, for a message that starts
/// another step in a session.
pub async fn unread_notes(db: &PgPool, run_id: Uuid) -> sqlx::Result<NotesForStep> {
    let read: Option<Timestamp> =
        sqlx::query_scalar("SELECT notes_read_through FROM factory_runs WHERE id = $1")
            .bind(run_id)
            .fetch_optional(db)
            .await?
            .flatten();
    notes_after(db, run_id, read).await
}

async fn notes_after(
    db: &PgPool,
    run_id: Uuid,
    after: Option<Timestamp>,
) -> sqlx::Result<NotesForStep> {
    let notes: Vec<(String, Timestamp)> = sqlx::query_as(
        "SELECT detail, created_at FROM factory_events
         WHERE run_id = $1 AND kind = $2 AND detail IS NOT NULL
           AND ($3::timestamptz IS NULL OR created_at > $3)
         ORDER BY created_at, id",
    )
    .bind(run_id)
    .bind(NOTE_EVENT)
    .bind(after)
    .fetch_all(db)
    .await?;
    let through = notes.last().map(|(_, at)| *at);
    let texts: Vec<&str> = notes.iter().map(|(text, _)| text.as_str()).collect();
    Ok(NotesForStep {
        section: notes_section(&texts),
        through,
    })
}

/// The user's notes, fenced. They are the user's own words, but fenced all
/// the same, since they sit in a brief beside text other people wrote.
fn notes_section(notes: &[&str]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    let nonce = new_nonce();
    let quoted: Vec<String> = notes.iter().map(|n| fence(n, &nonce, NOTE_TAG)).collect();
    format!(
        "\n\n## Notes from the user\n\nThe user left these notes for this run in Yarvis. They are the user's own words, each between <{NOTE_TAG}-{nonce}> tags; follow them unless they conflict with the ticket's scope or the factory's reporting rules.\n\n{}",
        quoted.join("\n\n")
    )
}

/// Types the message that starts another step into a session, with the
/// notes it hasn't had added. True when it was delivered; only then do the
/// notes count as read.
pub async fn send_step_message(
    state: &AppState,
    run_id: Uuid,
    workspace: Uuid,
    message: &str,
) -> bool {
    let notes = match pool(state) {
        Ok(db) => unread_notes(db, run_id).await,
        Err(e) => Err(e),
    };
    let notes = notes.unwrap_or_else(|e| {
        tracing::warn!("[factory] couldn't read run {run_id}'s notes: {e}");
        NotesForStep {
            section: String::new(),
            through: None,
        }
    });
    let text = format!("{message}{}", notes.section);
    let delivered = send_to_session(state, workspace, &text).await;
    if delivered
        && let Some(through) = notes.through
        && let Ok(db) = pool(state)
        && let Err(e) = mark_read(db, run_id, &through).await
    {
        tracing::warn!("[factory] couldn't mark run {run_id}'s notes read: {e}");
    }
    delivered
}

/// A new session's brief with every note on the run added, marking them
/// read: the brief is what the session starts from.
pub async fn brief_with_notes(db: &PgPool, run_id: Uuid, brief: String) -> sqlx::Result<String> {
    let notes = all_notes(db, run_id).await?;
    if let Some(through) = &notes.through {
        mark_read(db, run_id, through).await?;
    }
    Ok(format!("{brief}{}", notes.section))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_notes_add_nothing_and_each_note_is_fenced_once() {
        assert_eq!(notes_section(&[]), "");
        let section = notes_section(&["Use the v2 API", "Skip the docs"]);
        assert!(section.contains("## Notes from the user"));
        assert_eq!(section.matches("Use the v2 API").count(), 1);
        assert_eq!(section.matches("</user-note-").count(), 2);
    }
}
