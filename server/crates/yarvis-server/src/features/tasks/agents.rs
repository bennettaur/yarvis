//! What a coding agent may do to the task list over the MCP endpoint.
//!
//! The endpoint's token is no strong boundary, so the limits are here. An agent
//! only reaches tasks the user owns, never the assistant's plan. It can rewrite
//! or reopen only tasks an agent reported: on the others it can add a progress
//! note, say it is working on one, and complete it, none of which loses
//! anything the user wrote. There is no delete.

use chrono::NaiveDate;
use sqlx::types::Json as SqlJson;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::{
    EventType, ProgressNote, Task, TaskReporter, TaskScope, TaskStage, TaskStatus, emit_task_event,
};

/// Most open tasks agents may have on the list at once, all of them together
/// since an unproven client can't be told apart. Only there to stop a runaway
/// loop from burying the user's own.
const MAX_OPEN_AGENT_TASKS: i64 = 100;

/// Most progress notes a task holds before an agent is refused another.
const MAX_PROGRESS_NOTES: usize = 50;

/// Marks the events these calls log.
const EVENT_SOURCE: &str = "mcp";

#[derive(Debug, thiserror::Error)]
pub enum AgentTaskError {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    /// Something the caller can fix, in words for it.
    #[error("{0}")]
    Refused(String),
}

fn refused(message: impl Into<String>) -> AgentTaskError {
    AgentTaskError::Refused(message.into())
}

pub struct AgentTask {
    pub title: String,
    pub details: Option<String>,
    pub scope: TaskScope,
    pub target_date: Option<NaiveDate>,
    pub reporter_name: Option<String>,
    pub workspace_id: Option<Uuid>,
}

pub async fn create(db: &PgPool, input: AgentTask) -> Result<Task, AgentTaskError> {
    let mut tx = db.begin().await?;
    // Held to the end of the insert, so parallel calls can't all pass the count.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('agent-tasks'))")
        .execute(&mut *tx)
        .await?;
    refuse_past_open_cap(&mut tx).await?;
    // The workspace is the caller's claim, so one that doesn't exist is dropped.
    let task: Task = sqlx::query_as(
        "INSERT INTO tasks
           (title, notes, scope, target_date, reporter, reporter_name, reporter_workspace_id)
         VALUES ($1, $2, $3, $4, 'agent', $5, (SELECT id FROM workspaces WHERE id = $6))
         RETURNING *",
    )
    .bind(input.title.trim())
    .bind(input.details)
    .bind(input.scope)
    .bind(input.target_date)
    .bind(input.reporter_name)
    .bind(input.workspace_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    emit_task_event(db, EventType::TaskCreated, EVENT_SOURCE, &task).await;
    Ok(task)
}

async fn refuse_past_open_cap(db: &mut PgConnection) -> Result<(), AgentTaskError> {
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks WHERE reporter = 'agent' AND status = 'open'",
    )
    .fetch_one(db)
    .await?;
    if open >= MAX_OPEN_AGENT_TASKS {
        return Err(refused(format!(
            "Coding agents already have {MAX_OPEN_AGENT_TASKS} open tasks on the list, the most Yarvis holds. Complete some with complete_task first."
        )));
    }
    Ok(())
}

/// A field left `None` is left alone; an inner `None` clears it.
#[derive(Debug, Default)]
pub struct AgentTaskPatch {
    pub title: Option<String>,
    pub details: Option<Option<String>>,
    pub scope: Option<TaskScope>,
    pub target_date: Option<Option<NaiveDate>>,
    pub progress: Option<AgentProgress>,
    /// Added to the progress log.
    pub note: Option<String>,
}

/// Where an agent can say an open task stands. Finishing is [`complete`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentProgress {
    Open,
    InProgress,
    Blocked,
}

impl AgentProgress {
    fn stage(self) -> Option<TaskStage> {
        match self {
            Self::Open => None,
            Self::InProgress => Some(TaskStage::InProgress),
            Self::Blocked => Some(TaskStage::Blocked),
        }
    }
}

