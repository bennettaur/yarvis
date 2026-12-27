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
//! `notes_read_through` records how far a session has been given the notes:
//! the planner's on the run, and each builder's on its ticket. It moves only
//! once a send was delivered or a step started from a brief, so a failed send
//! leaves its notes for the next one. A note no later step picks up, say
//! because the PR passes review and ships, stays undelivered, and the run's
//! page says so ([`unread_note_ids`]).

use std::future::Future;

use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::protocol::send_to_session;
use super::review_run::pool;
use super::steps::lock_run;
use super::store::{insert_event, lock_and_get_run};
use crate::AppState;
use crate::features::fencing::{fence, new_nonce};

/// Long enough for a paragraph of direction, short enough to type into a
/// session in one instruction. The run page's box uses the same limit.
pub const MAX_NOTE_CHARS: usize = 2000;

/// What the assistant hears when a note was kept rather than delivered.
pub const NOTE_SAVED: &str = "Saved on the run. The next step that talks to the planner's or builder's session will read it. If no such step comes (say, the PR passes review and ships), the note is never delivered, and the run's page marks it undelivered.";

pub(super) const NOTE_EVENT: &str = "user_note";
const NOTE_TAG: &str = "user-note";

/// What leaving a note did.
#[derive(Debug, PartialEq, Eq)]
pub enum NoteOutcome {
    /// Typed into at least one session working now.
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
/// every session working now: the planner's, or each ticket's builder's.
/// Delivered only when every builder at work has it.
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
    mut send: F,
) -> Result<NoteOutcome, NoteError>
where
    F: FnMut(Uuid, String) -> Fut,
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
    // The note is committed before any send, so a failure recording the
    // delivery can't lose a note the session already has.
    let mut tx = db.begin().await?;
    let Some(run) = lock_and_get_run(&mut tx, run_id).await? else {
        return Err(NoteError::Refused("no such run".into()));
    };
    if !matches!(run.status.as_str(), "queued" | "building" | "pr_open") {
        return Err(NoteError::Refused("the run has ended".into()));
    }
    insert_note(&mut tx, run_id, text).await?;
    tx.commit().await?;

    // Held through the send, so the step can't end or ask a question
    // between choosing its session and typing into it.
    let mut tx = db.begin().await?;
    lock_run(&mut tx, run_id).await?;
    let sessions = live_sessions(&mut tx, run_id).await?;
    let any = !sessions.is_empty();
    for workspace in sessions {
        deliver_unread(&mut tx, run_id, workspace, None, &mut send).await?;
    }
    tx.commit().await?;
    // A builder with a question open wasn't sent it, so the marks decide.
    Ok(if any && unread_note_ids(db, run_id).await?.is_empty() {
        NoteOutcome::Delivered
    } else {
        NoteOutcome::Saved
    })
}

/// Keeps a note as a `user_note` event. The caller holds the run lock.
/// Stamped with the clock rather than the transaction's start, so a note
/// can't sort before a read mark a send set while this waited for the lock.
async fn insert_note(conn: &mut PgConnection, run_id: Uuid, text: &str) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO factory_events (run_id, kind, detail, created_at)
         VALUES ($1, $2, $3, clock_timestamp())",
    )
    .bind(run_id)
    .bind(NOTE_EVENT)
    .bind(text)
    .execute(conn)
    .await?;
    Ok(())
}

/// The workspaces of steps whose own session is working with no question
/// open: a refine or a build, never a review, which runs apart from the
/// session it shares a workspace with. A step with an open question could
/// take the note for its answer, and one still waiting for its opening
/// message would get the note ahead of it.
async fn live_sessions(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT s.workspace_id FROM factory_steps s
         WHERE s.run_id = $1 AND s.status = 'running' AND NOT s.awaiting_message
           AND s.session_key IS NOT NULL AND s.workspace_id IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM factory_requests q
                           WHERE q.step_id = s.id AND q.status = 'open')
         ORDER BY s.created_at, s.id",
    )
    .bind(run_id)
    .fetch_all(conn)
    .await
}

