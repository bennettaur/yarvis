//! The `offload_tasks` queue: adding a task, claiming the next one under the
//! concurrency limit, and settling it.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_llm::error::redact_secrets;

/// Serializes claims and enqueues across instances, so two can't both see a
/// free slot, or room under a cap, and both take it.
const QUEUE_LOCK_KEY: i64 = 0x6f_6666_6c6f_6164; // "offload" in ASCII

/// A running task whose heartbeat is older than this belonged to a server
/// that stopped. Several heartbeats long, so a slow database round trip
/// doesn't fail a live task.
const STALE_AFTER_SECS: i64 = 120;

/// Most tasks one workspace may have waiting. A session looping on
/// `offload_task` would otherwise bury everyone else's tasks.
pub const MAX_QUEUED_PER_WORKSPACE: i64 = 20;

/// Most tasks waiting across every workspace. The workspace header is the
/// caller's choice, so the per-workspace cap alone doesn't bound the queue.
pub const MAX_QUEUED_TOTAL: i64 = 50;

/// How long a finished task is kept. Its context can hold pasted logs, and
/// nothing reads a task once its session has collected the result.
const KEEP_FINISHED_DAYS: i32 = 7;

/// Longest answer kept. The point of offloading is a short answer, and this
/// one is read back into the session's context.
const MAX_RESULT_CHARS: usize = 8000;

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
    /// Who does the work: `yarvis` for the Yarvis agent, `harness` for a
    /// coding harness in a worktree.
    pub assistant: String,
    pub task: String,
    pub context: Option<String>,
    /// A harness task's repo folder, branch and base, as the session asked.
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub base: Option<String>,
    pub status: TaskStatus,
    pub result: Option<String>,
    pub error: Option<String>,
    /// Where a harness task worked and what it committed.
    pub work: Option<Value>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// A macro rather than a const so the queries can `concat!` it: sqlx refuses
/// a query string built at runtime.
macro_rules! columns {
    () => {
        "id, workspace_id, assistant, task, context, repo, branch, base, status, \
         result, error, work, created_at, started_at, finished_at"
    };
}

pub struct NewTask<'a> {
    pub workspace_id: Option<Uuid>,
    pub assistant: &'a str,
    pub task: &'a str,
    pub context: Option<&'a str>,
    pub repo: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub base: Option<&'a str>,
}

/// How a task's run ended well: the answer, and for a harness task where it
/// worked.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Finished {
    pub text: String,
    pub work: Option<Value>,
}

impl From<String> for Finished {
    fn from(text: String) -> Self {
        Self { text, work: None }
    }
}

#[derive(Debug)]
pub enum EnqueueError {
    /// The caller's workspace has [`MAX_QUEUED_PER_WORKSPACE`] waiting.
    WorkspaceFull,
    /// [`MAX_QUEUED_TOTAL`] are waiting across every workspace.
    QueueFull,
    /// The workspace the header names doesn't exist.
    NoSuchWorkspace,
    /// Another task waiting or running works on the same branch.
    BranchBusy,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for EnqueueError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

pub async fn enqueue(db: &PgPool, input: NewTask<'_>) -> Result<OffloadTask, EnqueueError> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(QUEUE_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    let (total, mine): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(*) FILTER (WHERE workspace_id IS NOT DISTINCT FROM $1)
         FROM offload_tasks WHERE status = 'queued'",
    )
    .bind(input.workspace_id)
    .fetch_one(&mut *tx)
    .await?;
    if mine >= MAX_QUEUED_PER_WORKSPACE {
        return Err(EnqueueError::WorkspaceFull);
    }
    if total >= MAX_QUEUED_TOTAL {
        return Err(EnqueueError::QueueFull);
    }
    if let Some(branch) = input.branch {
        let busy: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM offload_tasks
             WHERE status IN ('queued', 'running') AND workspace_id IS NOT DISTINCT FROM $1
               AND repo IS NOT DISTINCT FROM $2 AND branch = $3)",
        )
        .bind(input.workspace_id)
        .bind(input.repo)
        .bind(branch)
        .fetch_one(&mut *tx)
        .await?;
        if busy {
            return Err(EnqueueError::BranchBusy);
        }
    }
    let task = sqlx::query_as(concat!(
        "INSERT INTO offload_tasks (workspace_id, assistant, task, context, repo, branch, base)
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING ",
        columns!()
    ))
    .bind(input.workspace_id)
    .bind(input.assistant)
    .bind(redact_secrets(input.task))
    .bind(input.context.map(redact_secrets))
    .bind(input.repo)
    .bind(input.branch)
    .bind(input.base)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        let missing_workspace = e
            .as_database_error()
            .is_some_and(|d| d.is_foreign_key_violation());
        if missing_workspace {
            EnqueueError::NoSuchWorkspace
        } else {
            EnqueueError::Db(e)
        }
    })?;
    tx.commit().await?;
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

/// Just a task's status, for a caller polling until it finishes.
pub async fn task_status(
    db: &PgPool,
    id: Uuid,
    workspace_id: Option<Uuid>,
) -> sqlx::Result<Option<TaskStatus>> {
    sqlx::query_scalar(
        "SELECT status FROM offload_tasks
         WHERE id = $1 AND workspace_id IS NOT DISTINCT FROM $2",
    )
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
        .bind(QUEUE_LOCK_KEY)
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
        // Committed, not dropped: a full queue is when the stale sweep above
        // matters most, since a dead task is what holds the slot.
        tx.commit().await?;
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
pub async fn finish(db: &PgPool, id: Uuid, outcome: Result<Finished, String>) -> sqlx::Result<()> {
    let (status, result, error, work) = match outcome {
        Ok(done) => (
            TaskStatus::Succeeded,
            Some(truncate_result(&done.text)),
            None,
            done.work,
        ),
        Err(e) => (TaskStatus::Failed, None, Some(truncate_result(&e)), None),
    };
    sqlx::query(
        "UPDATE offload_tasks
         SET status = $2, result = $3, error = $4, work = $5, finished_at = now()
         WHERE id = $1 AND status = 'running'",
    )
    .bind(id)
    .bind(status)
    .bind(result)
    .bind(error)
    .bind(work)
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

/// Deletes finished tasks past [`KEEP_FINISHED_DAYS`]. Answers how many.
pub async fn prune_finished(db: &PgPool) -> sqlx::Result<u64> {
    Ok(sqlx::query(
        "DELETE FROM offload_tasks
         WHERE status IN ('succeeded', 'failed', 'cancelled')
           AND finished_at < now() - make_interval(days => $1)",
    )
    .bind(KEEP_FINISHED_DAYS)
    .execute(db)
    .await?
    .rows_affected())
}

/// Cuts text past [`MAX_RESULT_CHARS`], saying it did, after redacting
/// anything shaped like a credential, since it is stored and shown.
fn truncate_result(text: &str) -> String {
    let text = redact_secrets(text);
    match text.char_indices().nth(MAX_RESULT_CHARS) {
        Some((at, _)) => format!("{}\n…(truncated)", &text[..at]),
        None => text,
    }
}
