//! Heads-down mode's state: whether it is running, what each pass did, what
//! the user told it, and what it asked them.

use std::collections::HashMap;
use std::fmt::Write as _;

use chrono::{DateTime, Duration, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::attention::settle_question_attention;
use super::config::{HeadsDownConfig, start_of_local_day};
use super::reply_approvals::{SEND_IT, approved_post, no_later_refusal};
use crate::features::chat::types::{CUT_SHORT_RESULT, ToolActivity};
use crate::features::chat::usage::{UsageTotals, usage_by_session};
use crate::features::mcp::chat_tools::ToolReviewOutcome;
use crate::features::work_streams::service::OPEN_STREAM_STATUSES;
use crate::features::work_streams::types::{WorkStreamKind, WorkStreamStatus};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "heads_down_run_status", rename_all = "lowercase")]
pub enum RunStatus {
    Active,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct HeadsDownRun {
    pub id: Uuid,
    pub focus: Option<String>,
    pub status: RunStatus,
    pub started_at: Timestamp,
    pub stopped_at: Option<Timestamp>,
    pub paused_at: Option<Timestamp>,
    pub stop_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct HeadsDownMessage {
    pub id: Uuid,
    pub body: String,
    pub created_at: Timestamp,
    /// When a pass read it.
    pub seen_at: Option<Timestamp>,
    /// The work stream it was left on, or `None` when it is for the whole run.
    pub stream_id: Option<Uuid>,
}

/// A message left on one work stream, with what a pass is told about that stream.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct StreamComment {
    #[sqlx(flatten)]
    pub message: HeadsDownMessage,
    pub stream_title: String,
    pub stream_status: WorkStreamStatus,
    pub stream_kind: WorkStreamKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "heads_down_question_kind", rename_all = "lowercase")]
pub enum QuestionKind {
    Question,
    Approval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "heads_down_question_status", rename_all = "lowercase")]
pub enum QuestionStatus {
    Open,
    Answered,
    Dismissed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "kebab-case")]
