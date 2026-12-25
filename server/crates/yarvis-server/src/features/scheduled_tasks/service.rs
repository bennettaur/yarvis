//! Scheduled tasks: prompts the assistant leaves for itself to run later in
//! the chat they came from. "I'm getting my PRs mergeable" can become a task
//! that checks on them in an hour; "this week's goals are…" can become a
//! mid-week check-in. A task watching something unfinished schedules the next
//! one.

use chrono::{DateTime, Duration, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_llm::error::redact_secrets;

use crate::features::chat::tool_family::ScheduledTaskOrigin;
use crate::features::heads_down::control::PASS_LEASE_NAME;
use crate::features::web::extract::has_invisible_chars;

/// How many times a chain may re-schedule itself. A CI run checked every ten
/// minutes for four hours fits; a condition that never comes true stops
/// costing model calls once this is reached.
pub const MAX_SCHEDULED_TASK_ATTEMPTS: u32 = 24;

/// Pending tasks one chat may hold, so a confused turn can't queue dozens.
pub const MAX_PENDING_PER_SESSION: usize = 5;

/// The scheduler ticks once a minute, so a shorter delay would not fire sooner.
pub const MIN_DELAY_MINUTES: i64 = 1;

/// The shortest gap between runs of a chain. Each run replays the whole chat,
/// so a watch that re-checks every minute would spend a turn a minute for
/// nothing.
pub const MIN_RESCHEDULE_DELAY_MINUTES: i64 = 5;

/// Two weeks: far enough for "check in on Friday" from a Monday, or next
/// week's planning. Anything longer is better as a scheduled job the user can
/// see.
pub const MAX_DELAY_MINUTES: i64 = 14 * 24 * 60;

/// Cap on the prompt, which is replayed into the chat as a turn of its own.
pub const MAX_PROMPT_CHARS: usize = 2_000;

pub const MAX_TITLE_CHARS: usize = 80;

/// Pending heads-down wake-ups across every pass. Each pass runs in a chat of
/// its own, so the per-chat cap doesn't hold them, and each one costs a pass.
pub const MAX_PENDING_WAKES: usize = 10;

/// Passes given the same wake-up before it is dropped, when none of them
/// finishes: a wake-up that breaks its pass mustn't break every later one.
const MAX_WAKE_DELIVERIES: i32 = 3;

/// One row of `chat_scheduled_tasks`.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ChatScheduledTask {
    pub id: Uuid,
    pub session_id: Uuid,
    pub title: String,
    pub prompt: String,
    #[sqlx(try_from = "String")]
    pub origin: ScheduledTaskOrigin,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub attempt: i32,
    pub parent_id: Option<Uuid>,
    pub due_at: DateTime<Utc>,
    /// `pending`, `fired` or `cancelled`.
    pub status: String,
    pub fired_at: Option<DateTime<Utc>>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Wakes heads-down mode for a full pass rather than running a turn.
    pub wakes_pass: bool,
    /// How many passes a wake-up has been given to.
    #[serde(skip)]
    pub wake_deliveries: i32,
}

impl TryFrom<String> for ScheduledTaskOrigin {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "chat" => Ok(Self::Chat),
            "heads-down" => Ok(Self::HeadsDown),
            other => Err(format!("unknown scheduled task origin: {other}")),
        }
    }
}

pub fn origin_name(origin: ScheduledTaskOrigin) -> &'static str {
    match origin {
        ScheduledTaskOrigin::Chat => "chat",
        ScheduledTaskOrigin::HeadsDown => "heads-down",
    }
}

