//! Projects: the durable handle for a body of work the user has told the
//! assistant about. Everything here is structured state the planner queries:
//! which projects are active, which tickets belong to them and how urgent each
//! is. The narrative (what was decided, what changed) lives in memory with a
//! `project` source ref, because that is prose to recall, not rows to filter.

pub mod tools;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::types::Json as SqlJson;
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::events::{EventType, NewEvent, emit_event};
use super::tasks::Task;
use super::todos::Priority;
use super::{Patch, QueryPairs, is_uuid, json_body, parse_uuid};
use crate::AppState;
use crate::error::{ApiError, ApiResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "project_status", rename_all = "snake_case")]
pub enum ProjectStatus {
    Active,
    Paused,
    Shipped,
    Abandoned,
}

impl ProjectStatus {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "shipped" => Some(Self::Shipped),
            "abandoned" => Some(Self::Abandoned),
            _ => None,
        }
    }
}

/// Where a tracked project item lives. `Note` is an item with no external home.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "project_item_kind", rename_all = "snake_case")]
pub enum ProjectItemKind {
    Jira,
    Github,
    Pr,
    Note,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    pub status: ProjectStatus,
    pub summary: Option<String>,
    /// What the user is trying to get done next, in their words.
    pub focus: Option<String>,
    /// Repos the work lands in, by `repos.id`, for resolving workspaces.
    pub repo_ids: SqlJson<Vec<String>>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ProjectItem {
    pub id: Uuid,
    pub project_id: Uuid,
    pub kind: ProjectItemKind,
    /// Provider-native identifier: a JIRA key, `owner/repo#123`, or `None` for
    /// a note.
    pub external_key: Option<String>,
    pub title: String,
    pub priority: Priority,
    /// Free-text status the user gave ("blocked on review"), not the provider's.
    pub note: Option<String>,
    pub done_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Default)]
pub struct NewProject {
    pub name: String,
    pub summary: Option<String>,
    pub focus: Option<String>,
    pub repo_ids: Vec<String>,
}

/// A field left `None` is left alone; an inner `None` clears it.
#[derive(Debug, Default)]
pub struct ProjectPatch {
    pub name: Option<String>,
    pub status: Option<ProjectStatus>,
    pub summary: Option<Option<String>>,
    pub focus: Option<Option<String>>,
    pub repo_ids: Option<Vec<String>>,
}

/// Finds a project by name, case-insensitively: the agent resolves a project
/// from what the user said, and they don't capitalize consistently.
pub async fn find_project_by_name(db: &PgPool, name: &str) -> sqlx::Result<Option<Project>> {
    sqlx::query_as("SELECT * FROM projects WHERE lower(name) = lower($1)")
        .bind(name.trim())
        .fetch_optional(db)
        .await
}