#[sqlx(type_name = "heads_down_answerer", rename_all = "kebab-case")]
pub enum Answerer {
    User,
    DecisionModel,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct HeadsDownQuestion {
    pub id: Uuid,
    pub kind: QuestionKind,
    pub stream_id: Option<Uuid>,
    pub question: String,
    pub situation: Option<String>,
    pub options: Json<Vec<String>>,
    pub action: Option<String>,
    pub tool_args: Option<Json<Value>>,
    pub args_hash: Option<String>,
    /// The agreed reply this approval would post something else in place of.
    #[serde(skip)]
    pub replaces_question_id: Option<Uuid>,
    /// The MCP tool's content hash when the approval was raised.
    pub tool_hash: Option<String>,
    pub status: QuestionStatus,
    pub choice: Option<String>,
    pub answer: Option<String>,
    pub created_at: Timestamp,
    pub answered_at: Option<Timestamp>,
    pub used_at: Option<Timestamp>,
    pub answered_by: Option<Answerer>,
    /// The decision model's verdict on an approval's call, when it was asked.
    pub decision_review: Option<Json<ToolReviewOutcome>>,
    /// When a pass was first given the user's reply to it.
    #[serde(skip)]
    pub shown_at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct HeadsDownPass {
    pub id: Uuid,
    pub run_id: Uuid,
    pub chat_session_id: Option<Uuid>,
    pub started_at: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub notes: Option<String>,
    pub sleep_minutes: Option<i32>,
    pub sleep_reason: Option<String>,
    pub error: Option<String>,
    pub routines_offered: Json<Vec<String>>,
    pub routines_done: Json<Vec<String>>,
}

// `answered_by IS DISTINCT FROM 'decision-model'` below means answered by
// the user, as opposed to approved by the decision model.

pub async fn get_active_run(db: &PgPool) -> sqlx::Result<Option<HeadsDownRun>> {
    sqlx::query_as("SELECT * FROM heads_down_runs WHERE status = 'active'")
        .fetch_optional(db)
        .await
}

/// How a start changes the run's stop time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum StopAtChange {
    /// Keeps the one set.
    #[default]
    Keep,
    /// Sets it, or clears it with `None`.
    Set(Option<DateTime<Utc>>),
}

/// Turns heads-down mode on, or updates the run already going: its focus,
/// when one is given, and its stop time.
pub async fn start_run(
    db: &PgPool,
    focus: Option<&str>,
    stop_at: StopAtChange,
) -> sqlx::Result<HeadsDownRun> {
    if let Some(active) = get_active_run(db).await? {
        if focus.is_none() && stop_at == StopAtChange::Keep {
            return Ok(active);
        }
        let (set_stop, stop_value) = match stop_at {
            StopAtChange::Keep => (false, None),
            StopAtChange::Set(at) => (true, at),
        };
        return sqlx::query_as(
            "UPDATE heads_down_runs SET focus = COALESCE($2, focus),
                 stop_at = CASE WHEN $3 THEN $4 ELSE stop_at END
             WHERE id = $1 RETURNING *",
        )
        .bind(active.id)
        .bind(focus)
        .bind(set_stop)
        .bind(stop_value)
        .fetch_one(db)
        .await;
    }
    let stop_value = match stop_at {
        StopAtChange::Keep => None,
        StopAtChange::Set(at) => at,
    };
    let inserted =
        sqlx::query_as("INSERT INTO heads_down_runs (focus, stop_at) VALUES ($1, $2) RETURNING *")
            .bind(focus)
            .bind(stop_value)
            .fetch_one(db)
            .await;
    match inserted {
        Ok(run) => Ok(run),
        // Two starts at once: the one-active-run index turned the second
        // away, so return the run the first one made.
        Err(e) => get_active_run(db).await?.ok_or(e),
    }
}

pub async fn stop_run(db: &PgPool) -> sqlx::Result<Option<HeadsDownRun>> {
    sqlx::query_as(
        "UPDATE heads_down_runs SET status = 'stopped', stopped_at = now()
         WHERE status = 'active' RETURNING *",
    )
    .fetch_optional(db)
    .await
}

/// Pauses the active run, keeping when it was first paused. `None` when
/// nothing is running.
pub async fn pause_run(db: &PgPool) -> sqlx::Result<Option<HeadsDownRun>> {
    sqlx::query_as(
        "UPDATE heads_down_runs SET paused_at = COALESCE(paused_at, now())
         WHERE status = 'active' RETURNING *",
    )
    .fetch_optional(db)
    .await
}

/// Resumes the active run. `None` when nothing is running or it wasn't paused.
pub async fn resume_run(db: &PgPool) -> sqlx::Result<Option<HeadsDownRun>> {
    sqlx::query_as(
        "UPDATE heads_down_runs SET paused_at = NULL
         WHERE status = 'active' AND paused_at IS NOT NULL RETURNING *",
    )
    .fetch_optional(db)
    .await
}

/// Sets or clears when the active run stops. `None` when nothing is running.
pub async fn set_stop_at(
    db: &PgPool,
    stop_at: Option<DateTime<Utc>>,
) -> sqlx::Result<Option<HeadsDownRun>> {
    sqlx::query_as("UPDATE heads_down_runs SET stop_at = $1 WHERE status = 'active' RETURNING *")
        .bind(stop_at)
        .fetch_optional(db)
        .await
}

/// How close to the stop time counts as reached. Timers can fire a little
/// early, and a cycle that just misses it would start a whole pass.
const STOP_TIME_TOLERANCE_MS: i64 = 1000;

/// How long until the run's stop time, `Some(0)` once it has come, or `None`
/// when it has none.
pub fn ms_until_stop(run: Option<&HeadsDownRun>, now: DateTime<Utc>) -> Option<u64> {
    let stop_at = run?.stop_at?;
    let ms = (stop_at.0 - now).num_milliseconds();
    Some(if ms <= STOP_TIME_TOLERANCE_MS {
        0
    } else {
        ms as u64
    })
}

/// Whether a run may run passes now: still the active run, not paused, and
/// before its stop time.
pub async fn may_run_passes(db: &PgPool, run_id: Uuid) -> sqlx::Result<bool> {
    let active = get_active_run(db).await?;
    Ok(active.as_ref().is_some_and(|a| {
        a.id == run_id && a.paused_at.is_none() && ms_until_stop(Some(a), Utc::now()) != Some(0)
    }))
}

pub async fn add_message(db: &PgPool, body: &str) -> sqlx::Result<HeadsDownMessage> {
    sqlx::query_as("INSERT INTO heads_down_messages (body) VALUES ($1) RETURNING *")
        .bind(body.trim())
        .fetch_one(db)
        .await
}

/// The messages for the whole run, newest first. Comments on a stream show on
/// that stream instead.
pub async fn list_messages(db: &PgPool, limit: i64) -> sqlx::Result<Vec<HeadsDownMessage>> {
    sqlx::query_as(
        "SELECT * FROM heads_down_messages WHERE stream_id IS NULL
         ORDER BY created_at DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(db)
    .await
}

/// Deletes the messages for the run, read or not, and the comments on closed
/// streams. Returns how many there were. A stream still open keeps its comments.
pub async fn clear_messages(db: &PgPool) -> sqlx::Result<u64> {
    Ok(sqlx::query(
        "DELETE FROM heads_down_messages m WHERE NOT EXISTS (
             SELECT 1 FROM work_streams s WHERE s.id = m.stream_id AND s.status = ANY($1))",
    )
    .bind(OPEN_STREAM_STATUSES.to_vec())
    .execute(db)
    .await?
    .rows_affected())
}

/// The oldest messages a pass hasn't read, so a backlog reaches it in order
/// rather than all at once.
pub async fn unseen_messages(db: &PgPool, limit: i64) -> sqlx::Result<Vec<HeadsDownMessage>> {
    sqlx::query_as(
        "SELECT * FROM heads_down_messages WHERE seen_at IS NULL AND stream_id IS NULL
         ORDER BY created_at LIMIT $1",
    )
    .bind(limit)
    .fetch_all(db)
    .await
}

/// Messages a pass has already read in this run, newest first. Standing
/// instructions ("watch #billing-intake") have to reach every pass, not only
/// the first one after they were sent.
pub async fn earlier_messages(
    db: &PgPool,
    since: DateTime<Utc>,
    limit: i64,
) -> sqlx::Result<Vec<HeadsDownMessage>> {
    sqlx::query_as(
        "SELECT * FROM heads_down_messages
         WHERE seen_at IS NOT NULL AND stream_id IS NULL AND created_at >= $1
         ORDER BY created_at DESC LIMIT $2",
    )
    .bind(since)
    .bind(limit)
    .fetch_all(db)
    .await
}

pub async fn mark_messages_seen(db: &PgPool, ids: &[Uuid]) -> sqlx::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    sqlx::query("UPDATE heads_down_messages SET seen_at = now() WHERE id = ANY($1)")
        .bind(ids)
        .execute(db)
        .await?;
    Ok(())
}

/// Leaves a message on one work stream.
pub async fn add_stream_comment(
    db: &PgPool,
    stream_id: Uuid,
    body: &str,
) -> sqlx::Result<HeadsDownMessage> {
    sqlx::query_as("INSERT INTO heads_down_messages (body, stream_id) VALUES ($1, $2) RETURNING *")
        .bind(body.trim())
        .bind(stream_id)
        .fetch_one(db)
        .await
}

/// The comments to show on each of `stream_ids`, newest first: every unread
/// one, and any others among a stream's latest `latest`.
pub async fn comments_by_stream(
    db: &PgPool,
    stream_ids: &[Uuid],
    latest: i64,
) -> sqlx::Result<HashMap<Uuid, Vec<HeadsDownMessage>>> {
    let rows: Vec<HeadsDownMessage> = sqlx::query_as(
        "SELECT id, body, created_at, seen_at, stream_id FROM (
             SELECT *, row_number() OVER (PARTITION BY stream_id ORDER BY created_at DESC) AS nth
             FROM heads_down_messages WHERE stream_id = ANY($1)
         ) comments
         WHERE nth <= $2 OR seen_at IS NULL ORDER BY created_at DESC",
    )
    .bind(stream_ids)
    .bind(latest)
    .fetch_all(db)
    .await?;
    let mut by_stream: HashMap<Uuid, Vec<HeadsDownMessage>> = HashMap::new();
    for row in rows {
        if let Some(stream_id) = row.stream_id {
            by_stream.entry(stream_id).or_default().push(row);
        }
    }
    Ok(by_stream)
}

