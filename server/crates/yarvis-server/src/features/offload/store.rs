//! The `offload_tasks` queue: adding a task, claiming the next one under the
//! concurrency limit, and settling it.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

/// Serializes claims across instances, so two can't both see a free slot and
/// both take it. Any constant unique among the app's advisory locks.
const CLAIM_LOCK_KEY: i64 = 0x6f_6666_6c6f_6164;

/// A running task whose heartbeat is older than this belonged to a server
/// that stopped. Several heartbeats long, so a slow database round trip
/// doesn't fail a live task.
pub const STALE_AFTER_SECS: i64 = 120;

/// Most tasks one workspace may have waiting. A session looping on
/// `offload_task` would otherwise bury everyone else's tasks.
pub const MAX_QUEUED_PER_WORKSPACE: i64 = 20;

/// Longest answer kept. The point of offloading is a short answer, and this
/// one is read back into the session's context.
pub const MAX_RESULT_CHARS: usize = 8000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "offload_task_status", rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl TaskStatus {
    pub fn is_finished(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct OffloadTask {
    pub id: Uuid,
    pub workspace_id: Option<Uuid>,
    pub assistant: String,
    pub task: String,
    pub context: Option<String>,
    pub status: TaskStatus,
    pub result: Option<String>,
    pub error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// A macro rather than a const so the queries can `concat!` it: sqlx refuses
/// a query string built at runtime.
macro_rules! columns {
    () => {
        "id, workspace_id, assistant, task, context, status, result, error, \
         created_at, started_at, finished_at"
    };
}

pub struct NewTask<'a> {
    pub workspace_id: Option<Uuid>,
    pub assistant: &'a str,
    pub task: &'a str,
    pub context: Option<&'a str>,
}

#[derive(Debug)]
pub enum EnqueueError {
    QueueFull,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for EnqueueError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

pub async fn enqueue(db: &PgPool, input: NewTask<'_>) -> Result<OffloadTask, EnqueueError> {
    let waiting: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM offload_tasks
         WHERE status = 'queued' AND workspace_id IS NOT DISTINCT FROM $1",
    )
    .bind(input.workspace_id)
    .fetch_one(db)
    .await?;
    if waiting >= MAX_QUEUED_PER_WORKSPACE {
        return Err(EnqueueError::QueueFull);
    }
    let task = sqlx::query_as(concat!(
        "INSERT INTO offload_tasks (workspace_id, assistant, task, context)
         VALUES ($1, $2, $3, $4) RETURNING ",
        columns!()
    ))
    .bind(input.workspace_id)
    .bind(input.assistant)
    .bind(input.task)
    .bind(input.context)
    .fetch_one(db)
    .await?;
    Ok(task)
}

/// A task, if it belongs to `workspace_id`: the caller's own workspace, or
/// no workspace for a caller that names none.
pub async fn get_task(
    db: &PgPool,
    id: Uuid,
    workspace_id: Option<Uuid>,
) -> sqlx::Result<Option<OffloadTask>> {
    sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM offload_tasks WHERE id = $1 AND workspace_id IS NOT DISTINCT FROM $2"
    ))
    .bind(id)
    .bind(workspace_id)
    .fetch_optional(db)
    .await
}

/// Where a queued task stands: 1 means it starts at the next free slot.
pub async fn queue_position(db: &PgPool, task: &OffloadTask) -> sqlx::Result<i64> {
    let ahead: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM offload_tasks
         WHERE status = 'queued' AND (created_at, id) < ($1, $2)",
    )
    .bind(task.created_at)
    .bind(task.id)
    .fetch_one(db)
    .await?;
    Ok(ahead + 1)
}

pub async fn running_count(db: &PgPool) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM offload_tasks WHERE status = 'running'")
        .fetch_one(db)
        .await
}

/// Fails running tasks whose server stopped, then claims the oldest queued
/// task for `runner` if fewer than `max_running` are running.
pub async fn claim_next(
    db: &PgPool,
    max_running: u32,
    runner: &str,
) -> sqlx::Result<Option<OffloadTask>> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CLAIM_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE offload_tasks
         SET status = 'failed', finished_at = now(),
             error = 'The Yarvis server running this task stopped before it finished.'
         WHERE status = 'running' AND heartbeat_at < now() - make_interval(secs => $1)",
    )
    .bind(STALE_AFTER_SECS as f64)
    .execute(&mut *tx)
    .await?;
    let running: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM offload_tasks WHERE status = 'running'")
            .fetch_one(&mut *tx)
            .await?;
    if running >= i64::from(max_running) {
        return Ok(None);
    }
    // A cancel doesn't take the claim lock, so the status is checked again
    // where the row is taken.
    let claimed = sqlx::query_as(concat!(
        "UPDATE offload_tasks
         SET status = 'running', started_at = now(), heartbeat_at = now(), runner = $1
         WHERE id = (
             SELECT id FROM offload_tasks WHERE status = 'queued'
             ORDER BY created_at, id LIMIT 1 FOR UPDATE
         ) AND status = 'queued'
         RETURNING ",
        columns!()
    ))
    .bind(runner)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(claimed)
}

/// Shows the task's runner is alive, and answers its status, so the runner
/// sees a cancel sent through another instance.
pub async fn heartbeat(db: &PgPool, id: Uuid) -> sqlx::Result<Option<TaskStatus>> {
    sqlx::query_scalar(
        "UPDATE offload_tasks SET heartbeat_at = now()
         WHERE id = $1 AND status = 'running' RETURNING status",
    )
    .bind(id)
    .fetch_optional(db)
    .await
}

/// Records how a running task ended. A task cancelled meanwhile stays
/// cancelled.
pub async fn finish(db: &PgPool, id: Uuid, outcome: Result<String, String>) -> sqlx::Result<()> {
    let (status, result, error) = match outcome {
        Ok(text) => (TaskStatus::Succeeded, Some(cap(&text)), None),
        Err(e) => (TaskStatus::Failed, None, Some(cap(&e))),
    };
    sqlx::query(
        "UPDATE offload_tasks SET status = $2, result = $3, error = $4, finished_at = now()
         WHERE id = $1 AND status = 'running'",
    )
    .bind(id)
    .bind(status)
    .bind(result)
    .bind(error)
    .execute(db)
    .await?;
    Ok(())
}

/// Cancels a queued or running task of `workspace_id`. Answers the task as
/// it stands afterwards, or `None` when there is no such task.
pub async fn cancel(
    db: &PgPool,
    id: Uuid,
    workspace_id: Option<Uuid>,
) -> sqlx::Result<Option<OffloadTask>> {
    sqlx::query(
        "UPDATE offload_tasks SET status = 'cancelled', finished_at = now()
         WHERE id = $1 AND workspace_id IS NOT DISTINCT FROM $2
           AND status IN ('queued', 'running')",
    )
    .bind(id)
    .bind(workspace_id)
    .execute(db)
    .await?;
    get_task(db, id, workspace_id).await
}

fn cap(text: &str) -> String {
    match text.char_indices().nth(MAX_RESULT_CHARS) {
        Some((at, _)) => format!("{}\n…(truncated)", &text[..at]),
        None => text.to_string(),
    }
}
