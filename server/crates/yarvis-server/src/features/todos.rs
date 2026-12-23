//! The assistant's own todo list: the [`super::tasks`] that Yarvis owns.
//!
//! These are things the agent has taken on ("draft the demo script before
//! Thursday's review"), so it can carry state between conversations instead of
//! re-deriving its intentions every turn. They share a table with the user's
//! tasks, and every query here is held to `owner = 'yarvis'`, so a todo tool
//! can't reach a task of the user's. They are kept off the MCP endpoint, where
//! a Claude Code session would be one agent editing another's plan.

pub mod tools;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::events::{EventType, NewEvent, emit_event};
pub use super::tasks::ProgressNote as TodoNote;
use super::tasks::{Task, TaskStage, TaskStatus};
use super::{Patch, QueryPairs, json_body, parse_uuid};
use crate::AppState;
use crate::error::{ApiError, ApiResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "agent_todo_status", rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Blocked,
    Done,
    WontDo,
}

impl TodoStatus {
    /// The statuses that mean the todo is still live, the default listing.
    pub const OPEN: [Self; 3] = [Self::Pending, Self::InProgress, Self::Blocked];

    fn is_closed(self) -> bool {
        matches!(self, Self::Done | Self::WontDo)
    }

    /// How a task row holds this status.
    fn columns(self) -> (TaskStatus, Option<TaskStage>) {
        match self {
            Self::Pending => (TaskStatus::Open, None),
            Self::InProgress => (TaskStatus::Open, Some(TaskStage::InProgress)),
            Self::Blocked => (TaskStatus::Open, Some(TaskStage::Blocked)),
            Self::Done => (TaskStatus::Done, None),
            Self::WontDo => (TaskStatus::Done, Some(TaskStage::WontDo)),
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "pending" => Some(Self::Pending),
            "in_progress" => Some(Self::InProgress),
            "blocked" => Some(Self::Blocked),
            "done" => Some(Self::Done),
            "wont_do" => Some(Self::WontDo),
            _ => None,
        }
    }
}