/// Marks the oldest unread comments read and returns them, oldest first.
/// Reading and marking are one statement, so a comment the user deletes
/// reaches a pass or is gone, never both. A paused stream's comments wait for
/// it to resume. A closed stream's still go out, since the pass that closed it
/// may have started before the comment was left. When the user closes one, its
/// unread comments are deleted instead.
pub async fn claim_stream_comments(db: &PgPool, limit: i64) -> sqlx::Result<Vec<StreamComment>> {
    let mut claimed: Vec<StreamComment> = sqlx::query_as(
        "UPDATE heads_down_messages m SET seen_at = now() FROM work_streams s
         WHERE s.id = m.stream_id AND m.seen_at IS NULL AND m.id IN (
             SELECT c.id FROM heads_down_messages c JOIN work_streams w ON w.id = c.stream_id
             WHERE c.seen_at IS NULL AND w.paused_at IS NULL ORDER BY c.created_at LIMIT $1)
         RETURNING m.*, s.title AS stream_title, s.status AS stream_status,
             s.kind AS stream_kind",
    )
    .bind(limit)
    .fetch_all(db)
    .await?;
    claimed.sort_by_key(|c| c.message.created_at.0);
    Ok(claimed)
}

/// The latest `per_stream` comments passes already read on each stream that is
/// still open and not paused, newest first. They carry over from one run to
/// the next, as the stream does. The limit is per stream so a busy one can't
/// push out another's standing instructions.
pub async fn earlier_stream_comments(
    db: &PgPool,
    per_stream: i64,
) -> sqlx::Result<Vec<StreamComment>> {
    sqlx::query_as(
        "SELECT * FROM (
             SELECT m.*, s.title AS stream_title, s.status AS stream_status,
                 s.kind AS stream_kind,
                 row_number() OVER (PARTITION BY m.stream_id ORDER BY m.created_at DESC) AS nth
             FROM heads_down_messages m JOIN work_streams s ON s.id = m.stream_id
             WHERE m.seen_at IS NOT NULL AND s.paused_at IS NULL AND s.status = ANY($1)
         ) comments
         WHERE nth <= $2 ORDER BY created_at DESC",
    )
    .bind(OPEN_STREAM_STATUSES.to_vec())
    .bind(per_stream)
    .fetch_all(db)
    .await
}

/// Records that a pass was shown a comment on a work stream.
pub async fn mark_pass_had_comments(db: &PgPool, pass: Uuid) -> sqlx::Result<()> {
    sqlx::query("UPDATE heads_down_passes SET had_comments = true WHERE id = $1")
        .bind(pass)
        .execute(db)
        .await?;
    Ok(())
}

/// Whether any pass was ever shown a comment. Not only this run's: stream
/// notes and reminders a pass wrote carry over to later runs.
pub async fn any_pass_had_comments(db: &PgPool) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM heads_down_passes WHERE had_comments)")
        .fetch_one(db)
        .await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteComment {
    Deleted,
    /// A pass has read it, so deleting it would hide what the pass acted on.
    AlreadyRead,
    NotFound,
}

/// Deletes a comment on a stream that no pass has read.
pub async fn delete_unread_comment(db: &PgPool, id: Uuid) -> sqlx::Result<DeleteComment> {
    let deleted = sqlx::query(
        "DELETE FROM heads_down_messages
         WHERE id = $1 AND stream_id IS NOT NULL AND seen_at IS NULL",
    )
    .bind(id)
    .execute(db)
    .await?;
    if deleted.rows_affected() > 0 {
        return Ok(DeleteComment::Deleted);
    }
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM heads_down_messages WHERE id = $1 AND stream_id IS NOT NULL)",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    Ok(if exists {
        DeleteComment::AlreadyRead
    } else {
        DeleteComment::NotFound
    })
}

/// Deletes what no pass has read on a stream the user closed, so a pass isn't
/// told to act on work they put away.
pub async fn delete_unread_comments_on(db: &PgPool, stream_id: Uuid) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM heads_down_messages WHERE stream_id = $1 AND seen_at IS NULL")
        .bind(stream_id)
        .execute(db)
        .await?;
    Ok(())
}