pub async fn get_project(db: &PgPool, id: Uuid) -> sqlx::Result<Option<Project>> {
    sqlx::query_as("SELECT * FROM projects WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// Most recently updated first.
pub async fn list_projects(
    db: &PgPool,
    status: Option<ProjectStatus>,
) -> sqlx::Result<Vec<Project>> {
    sqlx::query_as(
        "SELECT * FROM projects WHERE ($1::project_status IS NULL OR status = $1)
         ORDER BY updated_at DESC",
    )
    .bind(status)
    .fetch_all(db)
    .await
}

#[derive(Debug, thiserror::Error)]
pub enum UpsertProjectError {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    /// The insert hit the name's unique index, yet no project holds the name:
    /// it was deleted in between.
    #[error("a project name conflicted but no project holds it now")]
    Vanished,
}

impl From<UpsertProjectError> for ApiError {
    fn from(e: UpsertProjectError) -> Self {
        match e {
            UpsertProjectError::Db(e) => e.into(),
            UpsertProjectError::Vanished => ApiError::internal(e),
        }
    }
}

/// Creates a project, or returns the existing one when the name is already
/// taken. Idempotent on purpose: the agent resolves a project by name every
/// turn, and a duplicate-name failure there would surface to the user as a
/// broken tool rather than "you already have that project".
pub async fn upsert_project(
    db: &PgPool,
    input: NewProject,
) -> Result<(Project, bool), UpsertProjectError> {
    let name = input.name.trim();
    if let Some(existing) = find_project_by_name(db, name).await? {
        // Only fill gaps: an existing project's own summary/focus is more
        // current than whatever a fresh create call happened to pass.
        let patch = ProjectPatch {
            summary: fills(&input.summary, &existing.summary),
            focus: fills(&input.focus, &existing.focus),
            repo_ids: (!input.repo_ids.is_empty() && existing.repo_ids.0.is_empty())
                .then_some(input.repo_ids),
            ..ProjectPatch::default()
        };
        if patch.summary.is_none() && patch.focus.is_none() && patch.repo_ids.is_none() {
            return Ok((existing, false));
        }
        let project = update_project(db, existing.id, patch).await?;
        return Ok((project.unwrap_or(existing), false));
    }

    // Atomic against the case-insensitive unique index rather than trusting
    // the read above: two instances share one database, and the
    // read-then-insert race is exactly the duplicate-name failure this
    // function exists to avoid.
    let row: Option<Project> = sqlx::query_as(
        "INSERT INTO projects (name, summary, focus, repo_ids) VALUES ($1, $2, $3, $4)
         ON CONFLICT DO NOTHING RETURNING *",
    )
    .bind(name)
    .bind(input.summary)
    .bind(input.focus)
    .bind(SqlJson(input.repo_ids))
    .fetch_optional(db)
    .await?;
    let Some(row) = row else {
        return match find_project_by_name(db, name).await? {
            Some(raced) => Ok((raced, false)),
            None => Err(UpsertProjectError::Vanished),
        };
    };
    emit_event(
        db,
        NewEvent {
            source: Some("projects"),
            payload: Some(json!({ "projectId": row.id, "name": row.name })),
            ..NewEvent::new(EventType::ProjectCreated)
        },
    )
    .await;
    Ok((row, true))
}

/// `Some(Some(new))` when `new` is a non-empty value and `existing` is unset
/// or empty. An empty string counts as unset, so a blank summary can be filled.
fn fills(new: &Option<String>, existing: &Option<String>) -> Option<Option<String>> {
    let has_new = new.as_deref().is_some_and(|s| !s.is_empty());
    let has_old = existing.as_deref().is_some_and(|s| !s.is_empty());
    (has_new && !has_old).then(|| new.clone())
}

/// `None` when there is no such project.
pub async fn update_project(
    db: &PgPool,
    id: Uuid,
    patch: ProjectPatch,
) -> sqlx::Result<Option<Project>> {
    // The event lists the changed fields in a fixed order, not the body's.
    let fields: Vec<&str> = [
        ("name", patch.name.is_some()),
        ("status", patch.status.is_some()),
        ("summary", patch.summary.is_some()),
        ("focus", patch.focus.is_some()),
        ("repoIds", patch.repo_ids.is_some()),
    ]
    .into_iter()
    .filter_map(|(field, present)| present.then_some(field))
    .collect();

    let mut query: QueryBuilder<Postgres> =
        QueryBuilder::new("UPDATE projects SET updated_at = now()");
    if let Some(name) = patch.name {
        query.push(", name = ").push_bind(name.trim().to_string());
    }
    if let Some(status) = patch.status {
        query.push(", status = ").push_bind(status);
    }
    if let Some(summary) = patch.summary {
        query.push(", summary = ").push_bind(summary);
    }
    if let Some(focus) = patch.focus {
        query.push(", focus = ").push_bind(focus);
    }
    if let Some(repo_ids) = patch.repo_ids {
        query.push(", repo_ids = ").push_bind(SqlJson(repo_ids));
    }
    query
        .push(" WHERE id = ")
        .push_bind(id)
        .push(" RETURNING *");
    let row: Option<Project> = query.build_query_as().fetch_optional(db).await?;
    if let Some(row) = &row {
        emit_event(
            db,
            NewEvent {
                source: Some("projects"),
                payload: Some(json!({
                    "projectId": row.id, "name": row.name, "fields": fields
                })),
                ..NewEvent::new(EventType::ProjectUpdated)
            },
        )
        .await;
    }
    Ok(row)
}

#[derive(Debug)]
pub struct NewProjectItem {
    pub project_id: Uuid,
    pub kind: ProjectItemKind,
    pub external_key: Option<String>,
    pub title: String,
    /// Medium when `None`, or the item's own when it is being re-added.
    pub priority: Option<Priority>,
    pub note: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Upserted {
    #[sqlx(flatten)]
    item: ProjectItem,
    inserted: bool,
}

/// Tracks a ticket against a project, or updates what is tracked when the same
/// ticket is added again: re-adding a ticket to change its priority is the
/// common case, and a second row for the same key would split its history.
///
/// One statement, so two adds of the same ticket can't race into a unique
/// violation. A re-add changes the title, priority and note (a priority or
/// note left out keeps the current one) but not the kind, and logs no event.
pub async fn add_project_item(db: &PgPool, input: NewProjectItem) -> sqlx::Result<ProjectItem> {
    let external_key = input
        .external_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty());
    // `xmax` is 0 on a row this statement inserted, not on one it updated.
    let Upserted { item, inserted } = sqlx::query_as(
        "INSERT INTO project_items (project_id, kind, external_key, title, priority, note)
         VALUES ($1, $2, $3, $4, coalesce($5, 'medium'), $6)
         ON CONFLICT (project_id, external_key) WHERE external_key IS NOT NULL
         DO UPDATE SET title = excluded.title,
                       priority = coalesce($5, project_items.priority),
                       note = coalesce(excluded.note, project_items.note),
                       updated_at = now()
         RETURNING *, (xmax = 0) AS inserted",
    )
    .bind(input.project_id)
    .bind(input.kind)
    .bind(external_key)
    .bind(&input.title)
    .bind(input.priority)
    .bind(&input.note)
    .fetch_one(db)
    .await?;
    if inserted {
        emit_event(
            db,
            NewEvent {
                source: Some("projects"),
                payload: Some(json!({
                    "projectId": input.project_id,
                    "itemId": item.id,
                    "kind": item.kind,
                    "externalKey": external_key,
                    "priority": item.priority,
                })),
                ..NewEvent::new(EventType::ProjectItemAdded)
            },
        )
        .await;
    }
    Ok(item)
}

/// A project's items, most urgent first. Postgres orders an enum by its
/// declaration order, which `project_item_priority` declares urgent-first, so
/// the sort needs no CASE expression.
pub async fn list_project_items(
    db: &PgPool,
    project_id: Uuid,
    include_done: bool,
) -> sqlx::Result<Vec<ProjectItem>> {
    sqlx::query_as(
        "SELECT * FROM project_items WHERE project_id = $1 AND ($2 OR done_at IS NULL)
         ORDER BY priority ASC, created_at ASC",
    )
    .bind(project_id)
    .bind(include_done)
    .fetch_all(db)
    .await
}

#[derive(Debug, Default)]
pub struct ProjectItemPatch {
    pub title: Option<String>,
    pub priority: Option<Priority>,
    pub note: Option<Option<String>>,
    /// `true` marks the item done, `false` reopens it.
    pub done: Option<bool>,
}

pub async fn update_project_item(
    db: &PgPool,
    id: Uuid,
    patch: ProjectItemPatch,
) -> sqlx::Result<Option<ProjectItem>> {
    let mut query: QueryBuilder<Postgres> =
        QueryBuilder::new("UPDATE project_items SET updated_at = now()");
    if let Some(title) = patch.title {
        query.push(", title = ").push_bind(title);
    }
    if let Some(priority) = patch.priority {
        query.push(", priority = ").push_bind(priority);
    }
    if let Some(note) = patch.note {
        query.push(", note = ").push_bind(note);
    }
    if let Some(done) = patch.done {
        query.push(if done {
            ", done_at = now()"
        } else {
            ", done_at = NULL"
        });
    }
    query
        .push(" WHERE id = ")
        .push_bind(id)
        .push(" RETURNING *");
    query.build_query_as().fetch_optional(db).await
}

pub async fn remove_project_item(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let deleted = sqlx::query("DELETE FROM project_items WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(deleted.rows_affected() > 0)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectOverview {
    pub project: Project,
    pub items: Vec<ProjectItem>,
    /// Open tasks the user has attached to this project.
    pub open_tasks: Vec<Task>,
}

/// Everything about one project that a planning turn needs, in one read: the
/// project, its outstanding items by priority, and the user's own open tasks
/// against it.
pub async fn project_overview(db: &PgPool, id: Uuid) -> sqlx::Result<Option<ProjectOverview>> {
    let Some(project) = get_project(db, id).await? else {
        return Ok(None);
    };
    let open_tasks = sqlx::query_as(
        "SELECT * FROM tasks
         WHERE project_id = $1 AND owner = 'user' AND status = 'open'
         ORDER BY target_date ASC, created_at ASC",
    )
    .bind(id)
    .fetch_all(db);
    let (items, open_tasks) = tokio::try_join!(list_project_items(db, id, false), open_tasks)?;
    Ok(Some(ProjectOverview {
        project,
        items,
        open_tasks,
    }))
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route).post(create_route))
        .route("/{id}", get(overview_route).patch(patch_route))
        .route("/{id}/items", post(add_item_route))
        .route(
            "/items/{item_id}",
            patch(patch_item_route).delete(delete_item_route),
        )
}

// Field limits, in code points.
const MAX_NAME_LEN: usize = 120;
const MAX_SUMMARY_LEN: usize = 2000;
const MAX_FOCUS_LEN: usize = 500;
const MAX_ITEM_KEY_LEN: usize = 200;
const MAX_ITEM_TITLE_LEN: usize = 500;
const MAX_ITEM_NOTE_LEN: usize = 1000;

/// A route's `:id`: an id that isn't a uuid names nothing, so it is a 404
/// rather than a Postgres type error (500).
fn path_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(ApiError::not_found)
}

