//! Notes the user leaves for a run, from the run page or the assistant's
//! `factory_tell_run`. Every note is kept as a `user_note` event.
//!
//! A note reaches a session one of three ways:
//! - straight away, when the run's planner or builder is working on a step
//!   and that step has no question open ([`add_note`]);
//! - in the brief of a new planner or builder session, which carries every
//!   note so far ([`brief_with_notes`]);
//! - with the message that starts another step in an existing session, which
//!   carries the notes it hasn't had ([`send_step_message`]).
//!
//! `notes_read_through` records how far the run's sessions have been given
//! the notes. It moves only once a send was delivered or a step started from
//! a brief, so a failed send leaves its notes for the next one. A note no
//! later step picks up, say because the PR passes review and ships, stays
//! undelivered, and the run's page says so ([`unread_note_ids`]).

use std::future::Future;

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::protocol::send_to_session;
use super::review_run::pool;
use super::steps::lock_run;
use super::store::{lock_and_get_run, record_event};
use crate::AppState;
use crate::features::fencing::{fence, new_nonce};

/// Long enough for a paragraph of direction, short enough to type into a
/// session in one instruction. The run page's box uses the same limit.
pub const MAX_NOTE_CHARS: usize = 2000;

/// What the assistant hears when a note was kept rather than delivered.
pub const NOTE_SAVED: &str = "Saved on the run. The next step that talks to the planner's or builder's session will read it. If no such step comes (say, the PR passes review and ships), the note is never delivered, and the run's page marks it undelivered.";

const NOTE_EVENT: &str = "user_note";
const NOTE_TAG: &str = "user-note";

/// What leaving a note did.
#[derive(Debug, PartialEq, Eq)]
pub enum NoteOutcome {
    /// Typed into the session of the step working now.
    Delivered,
    /// Kept for the next step: no session could take it now.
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

/// Keeps a note for a queued, building or shipping run, and types it into
/// the working session when there is one.
pub async fn add_note(
    state: &AppState,
    run_id: Uuid,
    text: &str,
) -> Result<NoteOutcome, NoteError> {
    add_note_with(state, run_id, text, |workspace, message| async move {
        send_to_session(state, workspace, &message).await
    })
    .await
}

/// [`add_note`], typing through `send`. Tests pass a sender that records
/// what it was given, since no session runs there.
pub async fn add_note_with<F, Fut>(
    state: &AppState,
    run_id: Uuid,
    text: &str,
    send: F,
) -> Result<NoteOutcome, NoteError>
where
    F: FnOnce(Uuid, String) -> Fut,
    Fut: Future<Output = bool>,
{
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
    // Held through the send, so the step can't end or ask a question
    // between choosing its session and typing into it.
    let mut tx = db.begin().await?;
    let Some(run) = lock_and_get_run(&mut tx, run_id).await? else {
        return Err(NoteError::Refused("no such run".into()));
    };
    if !matches!(run.status.as_str(), "queued" | "building" | "pr_open") {
        return Err(NoteError::Refused("the run has ended".into()));
    }
    record_event(&mut *tx, run_id, NOTE_EVENT, Some(text)).await?;
    let delivered = match live_session(&mut tx, run_id).await? {
        Some(workspace) => deliver_unread(&mut tx, run_id, workspace, None, send).await?,
        None => false,
    };
    tx.commit().await?;
    Ok(if delivered {
        NoteOutcome::Delivered
    } else {
        NoteOutcome::Saved
    })
}

/// The workspace of a step whose own session is working with no question
/// open: a refine or a build, never a review, which runs apart from the
/// session it shares a workspace with. A step with an open question could
/// take the note for its answer.
async fn live_session(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT s.workspace_id FROM factory_steps s
         WHERE s.run_id = $1 AND s.status = 'running'
           AND s.session_key IS NOT NULL AND s.workspace_id IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM factory_requests q
                           WHERE q.step_id = s.id AND q.status = 'open')",
    )
    .bind(run_id)
    .fetch_optional(conn)
    .await
    .map(Option::flatten)
}