/// A stable hash of a tool call's arguments, so an approved call can be
/// matched when it is retried.
pub fn hash_args(args: &Value) -> String {
    let digest = Sha256::digest(stable_json(args).as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// JSON with object keys sorted, written as JS's `JSON.stringify` writes it
/// so a hash matches one already stored.
fn stable_json(value: &Value) -> String {
    match value {
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(stable_json).collect();
            format!("[{}]", inner.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let inner: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), stable_json(&map[k])))
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        // JS writes a whole float without its fraction.
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e21 => format!("{}", f as i64),
            _ => n.to_string(),
        },
        other => other.to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct QuestionInput {
    pub kind: QuestionKind,
    pub question: String,
    pub stream_id: Option<Uuid>,
    pub situation: Option<String>,
    pub options: Vec<String>,
    pub action: Option<String>,
    /// The call an approval is for, or the post a question asks to make.
    pub tool_args: Option<Value>,
    /// The content hash of the MCP tool the call is to.
    pub tool_hash: Option<String>,
    /// The agreed reply an approval would post something else in place of.
    pub replaces: Option<Uuid>,
    pub decision_review: Option<ToolReviewOutcome>,
}

impl QuestionInput {
    /// A plain question with nothing else set.
    pub fn question(text: impl Into<String>) -> Self {
        Self {
            kind: QuestionKind::Question,
            question: text.into(),
            stream_id: None,
            situation: None,
            options: Vec::new(),
            action: None,
            tool_args: None,
            tool_hash: None,
            replaces: None,
            decision_review: None,
        }
    }
}

/// Asks the user something, or returns the same question when it is already
/// open, so a pass that asks again doesn't stack duplicates. An approval is
/// the same question when it is for the same call. Two streams asking the same
/// words get a question each, since each waits on its own. A question about a
/// post is the same when the post is, except one whose message the user writes: two messages
/// in one thread can each need a reply, so there what it says about them counts
/// too.
pub async fn ask_question(db: &PgPool, input: &QuestionInput) -> sqlx::Result<HeadsDownQuestion> {
    let args_hash = (input.kind == QuestionKind::Approval)
        .then(|| hash_args(input.tool_args.as_ref().unwrap_or(&Value::Null)));
    let tool_args = match input.kind {
        QuestionKind::Approval => Some(Json(input.tool_args.clone().unwrap_or(Value::Null))),
        QuestionKind::Question => input.tool_args.clone().map(Json),
    };
    let existing: Option<HeadsDownQuestion> = match (&args_hash, &input.action) {
        (Some(hash), Some(action)) => {
            sqlx::query_as(
                "SELECT * FROM heads_down_questions
                 WHERE status = 'open' AND kind = $1 AND action = $2 AND args_hash = $3",
            )
            .bind(input.kind)
            .bind(action)
            .bind(hash)
            .fetch_optional(db)
            .await?
        }
        _ => {
            sqlx::query_as(
                "SELECT * FROM heads_down_questions
                 WHERE status = 'open' AND kind = $1 AND question = $2
                   AND stream_id IS NOT DISTINCT FROM $3
                   AND tool_args IS NOT DISTINCT FROM $4
                   AND (tool_args IS NULL
                        OR (action = $5
                            AND (options ? $6 OR situation IS NOT DISTINCT FROM $7)))",
            )
            .bind(input.kind)
            .bind(&input.question)
            .bind(input.stream_id)
            .bind(&tool_args)
            .bind(&input.action)
            .bind(SEND_IT)
            .bind(&input.situation)
            .fetch_optional(db)
            .await?
        }
    };
    if let Some(existing) = existing {
        let same_tool = input.tool_hash.is_none() || input.tool_hash == existing.tool_hash;
        let same_reply =
            input.replaces.is_none() || input.replaces == existing.replaces_question_id;
        if same_tool && same_reply {
            return Ok(existing);
        }
        // Its server has changed the tool since, or the user agreed to another
        // version of the message. A new question, so an answer to the one on
        // the user's screen can't approve what they never saw.
        if dismiss_question(db, existing.id).await? {
            // The user didn't dismiss it, so no pass is told they did.
            mark_replies_delivered(db, &[existing.id]).await?;
        }
        settle_question_attention(db, existing.id).await?;
    }
    // After the dismissal, so an answer that beat it is retired as well.
    if let (QuestionKind::Approval, Some(action), Some(tool_hash)) =
        (input.kind, &input.action, &input.tool_hash)
    {
        let args = input.tool_args.as_ref().unwrap_or(&Value::Null);
        retire_outdated_approvals(db, action, tool_hash, args).await?;
    }
    sqlx::query_as(
        "INSERT INTO heads_down_questions
             (kind, question, stream_id, situation, options, action, tool_args, args_hash, tool_hash,
              decision_review, replaces_question_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) RETURNING *",
    )
    .bind(input.kind)
    .bind(&input.question)
    .bind(input.stream_id)
    .bind(&input.situation)
    .bind(Json(&input.options))
    .bind(&input.action)
    .bind(tool_args)
    .bind(args_hash)
    .bind(&input.tool_hash)
    .bind(input.decision_review.as_ref().map(Json))
    .bind(input.replaces)
    .fetch_one(db)
    .await
}

pub async fn get_question(db: &PgPool, id: Uuid) -> sqlx::Result<Option<HeadsDownQuestion>> {
    sqlx::query_as("SELECT * FROM heads_down_questions WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

#[derive(Debug, Clone)]
pub struct ListQuestionsOptions {
    pub statuses: Vec<QuestionStatus>,
    /// Only questions asked at or after this, e.g. in the current run.
    pub since: Option<DateTime<Utc>>,
    pub limit: i64,
}

impl Default for ListQuestionsOptions {
    /// The open questions.
    fn default() -> Self {
        Self {
            statuses: vec![QuestionStatus::Open],
            since: None,
            limit: 100,
        }
    }
}

/// Newest first. The decision model's approvals are listed by
/// [`list_auto_approvals`], never as the user's answers.
pub async fn list_questions(
    db: &PgPool,
    options: &ListQuestionsOptions,
) -> sqlx::Result<Vec<HeadsDownQuestion>> {
    sqlx::query_as(
        "SELECT * FROM heads_down_questions
         WHERE status = ANY($1) AND answered_by IS DISTINCT FROM 'decision-model' AND ($2::timestamptz IS NULL OR created_at >= $2)
         ORDER BY created_at DESC LIMIT $3",
    )
    .bind(&options.statuses)
    .bind(options.since)
    .bind(options.limit)
    .fetch_all(db)
    .await
}

/// The most replies one pass is given; the rest wait for the next.
const MAX_REPLIES_SHOWN: i64 = 20;

/// What the user answered or dismissed after `since` that no finished pass has
/// been given, oldest first.
pub async fn undelivered_replies(
    db: &PgPool,
    since: DateTime<Utc>,
) -> sqlx::Result<Vec<HeadsDownQuestion>> {
    sqlx::query_as(
        "SELECT * FROM heads_down_questions
         WHERE status IN ('answered', 'dismissed') AND delivered_at IS NULL
           AND answered_by IS DISTINCT FROM 'decision-model'
           AND COALESCE(answered_at, dismissed_at) > $1
         ORDER BY COALESCE(answered_at, dismissed_at) LIMIT $2",
    )
    .bind(since)
    .bind(MAX_REPLIES_SHOWN)
    .fetch_all(db)
    .await
}

/// Records that a pass is being given these replies, before it runs, so the
/// next one can tell they were shown even if the server dies.
pub async fn mark_replies_shown(db: &PgPool, ids: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE heads_down_questions SET shown_at = COALESCE(shown_at, now()) WHERE id = ANY($1)",
    )
    .bind(ids)
    .execute(db)
    .await?;
    Ok(())
}

/// Takes back `mark_replies_shown` for a pass whose model never answered.
pub async fn unmark_replies_shown(db: &PgPool, ids: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query("UPDATE heads_down_questions SET shown_at = NULL WHERE id = ANY($1)")
        .bind(ids)
        .execute(db)
        .await?;
    Ok(())
}

/// Records that a pass given these replies finished, so no later one is.
pub async fn mark_replies_delivered(db: &PgPool, ids: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query("UPDATE heads_down_questions SET delivered_at = now() WHERE id = ANY($1)")
        .bind(ids)
        .execute(db)
        .await?;
    Ok(())
}

pub struct AutoApprovalInput {
    pub action: String,
    pub args: Value,
    pub question: String,
    pub situation: String,
    /// The decision model's one-line reason.
    pub reason: String,
}

/// Records a call the decision model approved and the pass then made, so the
/// user can see what ran without them. Not a decision memory: only the
/// user's own answers are precedent.
pub async fn record_auto_approval(
    db: &PgPool,
    input: &AutoApprovalInput,
) -> sqlx::Result<HeadsDownQuestion> {
    sqlx::query_as(
        "INSERT INTO heads_down_questions
             (kind, question, situation, options, action, tool_args, args_hash, status, choice,
              answer, answered_by, answered_at, used_at)
         VALUES ('approval', $1, $2, '[\"approve\",\"deny\"]', $3, $4, $5, 'answered', 'approve',
                 $6, 'decision-model', now(), now())
         RETURNING *",
    )
    .bind(&input.question)
    .bind(&input.situation)
    .bind(&input.action)
    .bind(Json(&input.args))
    .bind(hash_args(&input.args))
    .bind(&input.reason)
    .fetch_one(db)
    .await
}

/// Calls the decision model approved, newest first, for the page.
pub async fn list_auto_approvals(db: &PgPool, limit: i64) -> sqlx::Result<Vec<HeadsDownQuestion>> {
    sqlx::query_as(
        "SELECT * FROM heads_down_questions WHERE answered_by = 'decision-model'
         ORDER BY answered_at DESC LIMIT $1",
    )
    .bind(limit)
    .fetch_all(db)
    .await
}

/// A choice label is one short line, as decision memory compares them.
fn choice_label(text: &str) -> String {
    let mut flat = String::with_capacity(text.len());
    let mut in_run = false;
    for c in text.chars() {
        if matches!(c, '\n' | '<' | '>') {
            if !in_run {
                flat.push(' ');
            }
            in_run = true;
        } else {
            flat.push(c);
            in_run = false;
        }
    }
    // 80 UTF-16 units.
    let mut out = String::new();
    let mut units = 0;
    for c in flat.trim().chars() {
        units += c.len_utf16();
        if units > 80 {
            break;
        }
        out.push(c);
    }
    out
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AnswerInput {
    /// One of the question's options, or "approve"/"deny" for an approval.
    pub choice: Option<String>,
    /// The answer in the user's own words.
    pub answer: Option<String>,
}

pub const NO_OPEN_QUESTION: &str = "no open question with that id";

#[derive(Debug, thiserror::Error)]
pub enum AnswerError {
    /// The answer can't be recorded, for this reason (shown to the user).
    #[error("{0}")]
    Refused(&'static str),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// Records the user's answer and marks it to be saved as a decision memory
/// (see `decision_memory`), so the same question can be settled from it next
/// time. Marked here rather than by the model because this is the one place
/// that knows the answer is the user's own. An approval is about one call
/// with one set of arguments, so it stays on its row, where auto-approve reads
/// it.
pub async fn answer_question(
    db: &PgPool,
    id: Uuid,
    input: &AnswerInput,
) -> Result<HeadsDownQuestion, AnswerError> {
    let question = get_question(db, id).await?;
    let Some(question) = question.filter(|q| q.status == QuestionStatus::Open) else {
        return Err(AnswerError::Refused(NO_OPEN_QUESTION));
    };
    let text = input.choice.as_deref().or(input.answer.as_deref());
    let Some(text) = text.filter(|t| !t.trim().is_empty()) else {
        return Err(AnswerError::Refused("give a choice or an answer"));
    };
    if question.kind == QuestionKind::Approval
        && !matches!(input.choice.as_deref(), Some("approve" | "deny"))
    {
        return Err(AnswerError::Refused(
            "an approval is answered with approve or deny",
        ));
    }
    let answer = input
        .answer
        .as_deref()
        .map(str::trim)
        .filter(|a| !a.is_empty());
    // A question's hash is set only here, so having one means the user agreed
    // to that exact post.
    let post = approved_post(&question, input).map_err(AnswerError::Refused)?;
    let row: Option<HeadsDownQuestion> = sqlx::query_as(
        "UPDATE heads_down_questions
         SET status = 'answered', choice = $2, answer = $3, answered_by = 'user', answered_at = now(),
             args_hash = COALESCE($4, args_hash), tool_args = COALESCE($5, tool_args),
             -- An answer about one call or message says nothing about the next one.
             decision_due_at = CASE WHEN kind = 'approval' OR tool_args IS NOT NULL
                                    THEN NULL ELSE now() END
         WHERE id = $1 AND status = 'open' RETURNING *",
    )
    .bind(id)
    .bind(choice_label(text))
    .bind(answer)
    .bind(post.as_ref().map(hash_args))
    .bind(post.map(Json))
    .fetch_optional(db)
    .await?;
    row.ok_or(AnswerError::Refused(NO_OPEN_QUESTION))
}

/// Puts a question away without an answer, for the user. A stream still
/// waiting on one of its questions, with none left open, is active again.
pub async fn dismiss_question(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    // Locked first, so dismissing a stream's last two questions at once can't
    // leave each seeing the other still open.
    sqlx::query(
        "SELECT 1 FROM work_streams
         WHERE id = (SELECT stream_id FROM heads_down_questions WHERE id = $1) FOR UPDATE",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    let dismissed: Option<Option<Uuid>> = sqlx::query_scalar(
        "UPDATE heads_down_questions SET status = 'dismissed', dismissed_at = now()
         WHERE id = $1 AND status = 'open' RETURNING stream_id",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(Some(stream_id)) = dismissed {
        reactivate_stream(&mut *tx, stream_id).await?;
    }
    tx.commit().await?;
    Ok(dismissed.is_some())
}

/// Makes a stream active again when it waited on one of its questions and has
/// none left open.
pub(super) async fn reactivate_stream(
    db: impl sqlx::PgExecutor<'_>,
    stream_id: Uuid,
) -> sqlx::Result<()> {
    // ask_user parks a stream with the question as its reason, so any other
    // reason, such as a failed ship stage, isn't the question's to clear.
    sqlx::query(
        "UPDATE work_streams s SET status = 'active', waiting_on = NULL, updated_at = now()
         WHERE s.id = $1 AND s.status = 'waiting-on-user'
           AND EXISTS (SELECT 1 FROM heads_down_questions q
                       WHERE q.stream_id = s.id AND q.question = s.waiting_on)
           AND NOT EXISTS (SELECT 1 FROM heads_down_questions q
                           WHERE q.stream_id = s.id AND q.status = 'open')",
    )
    .bind(stream_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Puts away every open question, and keeps every reply so far from later
/// passes. Streams stay as they are: the user hasn't dismissed anything, so
/// what each waits on still stands. Returns the questions put away.
pub async fn put_away_questions(db: &PgPool) -> sqlx::Result<Vec<Uuid>> {
    let dismissed = sqlx::query_scalar(
        "UPDATE heads_down_questions SET status = 'dismissed', dismissed_at = now()
         WHERE status = 'open' RETURNING id",
    )
    .fetch_all(db)
    .await?;
    sqlx::query(
        "UPDATE heads_down_questions SET delivered_at = now()
         WHERE status IN ('answered', 'dismissed') AND delivered_at IS NULL",
    )
    .execute(db)
    .await?;
    Ok(dismissed)
}

/// Spends the user's approval for this exact call, if they gave one since
/// `since` that hasn't been used. One given for another definition of the tool
/// doesn't count. Returns whether the call may run.
pub async fn spend_approval(
    db: &PgPool,
    action: &str,
    tool_hash: Option<&str>,
    args: &Value,
    since: DateTime<Utc>,
) -> sqlx::Result<bool> {
    // One statement, so two calls racing for the same grant can't both spend it.
    let spent = sqlx::query(
        "UPDATE heads_down_questions SET used_at = now()
         WHERE id = (
             SELECT id FROM heads_down_questions
             WHERE kind = 'approval' AND status = 'answered' AND choice = 'approve'
               AND action = $1 AND args_hash = $2 AND used_at IS NULL AND answered_at >= $3
               AND tool_hash IS NOT DISTINCT FROM $4
             LIMIT 1 FOR UPDATE SKIP LOCKED)
         AND used_at IS NULL",
    )
    .bind(action)
    .bind(hash_args(args))
    .bind(since)
    .bind(tool_hash)
    .execute(db)
    .await?;
    Ok(spent.rows_affected() > 0)
}

/// Dismisses unspent approvals of this call given for another definition of
/// the tool. They can't be spent, and passes would be told to make the call
/// for as long as they stayed. Marked delivered, so no pass is told the user
/// dismissed them.
pub async fn retire_outdated_approvals(
    db: &PgPool,
    action: &str,
    tool_hash: &str,
    args: &Value,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE heads_down_questions
         SET status = 'dismissed', delivered_at = COALESCE(delivered_at, now())
         WHERE kind = 'approval' AND status = 'answered' AND choice = 'approve'
           AND action = $1 AND args_hash = $2 AND used_at IS NULL
           AND tool_hash IS DISTINCT FROM $3",
    )
    .bind(action)
    .bind(hash_args(args))
    .bind(tool_hash)
    .execute(db)
    .await?;
    Ok(())
}

/// Whether the user denied this exact call since `since`, so asking again
/// would be noise.
pub async fn denied_approval_exists(
    db: &PgPool,
    action: &str,
    args: &Value,
    since: DateTime<Utc>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM heads_down_questions
         WHERE kind = 'approval' AND status = 'answered' AND choice = 'deny'
           AND action = $1 AND args_hash = $2 AND answered_at >= $3)",
    )
    .bind(action)
    .bind(hash_args(args))
    .bind(since)
    .fetch_one(db)
    .await
}

/// Whether this exact call is waiting for the user's answer.
pub async fn open_approval_exists(db: &PgPool, action: &str, args: &Value) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM heads_down_questions
         WHERE kind = 'approval' AND status = 'open' AND action = $1 AND args_hash = $2)",
    )
    .bind(action)
    .bind(hash_args(args))
    .fetch_one(db)
    .await
}

/// Whether raising this call again keeps the question already waiting, as
/// [`ask_user`] decides it: a changed tool gets a new one. It ignores
/// `replaces`, so an approval asked again to show an agreed reply beside it
/// carries no decision model verdict.
pub async fn keeps_open_approval(
    db: &PgPool,
    action: &str,
    args: &Value,
    tool_hash: Option<&str>,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM heads_down_questions
         WHERE kind = 'approval' AND status = 'open' AND action = $1 AND args_hash = $2
           AND ($3::text IS NULL OR tool_hash = $3))",
    )
    .bind(action)
    .bind(hash_args(args))
    .bind(tool_hash)
    .fetch_one(db)
    .await
}