pub struct ScheduleTaskInput {
    pub session_id: Uuid,
    pub title: String,
    pub prompt: String,
    pub delay_minutes: i64,
    pub origin: ScheduledTaskOrigin,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub attempt: u32,
    pub parent_id: Option<Uuid>,
    /// Wake heads-down mode for a full pass at the due time instead of
    /// running a turn.
    pub wakes_pass: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ScheduleError {
    /// A limit the model can act on; it goes back to it as the tool's answer.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

fn refused(message: impl Into<String>) -> ScheduleError {
    ScheduleError::Refused(message.into())
}

pub async fn schedule_task(
    db: &PgPool,
    input: ScheduleTaskInput,
    now: DateTime<Utc>,
) -> Result<ChatScheduledTask, ScheduleError> {
    if input.attempt > MAX_SCHEDULED_TASK_ATTEMPTS {
        return Err(refused(format!(
            "this chain has already run {MAX_SCHEDULED_TASK_ATTEMPTS} times; tell the user it still isn't done instead of scheduling another task"
        )));
    }
    if input.parent_id.is_some() && input.delay_minutes < MIN_RESCHEDULE_DELAY_MINUTES {
        return Err(refused(format!(
            "schedule the next run at least {MIN_RESCHEDULE_DELAY_MINUTES} minutes out"
        )));
    }
    if input.wakes_pass && input.delay_minutes < MIN_RESCHEDULE_DELAY_MINUTES {
        return Err(refused(format!(
            "schedule a wake-up at least {MIN_RESCHEDULE_DELAY_MINUTES} minutes out"
        )));
    }
    // The woken pass reads both; invisible text would reach it unseen on the page.
    if input.wakes_pass && has_invisible_chars(&format!("{}\n{}", input.title, input.prompt)) {
        return Err(refused("the title or prompt contains invisible characters"));
    }
    if input.wakes_pass && list_pending_wakes(db).await?.len() >= MAX_PENDING_WAKES {
        return Err(refused(format!(
            "heads-down mode already has {MAX_PENDING_WAKES} wake-ups scheduled; fold this into one of them"
        )));
    }
    if list_pending_scheduled_tasks(db, input.session_id)
        .await?
        .len()
        >= MAX_PENDING_PER_SESSION
    {
        return Err(refused(format!(
            "this chat already has {MAX_PENDING_PER_SESSION} pending scheduled tasks; cancel one first"
        )));
    }
    let row = sqlx::query_as(
        "INSERT INTO chat_scheduled_tasks
             (session_id, title, prompt, origin, provider, model, attempt, parent_id, wakes_pass, due_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         RETURNING *",
    )
    .bind(input.session_id)
    // Both are shown to the user and the prompt is replayed to the model; a
    // token the model copied out of a log must not be kept.
    .bind(redact_secrets(&collapse_whitespace(&input.title)))
    .bind(redact_secrets(&input.prompt))
    .bind(origin_name(input.origin))
    .bind(input.provider)
    .bind(input.model)
    .bind(i32::try_from(input.attempt).unwrap_or(i32::MAX))
    .bind(input.parent_id)
    .bind(input.wakes_pass)
    .bind(now + Duration::minutes(input.delay_minutes))
    .fetch_one(db)
    .await?;
    Ok(row)
}

/// Earliest due first.
pub async fn list_pending_scheduled_tasks(
    db: &PgPool,
    session_id: Uuid,
) -> sqlx::Result<Vec<ChatScheduledTask>> {
    sqlx::query_as(
        "SELECT * FROM chat_scheduled_tasks
         WHERE session_id = $1 AND status = 'pending' ORDER BY due_at",
    )
    .bind(session_id)
    .fetch_all(db)
    .await
}

/// Cancels a pending task. Scoped to the chat, so a turn can only cancel what
/// its own conversation scheduled.
pub async fn cancel_scheduled_task(db: &PgPool, session_id: Uuid, id: Uuid) -> sqlx::Result<bool> {
    let done = sqlx::query(
        "UPDATE chat_scheduled_tasks SET status = 'cancelled'
         WHERE id = $1 AND session_id = $2 AND status = 'pending'",
    )
    .bind(id)
    .bind(session_id)
    .execute(db)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Every chat's pending tasks and heads-down wake-ups, earliest due first, for
/// the user's own list. A wake-up whose pass didn't finish is still waiting for
/// the next one, until [`claim_due_wakes`] would no longer give it out.
pub async fn list_all_pending_scheduled_tasks(db: &PgPool) -> sqlx::Result<Vec<ChatScheduledTask>> {
    sqlx::query_as(
        "SELECT * FROM chat_scheduled_tasks
         WHERE status = 'pending'
            OR (wakes_pass AND status = 'fired' AND delivered_at IS NULL AND wake_deliveries < $1)
         ORDER BY due_at",
    )
    .bind(MAX_WAKE_DELIVERIES)
    .fetch_all(db)
    .await
}

#[derive(Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    Cancelled,
    /// A heads-down pass was given this wake-up and is still running.
    InPass,
    /// Already run, delivered or cancelled, or never there.
    Gone,
}

/// Cancels a task from any chat that is still waiting, for the user's own
/// route. Never for an agent tool, which goes through [`cancel_scheduled_task`].
/// While a pass holds the lease a fired wake-up is already in its prompt, so
/// only one a pass left unfinished can be cancelled.
pub async fn cancel_any_scheduled_task(db: &PgPool, id: Uuid) -> sqlx::Result<CancelOutcome> {
    let done = sqlx::query(
        "UPDATE chat_scheduled_tasks SET status = 'cancelled'
         WHERE id = $1
           AND (status = 'pending'
                OR (wakes_pass AND status = 'fired' AND delivered_at IS NULL
                    AND NOT EXISTS (SELECT 1 FROM job_runs
                                    WHERE name = $2 AND lease_until > now())))",
    )
    .bind(id)
    .bind(PASS_LEASE_NAME)
    .execute(db)
    .await?;
    if done.rows_affected() > 0 {
        return Ok(CancelOutcome::Cancelled);
    }
    let in_pass: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM chat_scheduled_tasks
         WHERE id = $1 AND wakes_pass AND status = 'fired' AND delivered_at IS NULL)",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    Ok(if in_pass {
        CancelOutcome::InPass
    } else {
        CancelOutcome::Gone
    })
}