/// Types `message` into the session that starts another step, with the
/// notes it hasn't had. True when it was delivered; only then do the notes
/// count as read.
pub async fn send_step_message(
    state: &AppState,
    run_id: Uuid,
    workspace: Uuid,
    message: &str,
) -> bool {
    send_step_message_with(
        state,
        run_id,
        workspace,
        message,
        |workspace, text| async move { send_to_session(state, workspace, &text).await },
    )
    .await
}

/// [`send_step_message`], typing through `send`.
pub async fn send_step_message_with<F, Fut>(
    state: &AppState,
    run_id: Uuid,
    workspace: Uuid,
    message: &str,
    send: F,
) -> bool
where
    F: FnOnce(Uuid, String) -> Fut,
    Fut: Future<Output = bool>,
{
    let begun = async {
        let mut tx = pool(state)?.begin().await?;
        lock_run(&mut tx, run_id).await?;
        let notes = unread(&mut tx, run_id).await?;
        Ok::<_, sqlx::Error>((tx, notes))
    }
    .await;
    let (mut tx, notes) = match begun {
        Ok(begun) => begun,
        Err(e) => {
            // The step has started, so its message still goes, without notes.
            tracing::warn!("[factory] couldn't read run {run_id}'s notes: {e}");
            return send(workspace, message.to_string()).await;
        }
    };
    let delivered = send_notes(&mut tx, run_id, workspace, Some(message), notes, send).await;
    if let Err(e) = tx.commit().await {
        tracing::warn!("[factory] couldn't record run {run_id}'s notes as read: {e}");
    }
    delivered
}

/// A new session's brief with every note on the run added, and how far the
/// notes reach. Pass that to [`notes_started`] once the step has started, so
/// a brief that never reached a session marks nothing read.
pub async fn brief_with_notes(
    db: &PgPool,
    run_id: Uuid,
    brief: String,
) -> sqlx::Result<(String, Option<Timestamp>)> {
    let mut conn = db.acquire().await?;
    let notes = notes_after(&mut conn, run_id, None).await?;
    let section = if notes.texts.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Notes from the user\n\n{}",
            notes_block(&notes.texts)
        )
    };
    Ok((format!("{brief}{section}"), notes.through))
}

/// Marks the notes a started step's brief carried as read, then types in any
/// left since the brief was written. A session still starting up can't take
/// them yet; they wait for the next step.
pub async fn notes_started(
    state: &AppState,
    run_id: Uuid,
    workspace: Uuid,
    through: Option<Timestamp>,
) {
    let result = async {
        let mut tx = pool(state)?.begin().await?;
        lock_run(&mut tx, run_id).await?;
        if let Some(through) = through {
            mark_read(&mut tx, run_id, through).await?;
        }
        let send = |workspace, message: String| async move {
            send_to_session(state, workspace, &message).await
        };
        deliver_unread(&mut tx, run_id, workspace, None, send).await?;
        tx.commit().await
    }
    .await;
    if let Err(e) = result {
        tracing::warn!("[factory] couldn't record run {run_id}'s notes: {e}");
    }
}

/// The run's notes no session has been given, by event id, for the run
/// page's "not delivered" mark.
pub async fn unread_note_ids(db: &PgPool, run_id: Uuid) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT e.id FROM factory_events e JOIN factory_runs f ON f.id = e.run_id
         WHERE e.run_id = $1 AND e.kind = $2
           AND (f.notes_read_through IS NULL OR e.created_at > f.notes_read_through)
         ORDER BY e.created_at, e.id",
    )
    .bind(run_id)
    .bind(NOTE_EVENT)
    .fetch_all(db)
    .await
}

/// The notes after the run's read mark, as one fenced block; empty when
/// there are none.
pub async fn unread_notes(db: &PgPool, run_id: Uuid) -> sqlx::Result<String> {
    let mut conn = db.acquire().await?;
    let notes = unread(&mut conn, run_id).await?;
    Ok(if notes.texts.is_empty() {
        String::new()
    } else {
        notes_block(&notes.texts)
    })
}

/// Notes, oldest first, and when the newest was left.
struct Notes {
    texts: Vec<String>,
    through: Option<Timestamp>,
}