/// Approvals answered since `since` and not yet spent: every pass is
/// reminded of them, not only the one right after the answer.
pub async fn unspent_approvals(
    db: &PgPool,
    since: DateTime<Utc>,
) -> sqlx::Result<Vec<HeadsDownQuestion>> {
    sqlx::query_as(concat!(
        "SELECT * FROM heads_down_questions q
         WHERE kind = 'approval' AND status = 'answered' AND choice = 'approve'
           AND used_at IS NULL AND answered_at >= $1 AND ",
        no_later_refusal!(),
        " ORDER BY answered_at LIMIT 20",
    ))
    .bind(since)
    .fetch_all(db)
    .await
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct UnattendedTool {
    pub id: String,
    pub name: String,
}

/// MCP tools the user allowed heads-down mode to call without asking.
pub async fn list_unattended_tools(db: &PgPool) -> sqlx::Result<Vec<UnattendedTool>> {
    sqlx::query_as(
        "SELECT id, name FROM agent_tools WHERE unattended AND source = 'mcp' ORDER BY name",
    )
    .fetch_all(db)
    .await
}

pub async fn set_tool_unattended(db: &PgPool, id: &str, unattended: bool) -> sqlx::Result<bool> {
    let done = sqlx::query(
        "UPDATE agent_tools SET unattended = $2, reset_heads_down = false, updated_at = now()
         WHERE id = $1 AND source = 'mcp'",
    )
    .bind(id)
    .bind(unattended)
    .execute(db)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Records a pass as started. The routines it is given are recorded now
/// rather than when it finishes, so a server that dies mid-pass still counts
/// as having tried them.
pub async fn start_pass(
    db: &PgPool,
    run_id: Uuid,
    chat_session_id: Uuid,
    routines_offered: &[String],
) -> sqlx::Result<HeadsDownPass> {
    sqlx::query_as(
        "INSERT INTO heads_down_passes (run_id, chat_session_id, routines_offered)
         VALUES ($1, $2, $3) RETURNING *",
    )
    .bind(run_id)
    .bind(chat_session_id)
    .bind(Json(routines_offered))
    .fetch_one(db)
    .await
}

#[derive(Debug, Clone, Default)]
pub struct FinishPassInput {
    pub notes: Option<String>,
    pub sleep_minutes: i64,
    pub sleep_reason: String,
    pub error: Option<String>,
    /// Routines the pass reported done.
    pub routines_done: Vec<String>,
}

pub async fn finish_pass(db: &PgPool, id: Uuid, input: &FinishPassInput) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE heads_down_passes SET finished_at = now(), notes = $2, sleep_minutes = $3,
             sleep_reason = $4, error = $5, routines_done = $6
         WHERE id = $1",
    )
    .bind(id)
    .bind(&input.notes)
    .bind(input.sleep_minutes as i32)
    .bind(&input.sleep_reason)
    .bind(&input.error)
    .bind(Json(&input.routines_done))
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RoutineHistory {
    /// When the last pass to report each routine done started, by name.
    pub last_done: HashMap<String, DateTime<Utc>>,
    /// When the last pass given each routine started, by name.
    pub last_offered: HashMap<String, DateTime<Utc>>,
}

/// When each routine was last given to a pass and last done in the longest
/// cadence a routine can have, across every run: a routine's cadence is
/// about the user's day, not about when heads-down mode was turned on.
/// One query for both columns.
pub async fn routine_history(db: &PgPool) -> sqlx::Result<RoutineHistory> {
    let since = Utc::now() - Duration::minutes(super::routines::MAX_EVERY_MINUTES);
    let rows: Vec<(String, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT 'done', r.name, max(p.started_at) FROM heads_down_passes p
             CROSS JOIN jsonb_array_elements_text(p.routines_done) AS r(name)
         WHERE p.started_at >= $1 AND p.routines_done <> '[]'::jsonb GROUP BY r.name
         UNION ALL
         SELECT 'offered', r.name, max(p.started_at) FROM heads_down_passes p
             CROSS JOIN jsonb_array_elements_text(p.routines_offered) AS r(name)
         WHERE p.started_at >= $1 AND p.routines_offered <> '[]'::jsonb GROUP BY r.name",
    )
    .bind(since)
    .fetch_all(db)
    .await?;
    let mut history = RoutineHistory::default();
    for (column, name, at) in rows {
        if column == "done" {
            history.last_done.insert(name, at);
        } else {
            history.last_offered.insert(name, at);
        }
    }
    Ok(history)
}

/// Passes started at or after `since`, in any run: what the daily pass
/// limit counts.
pub async fn count_passes_since(db: &PgPool, since: DateTime<Utc>) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM heads_down_passes WHERE started_at >= $1")
        .bind(since)
        .fetch_one(db)
        .await
}