/// Lets live notes reach the running step in `workspace` again, once its
/// opening message has gone, delivered or not.
async fn message_sent(conn: &mut PgConnection, run_id: Uuid, workspace: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_steps SET awaiting_message = false
         WHERE run_id = $1 AND workspace_id = $2 AND status = 'running' AND awaiting_message",
    )
    .bind(run_id)
    .bind(workspace)
    .execute(conn)
    .await?;
    Ok(())
}

/// Types `message` into the session that starts another step, with the
/// notes it hasn't had. True when the message was delivered; notes count as
/// read only once a send carrying them was.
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
    mut send: F,
) -> bool
where
    F: FnMut(Uuid, String) -> Fut,
    Fut: Future<Output = bool>,
{
    let begun = async {
        let mut tx = pool(state)?.begin().await?;
        lock_run(&mut tx, run_id).await?;
        let notes = unread(&mut tx, run_id, workspace).await?;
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
    let finished = async {
        message_sent(&mut tx, run_id, workspace).await?;
        tx.commit().await
    }
    .await;
    if let Err(e) = finished {
        tracing::warn!("[factory] couldn't record run {run_id}'s step message: {e}");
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
    Ok((format!("{brief}{section}"), notes.through()))
}

/// Marks the notes a started step's brief carried as read, lets live notes
/// reach the step, then types in any left since the brief was written. A
/// session still starting up can't take them yet; they wait for the next
/// step.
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
            mark_read(&mut tx, run_id, workspace, through).await?;
        }
        message_sent(&mut tx, run_id, workspace).await?;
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

/// The run's notes still to be delivered, by event id, for the run page's
/// "not delivered" mark: ones a builder at work hasn't been given, and ones
/// no session has.
pub async fn unread_note_ids(db: &PgPool, run_id: Uuid) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        // GREATEST and max skip the nulls of sessions that read none.
        "SELECT e.id FROM factory_events e
         WHERE e.run_id = $1 AND e.kind = $2
           AND (e.created_at > COALESCE(
                    (SELECT GREATEST(f.notes_read_through,
                                     (SELECT max(t.notes_read_through) FROM factory_tickets t
                                      WHERE t.run_id = f.id))
                     FROM factory_runs f WHERE f.id = e.run_id), '-infinity')
                OR EXISTS (SELECT 1 FROM factory_tickets t
                           WHERE t.run_id = e.run_id AND t.workspace_id IS NOT NULL
                             AND t.status IN ('build', 'pr_review')
                             AND e.created_at > COALESCE(t.notes_read_through, '-infinity')))
         ORDER BY e.created_at, e.id",
    )
    .bind(run_id)
    .bind(NOTE_EVENT)
    .fetch_all(db)
    .await
}

/// The notes the session in `workspace` hasn't had, as one fenced block; empty
/// when there are none.
pub async fn unread_notes(db: &PgPool, run_id: Uuid, workspace: Uuid) -> sqlx::Result<String> {
    let mut conn = db.acquire().await?;
    let notes = unread(&mut conn, run_id, workspace).await?;
    Ok(if notes.texts.is_empty() {
        String::new()
    } else {
        notes_block(&notes.texts)
    })
}

/// Notes, oldest first, each with when it was left.
struct Notes {
    texts: Vec<String>,
    times: Vec<Timestamp>,
}

impl Notes {
    /// When the newest note was left.
    fn through(&self) -> Option<Timestamp> {
        self.times.last().copied()
    }
}