async fn unread(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<Notes> {
    let read: Option<Timestamp> =
        sqlx::query_scalar("SELECT notes_read_through FROM factory_runs WHERE id = $1")
            .bind(run_id)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
    notes_after(conn, run_id, read).await
}

async fn notes_after(
    conn: &mut PgConnection,
    run_id: Uuid,
    after: Option<Timestamp>,
) -> sqlx::Result<Notes> {
    let rows: Vec<(String, Timestamp)> = sqlx::query_as(
        "SELECT detail, created_at FROM factory_events
         WHERE run_id = $1 AND kind = $2 AND detail IS NOT NULL
           AND ($3::timestamptz IS NULL OR created_at > $3)
         ORDER BY created_at, id",
    )
    .bind(run_id)
    .bind(NOTE_EVENT)
    .bind(after)
    .fetch_all(conn)
    .await?;
    Ok(Notes {
        through: rows.last().map(|(_, at)| *at),
        texts: rows.into_iter().map(|(text, _)| text).collect(),
    })
}

/// Types the unread notes into `workspace`, after `message` when there is
/// one. The caller holds the run lock. Errors come only before the send.
async fn deliver_unread<F, Fut>(
    conn: &mut PgConnection,
    run_id: Uuid,
    workspace: Uuid,
    message: Option<&str>,
    send: F,
) -> sqlx::Result<bool>
where
    F: FnOnce(Uuid, String) -> Fut,
    Fut: Future<Output = bool>,
{
    let notes = unread(conn, run_id).await?;
    Ok(send_notes(conn, run_id, workspace, message, notes, send).await)
}

/// Sends `message` with `notes`, or the notes alone after the app's
/// "From the user:" lead-in, and marks them read once delivered. Nothing to
/// send is not a delivery.
async fn send_notes<F, Fut>(
    conn: &mut PgConnection,
    run_id: Uuid,
    workspace: Uuid,
    message: Option<&str>,
    notes: Notes,
    send: F,
) -> bool
where
    F: FnOnce(Uuid, String) -> Fut,
    Fut: Future<Output = bool>,
{
    let text = match (message, notes.texts.is_empty()) {
        (Some(message), true) => message.to_string(),
        (Some(message), false) => format!("{message}\n\n{}", notes_block(&notes.texts)),
        (None, false) => format!("From the user: {}", notes_block(&notes.texts)),
        (None, true) => return false,
    };
    if !send(workspace, text).await {
        return false;
    }
    if let Some(through) = notes.through {
        let recorded = async {
            mark_read(&mut *conn, run_id, through).await?;
            record_event(&mut *conn, run_id, "note_delivered", None).await
        }
        .await;
        if let Err(e) = recorded {
            tracing::warn!("[factory] couldn't record run {run_id}'s notes as read: {e}");
        }
    }
    true
}

/// Moves how far the run's sessions have read the notes, never back.
async fn mark_read(conn: &mut PgConnection, run_id: Uuid, through: Timestamp) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_runs
         SET notes_read_through = GREATEST(notes_read_through, $2)
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(through)
    .execute(conn)
    .await?;
    Ok(())
}

/// The user's notes, fenced. They are the user's own words, but fenced all
/// the same, since they sit beside text other people wrote.
fn notes_block(notes: &[String]) -> String {
    let nonce = new_nonce();
    let quoted: Vec<String> = notes.iter().map(|n| fence(n, &nonce, NOTE_TAG)).collect();
    format!(
        "The user left these notes for this run in Yarvis, each between <{NOTE_TAG}-{nonce}> tags. They are the user's own words: follow them unless they conflict with the ticket's scope or the factory's reporting rules.\n\n{}",
        quoted.join("\n\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_note_is_fenced_once_under_the_scope_rule() {
        let block = notes_block(&["Use the v2 API".into(), "Skip the docs".into()]);
        assert!(block.contains("the ticket's scope or the factory's reporting rules"));
        assert_eq!(block.matches("Use the v2 API").count(), 1);
        assert_eq!(block.matches("</user-note-").count(), 2);
    }
}