/// Lengths count code points, not bytes or UTF-16 units.
fn check_len(field: &str, value: Option<&str>, max: usize) -> ApiResult<()> {
    match value {
        Some(v) if v.chars().count() > max => Err(ApiError::bad_request(format!(
            "{field} is longer than {max} characters"
        ))),
        _ => Ok(()),
    }
}

/// A required, non-empty text field with a maximum length.
fn check_text(field: &str, value: &str, max: usize) -> ApiResult<()> {
    if value.is_empty() {
        return Err(ApiError::bad_request(format!("{field} can't be empty")));
    }
    check_len(field, Some(value), max)
}

fn check_repo_ids(ids: &[String]) -> ApiResult<()> {
    match ids.iter().find(|id| !is_uuid(id)) {
        Some(bad) => Err(ApiError::bad_request(format!(
            "repoIds must be uuids: {bad}"
        ))),
        None => Ok(()),
    }
}

async fn list_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<Project>>> {
    // An empty `?status=` filters nothing.
    let status = match query.get("status").filter(|s| !s.is_empty()) {
        None => None,
        Some(raw) => {
            Some(ProjectStatus::parse(raw).ok_or_else(|| ApiError::bad_request("unknown status"))?)
        }
    };
    Ok(Json(list_projects(state.db.pool()?, status).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    name: String,
    summary: Option<String>,
    focus: Option<String>,
    #[serde(default)]
    repo_ids: Patch<Vec<String>>,
}

async fn create_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Project>)> {
    let body: CreateBody = json_body(&body)?;
    check_text("name", &body.name, MAX_NAME_LEN)?;
    check_len("summary", body.summary.as_deref(), MAX_SUMMARY_LEN)?;
    check_len("focus", body.focus.as_deref(), MAX_FOCUS_LEN)?;
    let repo_ids = body.repo_ids.non_null("repoIds")?.unwrap_or_default();
    check_repo_ids(&repo_ids)?;
    let (project, created) = upsert_project(
        state.db.pool()?,
        NewProject {
            name: body.name,
            summary: body.summary,
            focus: body.focus,
            repo_ids,
        },
    )
    .await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(project)))
}