/// Postgres's `project_item_priority` lists its labels most urgent first, so
/// `ORDER BY priority` sorts by urgency.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "project_item_priority", rename_all = "snake_case")]
pub enum Priority {
    Urgent,
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Todo {
    pub id: Uuid,
    pub title: String,
    pub details: Option<String>,
    pub status: TodoStatus,
    pub priority: Priority,
    pub project_id: Option<Uuid>,
    pub due_at: Option<Timestamp>,
    pub notes: sqlx::types::Json<Vec<TodoNote>>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub closed_at: Option<Timestamp>,
}

/// A `tasks` row's columns under a [`Todo`]'s names.
const TODO_COLUMNS: &str = "id, title, notes AS details,
    (CASE WHEN stage IS NOT NULL THEN stage::text
          WHEN status = 'done' THEN 'done'
          ELSE 'pending' END)::agent_todo_status AS status,
    coalesce(priority, 'medium') AS priority, project_id, due_at, progress AS notes,
    created_at, updated_at, completed_at AS closed_at";

#[derive(Debug, Default)]
pub struct NewTodo {
    pub title: String,
    pub details: Option<String>,
    pub priority: Option<Priority>,
    pub project_id: Option<Uuid>,
    pub due_at: Option<Timestamp>,
}

/// What a patch changes; a field left `None` is left alone, and an inner
/// `None` clears it.
#[derive(Debug, Default)]
pub struct TodoPatch {
    pub title: Option<String>,
    pub details: Option<Option<String>>,
    pub status: Option<TodoStatus>,
    pub priority: Option<Priority>,
    pub project_id: Option<Option<Uuid>>,
    pub due_at: Option<Option<Timestamp>>,
    /// Appended to the progress log rather than replacing it.
    pub note: Option<String>,
}

#[derive(Debug, Default)]
pub struct ListTodos {
    /// The open statuses when `None`.
    pub statuses: Option<Vec<TodoStatus>>,
    pub project_id: Option<Uuid>,
    /// Only todos due at or before this instant, or with no due date.
    pub due_by: Option<Timestamp>,
}

pub async fn create_todo(db: &PgPool, input: NewTodo) -> sqlx::Result<Todo> {
    // `scope` means nothing for a task Yarvis owns, but the column needs a value.
    let row: Todo = sqlx::query_as(AssertSqlSafe(format!(
        "INSERT INTO tasks (title, notes, priority, project_id, due_at, scope, owner, reporter)
         VALUES ($1, $2, $3, $4, $5, 'weekly', 'yarvis', 'yarvis') RETURNING {TODO_COLUMNS}"
    )))
    .bind(input.title.trim())
    .bind(input.details)
    .bind(input.priority.unwrap_or(Priority::Medium))
    .bind(input.project_id)
    .bind(input.due_at)
    .fetch_one(db)
    .await?;
    emit_event(
        db,
        NewEvent {
            source: Some("todos"),
            payload: Some(json!({
                "todoId": row.id, "title": row.title, "priority": row.priority
            })),
            ..NewEvent::new(EventType::TodoCreated)
        },
    )
    .await;
    Ok(row)
}

pub async fn get_todo(db: &PgPool, id: Uuid) -> sqlx::Result<Option<Todo>> {
    sqlx::query_as(AssertSqlSafe(format!(
        "SELECT {TODO_COLUMNS} FROM tasks WHERE id = $1 AND owner = 'yarvis'"
    )))
    .bind(id)
    .fetch_optional(db)
    .await
}

/// Live todos first, most urgent first, then soonest due.
pub async fn list_todos(db: &PgPool, options: &ListTodos) -> sqlx::Result<Vec<Todo>> {
    let statuses = options
        .statuses
        .clone()
        .unwrap_or_else(|| TodoStatus::OPEN.to_vec());
    let mut query: QueryBuilder<Postgres> = QueryBuilder::new(format!(
        "SELECT * FROM (SELECT {TODO_COLUMNS} FROM tasks WHERE owner = 'yarvis') todos WHERE true"
    ));
    if !statuses.is_empty() {
        query
            .push(" AND status = ANY(")
            .push_bind(statuses)
            .push(")");
    }
    if let Some(project_id) = options.project_id {
        query.push(" AND project_id = ").push_bind(project_id);
    }
    if let Some(due_by) = options.due_by {
        // An undated todo is never excluded by a deadline: "what is due this
        // week" should still surface the undated work it can do now.
        query
            .push(" AND (due_at IS NULL OR due_at <= ")
            .push_bind(due_by)
            .push(")");
    }
    query.push(" ORDER BY priority ASC, due_at ASC NULLS LAST, created_at ASC");
    query.build_query_as().fetch_all(db).await
}

/// `None` when there is no such todo.
pub async fn update_todo(db: &PgPool, id: Uuid, patch: TodoPatch) -> sqlx::Result<Option<Todo>> {
    let Some(existing) = get_todo(db, id).await? else {
        return Ok(None);
    };
    let now = Timestamp::now();
    let closing = patch.status.is_some_and(TodoStatus::is_closed);
    let reopening = patch.status.is_some() && !closing && existing.status.is_closed();
    let notes = patch.note.filter(|n| !n.is_empty()).map(|text| {
        let mut notes = existing.notes.0;
        notes.push(TodoNote {
            at: now.to_js_string(),
            text,
            by: None,
        });
        sqlx::types::Json(notes)
    });

    let mut query: QueryBuilder<Postgres> = QueryBuilder::new("UPDATE tasks SET updated_at = ");
    query.push_bind(now);
    if let Some(title) = patch.title {
        query.push(", title = ").push_bind(title.trim().to_string());
    }
    if let Some(details) = patch.details {
        query.push(", notes = ").push_bind(details);
    }
    if let Some(status) = patch.status {
        let (status, stage) = status.columns();
        query.push(", status = ").push_bind(status);
        query.push(", stage = ").push_bind(stage);
    }
    if let Some(priority) = patch.priority {
        query.push(", priority = ").push_bind(priority);
    }
    if let Some(project_id) = patch.project_id {
        query.push(", project_id = ").push_bind(project_id);
    }
    if let Some(due_at) = patch.due_at {
        query.push(", due_at = ").push_bind(due_at);
    }
    if let Some(notes) = notes {
        query.push(", progress = ").push_bind(notes);
    }
    if closing {
        query.push(", completed_at = ").push_bind(now);
    }
    if reopening {
        query.push(", completed_at = NULL");
    }
    query
        .push(" WHERE id = ")
        .push_bind(id)
        .push(format!(" AND owner = 'yarvis' RETURNING {TODO_COLUMNS}"));
    let row: Option<Todo> = query.build_query_as().fetch_optional(db).await?;

    if let Some(row) = &row {
        emit_event(
            db,
            NewEvent {
                source: Some("todos"),
                payload: Some(json!({
                    "todoId": row.id, "title": row.title, "status": row.status
                })),
                ..NewEvent::new(if closing {
                    EventType::TodoClosed
                } else {
                    EventType::TodoUpdated
                })
            },
        )
        .await;
    }
    Ok(row)
}

pub async fn delete_todo(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let done = sqlx::query("DELETE FROM tasks WHERE id = $1 AND owner = 'yarvis'")
        .bind(id)
        .execute(db)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Logs a todo the user completed or reopened from the Tasks tab, as
/// [`update_todo`] logs one the assistant changed.
pub(super) async fn emit_status(db: &PgPool, task: &Task) {
    let (kind, status) = match task.status {
        TaskStatus::Done => (EventType::TodoClosed, TodoStatus::Done),
        TaskStatus::Open => (EventType::TodoUpdated, TodoStatus::Pending),
    };
    emit_event(
        db,
        NewEvent {
            source: Some("todos"),
            payload: Some(json!({
                "todoId": task.id, "title": task.title, "status": status
            })),
            ..NewEvent::new(kind)
        },
    )
    .await;
}

/// What the UI reads so the user can see what the assistant thinks it is
/// doing, and correct it. The agent writes through its tools.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route).post(create_route))
        .route(
            "/{id}",
            get(get_route).patch(patch_route).delete(delete_route),
        )
}

async fn list_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<Todo>>> {
    let mut statuses = Vec::new();
    for raw in query.all("status") {
        let status = TodoStatus::parse(raw)
            .ok_or_else(|| ApiError::bad_request(format!("unknown status: {raw}")))?;
        statuses.push(status);
    }
    // An id that isn't a uuid would otherwise reach a uuid column as a 500.
    let project_id = query
        .get("projectId")
        .map(|raw| parse_uuid(raw).ok_or_else(|| ApiError::bad_request("projectId must be a uuid")))
        .transpose()?;
    let options = ListTodos {
        statuses: (!statuses.is_empty()).then_some(statuses),
        project_id,
        due_by: None,
    };
    Ok(Json(list_todos(state.db.pool()?, &options).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    title: String,
    details: Option<String>,
    priority: Option<Priority>,
    project_id: Option<String>,
    due_at: Option<String>,
}

async fn create_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Todo>)> {
    let body: CreateBody = json_body(&body)?;
    check_title(&body.title)?;
    check_len("details", body.details.as_deref(), MAX_DETAILS_LEN)?;
    let project_id = body.project_id.as_deref().map(body_uuid).transpose()?;
    let todo = create_todo(
        state.db.pool()?,
        NewTodo {
            title: body.title,
            details: body.details,
            priority: body.priority,
            project_id,
            due_at: body.due_at.as_deref().map(parse_due).transpose()?,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(todo)))
}

async fn get_route(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Json<Todo>> {
    let id = existing_id(&id)?;
    get_todo(state.db.pool()?, id)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchBody {
    title: Option<String>,
    #[serde(default)]
    details: Patch<String>,
    status: Option<TodoStatus>,
    priority: Option<Priority>,
    #[serde(default)]
    project_id: Patch<String>,
    #[serde(default)]
    due_at: Patch<String>,
    note: Option<String>,
}

async fn patch_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Todo>> {
    let body: PatchBody = json_body(&body)?;
    if let Some(title) = &body.title {
        check_title(title)?;
    }
    if let Patch::Value(details) = &body.details {
        check_len("details", Some(details), MAX_DETAILS_LEN)?;
    }
    check_len("note", body.note.as_deref(), MAX_NOTE_LEN)?;
    let id = existing_id(&id)?;
    let due_at = match body.due_at.into_option() {
        Some(Some(raw)) => Some(Some(parse_due(&raw)?)),
        cleared_or_absent => cleared_or_absent.map(|_| None),
    };
    let project_id = match body.project_id.into_option() {
        Some(Some(raw)) => Some(Some(body_uuid(&raw)?)),
        cleared_or_absent => cleared_or_absent.map(|_| None),
    };
    let patch = TodoPatch {
        title: body.title,
        details: body.details.into_option(),
        status: body.status,
        priority: body.priority,
        project_id,
        due_at,
        note: body.note,
    };
    update_todo(state.db.pool()?, id, patch)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn delete_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    // A malformed id can't match a todo, so it is reported as not deleted
    // rather than reaching Postgres.
    let deleted = match parse_uuid(&id) {
        Some(id) => delete_todo(state.db.pool()?, id).await?,
        None => false,
    };
    Ok(Json(json!({ "deleted": deleted })))
}

/// The tool schemas' limits, in code points.
const MAX_TITLE_LEN: usize = 500;
const MAX_DETAILS_LEN: usize = 4000;
const MAX_NOTE_LEN: usize = 2000;

/// A malformed id names no todo, so it is a 404 rather than a 400.
fn existing_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(ApiError::not_found)
}

fn body_uuid(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request("projectId must be a uuid"))
}

fn parse_due(raw: &str) -> ApiResult<Timestamp> {
    Timestamp::parse(raw).ok_or_else(|| ApiError::bad_request("dueAt isn't an ISO timestamp"))
}

fn check_title(title: &str) -> ApiResult<()> {
    if title.is_empty() {
        return Err(ApiError::bad_request("title can't be empty"));
    }
    check_len("title", Some(title), MAX_TITLE_LEN)
}

/// Lengths count code points, as zod 4's `.max()` did.
fn check_len(field: &str, value: Option<&str>, max: usize) -> ApiResult<()> {
    match value {
        Some(v) if v.chars().count() > max => Err(ApiError::bad_request(format!(
            "{field} is longer than {max} characters"
        ))),
        _ => Ok(()),
    }
}