/// Marks the due tasks fired and returns them, earliest due first.
///
/// Fired before the turn runs, not after: a server that dies mid-turn then
/// loses one run rather than replaying it into the chat on every restart.
pub async fn claim_due_scheduled_tasks(
    db: &PgPool,
    now: DateTime<Utc>,
    limit: i64,
) -> sqlx::Result<Vec<ChatScheduledTask>> {
    let mut rows: Vec<ChatScheduledTask> = sqlx::query_as(
        "UPDATE chat_scheduled_tasks SET status = 'fired', fired_at = $1
         WHERE status = 'pending' AND id IN (
             SELECT id FROM chat_scheduled_tasks
             -- Wake-ups are the heads-down loop's to claim, in a pass.
             WHERE status = 'pending' AND due_at <= $1 AND NOT wakes_pass
             ORDER BY due_at LIMIT $2
             FOR UPDATE SKIP LOCKED)
         RETURNING *",
    )
    .bind(now)
    .bind(limit)
    .fetch_all(db)
    .await?;
    rows.sort_by_key(|r| r.due_at);
    Ok(rows)
}

/// Heads-down wake-ups still waiting, soonest first.
pub async fn list_pending_wakes(db: &PgPool) -> sqlx::Result<Vec<ChatScheduledTask>> {
    sqlx::query_as(
        "SELECT * FROM chat_scheduled_tasks
         WHERE status = 'pending' AND wakes_pass ORDER BY due_at",
    )
    .fetch_all(db)
    .await
}

/// Marks the wake-ups that have come due fired and returns them, for the pass
/// about to start, along with those given to passes that didn't finish. Each
/// one is counted before the pass runs, so a pass that crashes the server uses
/// up a delivery too, and none is given more than [`MAX_WAKE_DELIVERIES`] times.
pub async fn claim_due_wakes(
    db: &PgPool,
    now: DateTime<Utc>,
) -> sqlx::Result<Vec<ChatScheduledTask>> {
    let mut rows: Vec<ChatScheduledTask> = sqlx::query_as(
        "UPDATE chat_scheduled_tasks SET status = 'fired', fired_at = COALESCE(fired_at, $1),
             wake_deliveries = wake_deliveries + 1
         WHERE wakes_pass AND ((status = 'pending' AND due_at <= $1)
             OR (status = 'fired' AND delivered_at IS NULL AND wake_deliveries < $2))
         RETURNING *",
    )
    .bind(now)
    .bind(MAX_WAKE_DELIVERIES)
    .fetch_all(db)
    .await?;
    rows.sort_by_key(|r| r.due_at);
    Ok(rows)
}

/// Takes back a delivery from a pass whose model never answered, so a provider
/// that is down doesn't use a wake-up's deliveries up.
pub async fn return_wakes(db: &PgPool, ids: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE chat_scheduled_tasks SET wake_deliveries = wake_deliveries - 1 WHERE id = ANY($1)",
    )
    .bind(ids)
    .execute(db)
    .await?;
    Ok(())
}

/// Records that a pass given these wake-ups finished, so no later one is.
pub async fn mark_wakes_delivered(db: &PgPool, ids: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query("UPDATE chat_scheduled_tasks SET delivered_at = now() WHERE id = ANY($1)")
        .bind(ids)
        .execute(db)
        .await?;
    Ok(())
}

/// Cancels every wake-up still pending or not yet given to a pass that
/// finished, for when heads-down mode stops: they belong to the run.
pub async fn cancel_pending_wakes(db: &PgPool) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE chat_scheduled_tasks SET status = 'cancelled'
         WHERE wakes_pass
           AND (status = 'pending' OR (status = 'fired' AND delivered_at IS NULL))",
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Returns false when the task is gone, deleted along with its chat.
pub async fn record_scheduled_task_error(db: &PgPool, id: Uuid, error: &str) -> sqlx::Result<bool> {
    let updated = sqlx::query("UPDATE chat_scheduled_tasks SET error = $2 WHERE id = $1")
        .bind(id)
        .bind(error)
        .execute(db)
        .await?;
    Ok(updated.rows_affected() > 0)
}

/// Whether the task's own turn scheduled the next run of its chain.
pub async fn has_follow_up(db: &PgPool, scheduled_task: &ChatScheduledTask) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM chat_scheduled_tasks
                        WHERE parent_id = $1 AND status = 'pending')",
    )
    .bind(scheduled_task.id)
    .fetch_one(db)
    .await
}

/// One line: a title with a newline in it could pose as a second header.
pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