async fn unread(conn: &mut PgConnection, run_id: Uuid, workspace: Uuid) -> sqlx::Result<Notes> {
    let read: Option<Timestamp> = sqlx::query_scalar(
        "SELECT CASE WHEN t.id IS NULL THEN f.notes_read_through ELSE t.notes_read_through END
         FROM factory_runs f
         LEFT JOIN factory_tickets t ON t.run_id = f.id AND t.workspace_id = $2
         WHERE f.id = $1",
    )
    .bind(run_id)
    .bind(workspace)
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
    let (texts, times) = rows.into_iter().unzip();
    Ok(Notes { texts, times })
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
    F: FnMut(Uuid, String) -> Fut,
    Fut: Future<Output = bool>,
{
    let notes = unread(conn, run_id, workspace).await?;
    Ok(send_notes(conn, run_id, workspace, message, notes, send).await)
}

/// The most note text one send carries. Ten full notes typed as one
/// instruction is more than a prompt line should take, so more goes in
/// several sends.
const MAX_SEND_NOTE_CHARS: usize = 3 * MAX_NOTE_CHARS;

/// Splits notes, oldest first, into runs of at most [`MAX_SEND_NOTE_CHARS`]
/// characters, as `(start, end)` ranges. A note is never split.
fn chunks(texts: &[String]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (i, text) in texts.iter().enumerate() {
        let chars = text.chars().count();
        if i > start && size + chars > MAX_SEND_NOTE_CHARS {
            ranges.push((start, i));
            (start, size) = (i, 0);
        }
        size += chars;
    }
    if start < texts.len() {
        ranges.push((start, texts.len()));
    }
    ranges
}

/// Sends `message` with `notes`, or the notes alone after the app's
/// "From the user:" lead-in, and marks each send's notes read once it is
/// delivered. Notes past [`MAX_SEND_NOTE_CHARS`] go in later sends, and a
/// send that fails leaves the rest unread. True when `message` was
/// delivered, or with no message, when every note was. Nothing to send is
/// not a delivery.
async fn send_notes<F, Fut>(
    conn: &mut PgConnection,
    run_id: Uuid,
    workspace: Uuid,
    message: Option<&str>,
    notes: Notes,
    mut send: F,
) -> bool
where
    F: FnMut(Uuid, String) -> Fut,
    Fut: Future<Output = bool>,
{
    let ranges = chunks(&notes.texts);
    if ranges.is_empty() {
        return match message {
            Some(message) => send(workspace, message.to_string()).await,
            None => false,
        };
    }
    for (n, &(start, end)) in ranges.iter().enumerate() {
        let block = notes_block(&notes.texts[start..end]);
        let text = match message {
            Some(message) if n == 0 => format!("{message}\n\n{block}"),
            _ => format!("From the user: {block}"),
        };
        if !send(workspace, text).await {
            // A message that went with the first notes was still delivered.
            return message.is_some() && n > 0;
        }
        record_delivered(conn, run_id, workspace, notes.times[end - 1]).await;
    }
    true
}

/// Records notes up to `through` as read, in a savepoint: a failure here
/// leaves the caller's transaction, and the note it may have inserted,
/// intact. The notes went, so a failure only means they may go again.
async fn record_delivered(
    conn: &mut PgConnection,
    run_id: Uuid,
    workspace: Uuid,
    through: Timestamp,
) {
    let recorded = async {
        let mut savepoint = conn.begin().await?;
        mark_read(&mut savepoint, run_id, workspace, through).await?;
        let ticket: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM factory_tickets WHERE run_id = $1 AND workspace_id = $2",
        )
        .bind(run_id)
        .bind(workspace)
        .fetch_optional(&mut *savepoint)
        .await?;
        insert_event(&mut *savepoint, run_id, ticket, "note_delivered", None).await?;
        savepoint.commit().await
    }
    .await;
    if let Err(e) = recorded {
        tracing::warn!("[factory] couldn't record run {run_id}'s notes as read: {e}");
    }
}

/// Moves how far the session in `workspace` has read the notes, never back.
async fn mark_read(
    conn: &mut PgConnection,
    run_id: Uuid,
    workspace: Uuid,
    through: Timestamp,
) -> sqlx::Result<()> {
    let builder = sqlx::query(
        "UPDATE factory_tickets
         SET notes_read_through = GREATEST(notes_read_through, $3)
         WHERE run_id = $1 AND workspace_id = $2",
    )
    .bind(run_id)
    .bind(workspace)
    .bind(through)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        > 0;
    if builder {
        return Ok(());
    }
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

    #[test]
    fn notes_split_into_sends_without_splitting_a_note() {
        let full = "x".repeat(MAX_NOTE_CHARS);
        let notes = vec![full.clone(), full.clone(), full.clone(), full, "y".into()];
        assert_eq!(chunks(&notes), [(0, 3), (3, 5)]);
        assert_eq!(chunks(&["a".into()]), [(0, 1)]);
        assert!(chunks(&[]).is_empty());
    }
}