pub async fn update(db: &PgPool, id: Uuid, patch: AgentTaskPatch) -> Result<Task, AgentTaskError> {
    let mut tx = db.begin().await?;
    let mut task = lock_users_task(&mut tx, id).await?;
    let agents_own = task.reporter == TaskReporter::Agent;
    let rewrites = patch.title.is_some()
        || patch.details.is_some()
        || patch.scope.is_some()
        || patch.target_date.is_some();
    if rewrites && !agents_own {
        return Err(refused(
            "A coding agent didn't add this task, so its title, details, scope and date aren't yours to change. Add a `note` instead.",
        ));
    }
    if let Some(title) = patch.title {
        task.title = title.trim().to_string();
    }
    if let Some(details) = patch.details {
        task.notes = details;
    }
    if let Some(scope) = patch.scope {
        task.scope = scope;
    }
    if let Some(date) = patch.target_date {
        task.target_date = date;
    }
    if let Some(progress) = patch.progress {
        if task.status == TaskStatus::Done {
            if !agents_own {
                return Err(refused(
                    "This task is done, and only the user can reopen one a coding agent didn't add.",
                ));
            }
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext('agent-tasks'))")
                .execute(&mut *tx)
                .await?;
            refuse_past_open_cap(&mut tx).await?;
        }
        task.status = TaskStatus::Open;
        task.stage = progress.stage();
        task.completed_at = None;
    }
    if let Some(note) = patch.note {
        add_note(&mut task, note)?;
    }
    let task = save(&mut tx, &task).await?;
    tx.commit().await?;
    Ok(task)
}

/// Marks a task done. One already done keeps the time it was finished.
pub async fn complete(db: &PgPool, id: Uuid, note: Option<String>) -> Result<Task, AgentTaskError> {
    let mut tx = db.begin().await?;
    let mut task = lock_users_task(&mut tx, id).await?;
    let finishes = task.status == TaskStatus::Open;
    if finishes {
        task.status = TaskStatus::Done;
        task.stage = None;
        task.completed_at = Some(Timestamp::now());
    }
    if let Some(note) = note {
        add_note(&mut task, note)?;
    }
    let task = save(&mut tx, &task).await?;
    tx.commit().await?;
    if finishes {
        emit_task_event(db, EventType::TaskCompleted, EVENT_SOURCE, &task).await;
    }
    Ok(task)
}

/// The task, locked so two sessions' notes can't overwrite each other. One
/// Yarvis owns reads as missing.
async fn lock_users_task(db: &mut PgConnection, id: Uuid) -> Result<Task, AgentTaskError> {
    sqlx::query_as("SELECT * FROM tasks WHERE id = $1 AND owner = 'user' FOR UPDATE")
        .bind(id)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| refused(format!("No task {id}. Call list_tasks for current ids.")))
}

fn add_note(task: &mut Task, text: String) -> Result<(), AgentTaskError> {
    if task.progress.0.len() >= MAX_PROGRESS_NOTES {
        return Err(refused(format!(
            "This task already has {MAX_PROGRESS_NOTES} progress notes, the most it holds."
        )));
    }
    task.progress.0.push(ProgressNote {
        at: Timestamp::now().to_js_string(),
        text,
        by: Some(TaskReporter::Agent),
    });
    Ok(())
}

async fn save(db: &mut PgConnection, task: &Task) -> sqlx::Result<Task> {
    sqlx::query_as(
        "UPDATE tasks
         SET title = $2, notes = $3, scope = $4, target_date = $5, status = $6, stage = $7,
             completed_at = $8, progress = $9, updated_at = now()
         WHERE id = $1 RETURNING *",
    )
    .bind(task.id)
    .bind(&task.title)
    .bind(&task.notes)
    .bind(task.scope)
    .bind(task.target_date)
    .bind(task.status)
    .bind(task.stage)
    .bind(task.completed_at)
    .bind(SqlJson(&task.progress.0))
    .fetch_one(db)
    .await
}
