//! Azure Boards work item routes under `/azure-boards`. They use the Azure
//! DevOps PAT and org URL the PR dashboard already has. As with JIRA, stars,
//! saved filters and workspace links go through `/issues/azure`; the live
//! queries and edits live here.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::routing::{get, post, put};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;
use yarvis_forge::azure_boards::{AzureBoardsClient, BoardsFieldUpdate, NewWorkItem};

use super::service::{BoardsStartWorkOptions, apply_boards_start_work_side_effects};
use super::validation::{is_project_name, parse_tag_list, parse_work_item_id};
use crate::AppState;
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::issues::clients::{
    BoardsUnavailable, Failure, RouteResult, TrackerCredentials, created, ok,
};
use crate::features::issues::routes::{StartWorkReceipt, len16, length_within};
use crate::features::issues::service::{
    IssuePromptInput, UpsertLinkInput, build_issue_prompt, upsert_link,
};
use crate::features::issues::types::IssueSummary;
use crate::features::workspaces::service::{
    CreateWorkspaceInput, create_workspace, start_kick_off,
};
use crate::features::{QueryPairs, json_body, parse_uuid};

const MAX_QUERY: usize = 2000;
const MAX_TEXT: usize = 32_000;
/// Most ids one `/items` request may ask for; the starred list is the caller.
const MAX_ITEM_IDS: usize = 200;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/viewer", get(viewer_route))
        .route("/assigned", get(assigned_route))
        .route("/created", get(created_route))
        .route("/search", get(search_route))
        .route("/items", get(items_route))
        .route("/item/{id}", get(detail_route).patch(update_route))
        .route("/item/{id}/state", post(state_route))
        .route("/item/{id}/assignee", put(assignee_route))
        .route("/item/{id}/comment", post(comment_route))
        .route("/start-work", post(start_work_route))
}

/// The database and a Boards client, or the answer naming what's missing.
pub(crate) async fn boards(state: &AppState) -> Result<(PgPool, AzureBoardsClient), Failure> {
    let db = state.db.pool()?.clone();
    let client = TrackerCredentials::read(state)
        .await?
        .boards(state)
        .map_err(|reason| {
            if reason == BoardsUnavailable::InvalidOrgUrl {
                tracing::warn!("[azure-boards] invalid org URL");
            }
            Failure::not_configured("azure boards", reason.as_str())
        })?;
    Ok((db, client))
}

fn upstream(e: impl std::fmt::Display) -> Failure {
    Failure::upstream("azure boards", e)
}

/// The id goes into the API path, so only plain digits in range are accepted.
fn work_item_id(raw: &str) -> Result<i64, Failure> {
    parse_work_item_id(raw).ok_or_else(|| Failure::bad_request("invalid work item id"))
}

/// Files a work item and records that it was. The caller has checked the
/// project name and the item's fields.
pub(crate) async fn create_item(
    db: &PgPool,
    client: &AzureBoardsClient,
    project: &str,
    item_type: &str,
    item: &NewWorkItem,
) -> Result<IssueSummary, Failure> {
    let created = client
        .create_work_item(project, item_type, item)
        .await
        .map_err(upstream)?;
    emit_event(
        db,
        NewEvent {
            source: Some("azure_boards"),
            payload: Some(json!({
                "id": created.external_id.parse::<i64>().ok(),
                "project": project,
                "type": item_type,
            })),
            ..NewEvent::new(EventType::AzureBoardsItemCreated)
        },
    )
    .await;
    Ok(created)
}

fn updated_event(payload: serde_json::Value) -> NewEvent<'static> {
    NewEvent {
        source: Some("azure_boards"),
        payload: Some(payload),
        ..NewEvent::new(EventType::AzureBoardsItemUpdated)
    }
}

/// Also the "is Azure Boards configured and working" probe.
async fn viewer_route(State(state): State<AppState>) -> RouteResult {
    let (_, client) = boards(&state).await?;
    client.viewer().await.map(ok).map_err(upstream)
}

async fn assigned_route(State(state): State<AppState>) -> RouteResult {
    let (_, client) = boards(&state).await?;
    client.assigned_to_me().await.map(ok).map_err(upstream)
}

async fn created_route(State(state): State<AppState>) -> RouteResult {
    let (_, client) = boards(&state).await?;
    client.created_by_me().await.map(ok).map_err(upstream)
}