/// What the passes started at or after `since` used, in any run. `None` when
/// nothing is recorded for them.
pub async fn pass_usage_since(
    db: &PgPool,
    since: DateTime<Utc>,
) -> sqlx::Result<Option<UsageTotals>> {
    let sessions: Vec<Uuid> = sqlx::query_scalar(
        "SELECT chat_session_id FROM heads_down_passes
         WHERE started_at >= $1 AND chat_session_id IS NOT NULL",
    )
    .bind(since)
    .fetch_all(db)
    .await?;
    let usage = usage_by_session(db, &sessions).await?;
    Ok(usage.into_values().reduce(|mut total, pass| {
        total.add(&pass);
        total
    }))
}

/// Whether today's passes, in any run, have reached the daily pass limit.
/// The day is `now`'s own calendar day.
pub async fn pass_limit_reached<Tz: TimeZone>(
    db: &PgPool,
    config: &HeadsDownConfig,
    now: &DateTime<Tz>,
) -> sqlx::Result<bool> {
    let Some(max) = config.max_passes_per_day else {
        return Ok(false);
    };
    Ok(count_passes_since(db, start_of_local_day(now)).await? >= max)
}

pub async fn list_passes(db: &PgPool, limit: i64) -> sqlx::Result<Vec<HeadsDownPass>> {
    sqlx::query_as("SELECT * FROM heads_down_passes ORDER BY started_at DESC LIMIT $1")
        .bind(limit)
        .fetch_all(db)
        .await
}