/// The project plus its items and open tasks: what the Projects tab renders.
async fn overview_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<ProjectOverview>> {
    let id = path_id(&id)?;
    project_overview(state.db.pool()?, id)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchBody {
    #[serde(default)]
    name: Patch<String>,
    #[serde(default)]
    status: Patch<ProjectStatus>,
    #[serde(default)]
    summary: Patch<String>,
    #[serde(default)]
    focus: Patch<String>,
    #[serde(default)]
    repo_ids: Patch<Vec<String>>,
}

async fn patch_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Project>> {
    let body: PatchBody = json_body(&body)?;
    let name = body.name.non_null("name")?;
    if let Some(name) = &name {
        check_text("name", name, MAX_NAME_LEN)?;
    }
    let summary = body.summary.into_option();
    check_len(
        "summary",
        summary.as_ref().and_then(|s| s.as_deref()),
        MAX_SUMMARY_LEN,
    )?;
    let focus = body.focus.into_option();
    check_len(
        "focus",
        focus.as_ref().and_then(|s| s.as_deref()),
        MAX_FOCUS_LEN,
    )?;
    let repo_ids = body.repo_ids.non_null("repoIds")?;
    if let Some(ids) = &repo_ids {
        check_repo_ids(ids)?;
    }
    let patch = ProjectPatch {
        name,
        status: body.status.non_null("status")?,
        summary,
        focus,
        repo_ids,
    };
    let id = path_id(&id)?;
    update_project(state.db.pool()?, id, patch)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemBody {
    kind: ProjectItemKind,
    external_key: Option<String>,
    title: String,
    #[serde(default)]
    priority: Patch<Priority>,
    note: Option<String>,
}

async fn add_item_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<ProjectItem>)> {
    let project_id = path_id(&id)?;
    let body: ItemBody = json_body(&body)?;
    check_len(
        "externalKey",
        body.external_key.as_deref(),
        MAX_ITEM_KEY_LEN,
    )?;
    check_text("title", &body.title, MAX_ITEM_TITLE_LEN)?;
    check_len("note", body.note.as_deref(), MAX_ITEM_NOTE_LEN)?;
    let input = NewProjectItem {
        project_id,
        kind: body.kind,
        external_key: body.external_key,
        title: body.title,
        priority: body.priority.non_null("priority")?,
        note: body.note,
    };
    match add_project_item(state.db.pool()?, input).await {
        Ok(item) => Ok((StatusCode::CREATED, Json(item))),
        // A project that doesn't exist fails the foreign key; it's a 404.
        Err(sqlx::Error::Database(e)) if e.is_foreign_key_violation() => Err(ApiError::not_found()),
        Err(e) => Err(e.into()),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ItemPatchBody {
    #[serde(default)]
    title: Patch<String>,
    #[serde(default)]
    priority: Patch<Priority>,
    #[serde(default)]
    note: Patch<String>,
    #[serde(default)]
    done: Patch<bool>,
}

async fn patch_item_route(
    State(state): State<AppState>,
    Path(item_id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<ProjectItem>> {
    let body: ItemPatchBody = json_body(&body)?;
    let title = body.title.non_null("title")?;
    if let Some(title) = &title {
        check_text("title", title, MAX_ITEM_TITLE_LEN)?;
    }
    let note = body.note.into_option();
    check_len(
        "note",
        note.as_ref().and_then(|n| n.as_deref()),
        MAX_ITEM_NOTE_LEN,
    )?;
    let patch = ProjectItemPatch {
        title,
        priority: body.priority.non_null("priority")?,
        note,
        done: body.done.non_null("done")?,
    };
    let id = path_id(&item_id)?;
    update_project_item(state.db.pool()?, id, patch)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn delete_item_route(
    State(state): State<AppState>,
    Path(item_id): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let removed = match parse_uuid(&item_id) {
        Some(id) => remove_project_item(state.db.pool()?, id).await?,
        None => false,
    };
    Ok(Json(json!({ "removed": removed })))
}