/// `wiql` runs a full WIQL query; `text` searches open items by title.
async fn search_route(State(state): State<AppState>, query: QueryPairs) -> RouteResult {
    let (_, client) = boards(&state).await?;
    let wiql = query.get("wiql").filter(|q| !q.is_empty());
    let text = query.get("text").filter(|q| !q.is_empty());
    let Some(asked) = wiql.or(text) else {
        return Err(Failure::bad_request("missing wiql or text"));
    };
    if len16(asked) > MAX_QUERY {
        return Err(Failure::bad_request("query too long"));
    }
    match wiql {
        Some(wiql) => client.query_wiql(wiql).await,
        None => client.search_title(asked).await,
    }
    .map(ok)
    .map_err(upstream)
}

/// Work items by id, such as `?ids=12,34`. Backs the starred list.
async fn items_route(State(state): State<AppState>, query: QueryPairs) -> RouteResult {
    let (_, client) = boards(&state).await?;
    let ids = query
        .get("ids")
        .unwrap_or("")
        .split(',')
        .filter(|s| !s.is_empty())
        .map(parse_work_item_id)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| Failure::bad_request("invalid work item id"))?;
    if ids.len() > MAX_ITEM_IDS {
        return Err(Failure::bad_request("too many ids"));
    }
    if ids.is_empty() {
        return Ok(ok(Vec::<()>::new()));
    }
    client.work_items(&ids).await.map(ok).map_err(upstream)
}

async fn detail_route(State(state): State<AppState>, Path(id): Path<String>) -> RouteResult {
    let (_, client) = boards(&state).await?;
    let id = work_item_id(&id)?;
    client.work_item_detail(id).await.map(ok).map_err(upstream)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateBody {
    title: Option<String>,
    description: Option<String>,
    repro_steps: Option<String>,
    tags: Option<Vec<String>>,
}

impl UpdateBody {
    /// The update and the given field names (for the event), or why the body
    /// is refused.
    fn validate(self) -> Result<(BoardsFieldUpdate, Vec<&'static str>), String> {
        let mut fields = Vec::new();
        let title = match self.title {
            Some(title) => {
                let title = title.trim().to_string();
                if !length_within(&title, 1, 255) {
                    return Err("title must be 1 to 255 characters".into());
                }
                fields.push("title");
                Some(title)
            }
            None => None,
        };
        for (name, text) in [
            ("description", &self.description),
            ("reproSteps", &self.repro_steps),
        ] {
            if let Some(text) = text {
                if len16(text) > MAX_TEXT {
                    return Err(format!("{name} is too long"));
                }
                fields.push(name);
            }
        }
        let tags = self.tags.as_deref().map(parse_tag_list).transpose()?;
        if tags.is_some() {
            fields.push("tags");
        }
        if fields.is_empty() {
            return Err("no fields to update".into());
        }
        Ok((
            BoardsFieldUpdate {
                title,
                description: self.description,
                repro_steps: self.repro_steps,
                tags,
                state: None,
            },
            fields,
        ))
    }
}

async fn update_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult {
    let (db, client) = boards(&state).await?;
    let id = work_item_id(&id)?;
    let (update, fields) = json_body::<UpdateBody>(&body)?
        .validate()
        .map_err(Failure::bad_request)?;
    client.update_fields(id, &update).await.map_err(upstream)?;
    emit_event(&db, updated_event(json!({ "id": id, "fields": fields }))).await;
    client.work_item_detail(id).await.map(ok).map_err(upstream)
}

#[derive(Deserialize)]
struct StateBody {
    state: String,
}

async fn state_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult {
    let (db, client) = boards(&state).await?;
    let id = work_item_id(&id)?;
    let input: StateBody = json_body(&body)?;
    let target = input.state.trim();
    if !length_within(target, 1, 128) {
        return Err(Failure::bad_request("state must be 1 to 128 characters"));
    }
    client.set_state(id, target).await.map_err(upstream)?;
    emit_event(&db, updated_event(json!({ "id": id, "state": target }))).await;
    client.work_item_detail(id).await.map(ok).map_err(upstream)
}

/// Only "assign to me" and "unassign"; assigning someone else is done in Azure.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssigneeBody {
    #[serde(rename = "self")]
    assign_self: bool,
}