/// Every tool call a pass made, in order, from the transcript in its hidden
/// session.
pub async fn pass_tool_calls(
    db: &PgPool,
    chat_session_id: Uuid,
) -> sqlx::Result<Vec<ToolActivity>> {
    let rows: Vec<Option<Json<Vec<ToolActivity>>>> = sqlx::query_scalar(
        "SELECT tool_calls FROM chat_messages WHERE session_id = $1 AND role = 'assistant'
         ORDER BY created_at",
    )
    .bind(chat_session_id)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().flatten().flat_map(|j| j.0).collect())
}

/// Every tool call made by a run's passes that were still going at `since` or
/// started after it, in order, but for those in `except`.
pub async fn tool_calls_since(
    db: &PgPool,
    run_id: Uuid,
    since: DateTime<Utc>,
    except: &[Uuid],
) -> sqlx::Result<Vec<ToolActivity>> {
    let rows: Vec<Json<Vec<ToolActivity>>> = sqlx::query_scalar(
        "SELECT m.tool_calls FROM chat_messages m
         JOIN heads_down_passes p ON p.chat_session_id = m.session_id
         WHERE p.run_id = $1 AND COALESCE(p.finished_at, 'infinity') >= $2
           AND p.id <> ALL($3) AND m.role = 'assistant' AND m.tool_calls IS NOT NULL
         ORDER BY m.created_at",
    )
    .bind(run_id)
    .bind(since)
    .bind(except)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().flat_map(|j| j.0).collect())
}

/// Longest a failed call's error is kept in a pass's summary.
const FAILED_CALL_CHARS: i32 = 300;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailedCall {
    pub name: Option<String>,
    pub server: Option<String>,
    pub error: Option<String>,
    /// The result never came back, so the call may have gone through.
    pub no_result: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PassCallSummary {
    pub call_count: i64,
    pub failed_calls: Vec<FailedCall>,
}

/// One assistant message's session, call count and failed calls.
type SummaryRow = (Uuid, i32, Option<Json<Vec<FailedCall>>>);

/// How many calls each pass made and which failed, keyed by its session id.
/// Counted in the database, since a pass's results run to megabytes and the
/// page only needs the tally and the errors.
pub async fn pass_call_summaries(
    db: &PgPool,
    chat_session_ids: &[Uuid],
) -> sqlx::Result<HashMap<Uuid, PassCallSummary>> {
    let mut summaries: HashMap<Uuid, PassCallSummary> = HashMap::new();
    if chat_session_ids.is_empty() {
        return Ok(summaries);
    }
    let rows: Vec<SummaryRow> = sqlx::query_as(
        "SELECT session_id, jsonb_array_length(coalesce(tool_calls, '[]'::jsonb)),
             (SELECT jsonb_agg(jsonb_build_object(
                 'name', c->>'name',
                 'server', c->>'server',
                 'error', left(c->>'result', $2),
                 'noResult', c->>'status' = 'pending' OR c->>'result' = $3))
              FROM jsonb_array_elements(coalesce(tool_calls, '[]'::jsonb)) AS c
              WHERE c->>'status' IN ('error', 'pending'))
         FROM chat_messages WHERE session_id = ANY($1) AND role = 'assistant'
         ORDER BY created_at",
    )
    .bind(chat_session_ids)
    .bind(FAILED_CALL_CHARS)
    .bind(CUT_SHORT_RESULT)
    .fetch_all(db)
    .await?;
    for (session_id, count, failed) in rows {
        let summary = summaries.entry(session_id).or_default();
        summary.call_count += i64::from(count);
        if let Some(failed) = failed {
            summary.failed_calls.extend(failed.0);
        }
    }
    Ok(summaries)
}

pub async fn get_pass(db: &PgPool, id: Uuid) -> sqlx::Result<Option<HeadsDownPass>> {
    sqlx::query_as("SELECT * FROM heads_down_passes WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// The last finished pass of a run: where the next one picks up.
pub async fn last_finished_pass(db: &PgPool, run_id: Uuid) -> sqlx::Result<Option<HeadsDownPass>> {
    sqlx::query_as(
        "SELECT * FROM heads_down_passes WHERE run_id = $1 AND finished_at IS NOT NULL
         ORDER BY started_at DESC LIMIT 1",
    )
    .bind(run_id)
    .fetch_optional(db)
    .await
}

/// The notes a pass left for later ones.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct PassNotes {
    pub notes: String,
    /// When that pass started.
    pub started_at: Timestamp,
}

/// The latest notes any pass of a run left. A pass that failed or had nothing
/// to say leaves none, and doesn't make the ones before it stale.
pub async fn last_pass_notes(db: &PgPool, run_id: Uuid) -> sqlx::Result<Option<PassNotes>> {
    sqlx::query_as(
        "SELECT notes, started_at FROM heads_down_passes WHERE run_id = $1 AND notes <> ''
         ORDER BY started_at DESC LIMIT 1",
    )
    .bind(run_id)
    .fetch_optional(db)
    .await
}

/// When the user last did something here: started the run, sent a message,
/// or answered.
pub async fn last_user_activity_at(db: &PgPool, run: &HeadsDownRun) -> sqlx::Result<DateTime<Utc>> {
    // Any status: the user was here to give an answer that was retired since.
    let latest: (Option<DateTime<Utc>>, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT (SELECT max(created_at) FROM heads_down_messages),
                (SELECT max(answered_at) FROM heads_down_questions
                 WHERE answered_by IS DISTINCT FROM 'decision-model')",
    )
    .fetch_one(db)
    .await?;
    Ok([Some(run.started_at.0), latest.0, latest.1]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(run.started_at.0))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn hashes_the_same_call_the_same_whatever_its_key_order() {
        assert_eq!(
            hash_args(&json!({ "a": 1, "b": [true, null] })),
            hash_args(&json!({ "b": [true, null], "a": 1 }))
        );
        assert_ne!(hash_args(&json!({ "a": 1 })), hash_args(&json!({ "a": 2 })));
    }

    #[test]
    fn writes_json_as_the_sidecar_did_for_the_hash() {
        assert_eq!(
            stable_json(&json!({ "z": 1.0, "a": "x\"y", "m": [1.5, {}] })),
            r#"{"a":"x\"y","m":[1.5,{}],"z":1}"#
        );
    }

    #[test]
    fn makes_a_choice_one_short_line() {
        assert_eq!(choice_label("  post <here>\n\nnow "), "post  here now");
        assert_eq!(choice_label(&"x".repeat(100)).len(), 80);
    }

    #[test]
    fn counts_the_stop_time_as_reached_within_a_second() {
        let now = Utc::now();
        let run = |stop_at: Option<DateTime<Utc>>| HeadsDownRun {
            id: Uuid::nil(),
            focus: None,
            status: RunStatus::Active,
            started_at: Timestamp(now),
            stopped_at: None,
            paused_at: None,
            stop_at: stop_at.map(Timestamp),
        };
        assert_eq!(ms_until_stop(None, now), None);
        assert_eq!(ms_until_stop(Some(&run(None)), now), None);
        assert_eq!(
            ms_until_stop(Some(&run(Some(now + Duration::milliseconds(900)))), now),
            Some(0)
        );
        assert_eq!(
            ms_until_stop(Some(&run(Some(now + Duration::seconds(60)))), now),
            Some(60_000)
        );
    }
}