async fn assignee_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult {
    let (_, client) = boards(&state).await?;
    let id = work_item_id(&id)?;
    let input: AssigneeBody = json_body(&body)?;
    let unique_name = if input.assign_self {
        Some(client.viewer().await.map_err(upstream)?.unique_name)
    } else {
        None
    };
    client
        .assign(id, unique_name.as_deref())
        .await
        .map_err(upstream)?;
    client.work_item_detail(id).await.map(ok).map_err(upstream)
}

#[derive(Deserialize)]
struct CommentBody {
    body: String,
}

async fn comment_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult {
    let (db, client) = boards(&state).await?;
    let id = work_item_id(&id)?;
    let input: CommentBody = json_body(&body)?;
    let text = input.body.trim();
    if !length_within(text, 1, MAX_TEXT) {
        return Err(Failure::bad_request(
            "comment must be 1 to 32000 characters",
        ));
    }
    let comment = client.add_comment(id, text).await.map_err(upstream)?;
    emit_event(
        &db,
        NewEvent {
            source: Some("azure_boards"),
            payload: Some(json!({ "id": id })),
            ..NewEvent::new(EventType::AzureBoardsItemCommented)
        },
    )
    .await;
    Ok(created(comment))
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartWorkBody {
    source_key: String,
    /// A string because it's the shared issue-link key; held to the path id's rule.
    external_id: String,
    title: String,
    #[serde(default)]
    body: String,
    url: Option<String>,
    /// Repos to build the workspace from; none gives a scratch workspace.
    #[serde(default)]
    repo_ids: Vec<String>,
    #[serde(default = "default_true")]
    assign_self: bool,
    #[serde(default = "default_true")]
    move_to_in_progress: bool,
    /// A state picked in the Start Work dialog, over the in-progress heuristic.
    state: Option<String>,
}

/// Creates a workspace for a work item and links it, as JIRA's start-work
/// does: the caller picks the repos, assigning and moving the item are
/// best-effort warnings, and the kick-off runs in the background.
async fn start_work_route(State(state): State<AppState>, body: Bytes) -> RouteResult {
    let (db, client) = boards(&state).await?;
    let input: StartWorkBody = json_body(&body)?;
    if !is_project_name(&input.source_key) {
        return Err(Failure::bad_request("invalid azure project name"));
    }
    let id = work_item_id(&input.external_id)?;
    if input.title.is_empty()
        || input
            .state
            .as_deref()
            .is_some_and(|s| !length_within(s, 1, 128))
    {
        return Err(Failure::bad_request("invalid start-work request"));
    }
    let repo_ids = input
        .repo_ids
        .iter()
        .map(|id| parse_uuid(id))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| Failure::bad_request("repoIds must be uuids"))?;

    let prompt = build_issue_prompt(&IssuePromptInput {
        display_id: &format!("#{}", input.external_id),
        title: &input.title,
        url: input.url.as_deref(),
        body: &input.body,
        source_key: &input.source_key,
    });
    let repo_count = repo_ids.len();
    let workspace_id = create_workspace(
        &state,
        CreateWorkspaceInput {
            name: input.title.clone(),
            repo_ids,
            brief: Some(prompt),
            ..CreateWorkspaceInput::default()
        },
    )
    .await
    .map_err(|e| Failure::bad_request(e.to_string()))?
    .id;

    upsert_link(
        &db,
        &UpsertLinkInput {
            provider: "azure".into(),
            source_key: input.source_key.clone(),
            external_id: input.external_id.clone(),
            title: Some(input.title.clone()),
            url: input.url.clone(),
            workspace_id,
            local_status: None,
        },
    )
    .await?;

    let warnings = apply_boards_start_work_side_effects(
        &client,
        id,
        &BoardsStartWorkOptions {
            assign_self: input.assign_self,
            move_to_in_progress: input.move_to_in_progress,
            state: input.state,
        },
    )
    .await;

    start_kick_off(&state, workspace_id);

    emit_event(
        &db,
        NewEvent {
            source: Some("azure_boards"),
            payload: Some(json!({
                "id": input.external_id,
                "workspaceId": workspace_id,
                "repos": repo_count,
            })),
            ..NewEvent::new(EventType::AzureBoardsWorkStarted)
        },
    )
    .await;

    Ok(created(StartWorkReceipt {
        workspace_id,
        warnings,
    }))
}
