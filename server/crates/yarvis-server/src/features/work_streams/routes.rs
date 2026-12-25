//! Routes for work streams, mounted under `/api/work-streams`.
//!
//! The UI reads them to show what heads-down mode is pushing forward, and the
//! user can reprioritize, pause or close a stream, mark a ship stream's PR
//! safe to ship, or add one from Omni Chat with its first note. Everything
//! else, later notes included, is written by the agent through its tools.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::quick_task::{
    Decider, ProposeInput, QuickTaskError, QuickTaskProposal, create_stream_for_kind, llm_decider,
    propose_quick_task,
};
use super::service::{
    ListStreamsOptions, UpdateOptions, UpdateStreamInput, WorkStream, WorkStreamWithLinks,
    get_stream, list_streams, update_stream,
};
use super::ship::{
    ShipUpdateError, clear_safe_to_ship, github_pr_state_check, mark_safe_to_ship,
    safe_to_ship_head,
};
use super::types::{WorkStreamLinkRef, WorkStreamStatus};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::heads_down::service::{
    HeadsDownMessage, comments_by_stream, delete_unread_comments_on,
};
use crate::features::todos::Priority;
use crate::features::workspaces::service::get_workspace;
use crate::features::{QueryPairs, json_body, parse_uuid};

/// The page gets a stream's latest this many comments, and any older unread ones.
const COMMENTS_SHOWN: i64 = 10;

pub fn router() -> Router<AppState> {
    router_with(None)
}

/// [`router`] with the quick-task proposer's model call replaced, for tests.
pub fn router_with(decider: Option<Decider>) -> Router<AppState> {
    Router::new()
        .route("/", get(list_route))
        // Omni Chat's "send to heads down": the first call only proposes, the
        // second writes what the user confirmed.
        .route(
            "/quick-task/propose",
            post(move |state: State<AppState>, body: Bytes| {
                propose_route(state, body, decider.clone())
            }),
        )
        .route("/quick-task", post(quick_task_route))
        .route("/{id}", get(get_route).patch(patch_route))
        .route(
            "/{id}/safe-to-ship",
            get(safe_head_route)
                .post(mark_safe_route)
                .delete(clear_safe_route),
        )
}

/// A stream as the page lists it.
#[derive(Serialize)]
struct ListedStream {
    #[serde(flatten)]
    stream: WorkStreamWithLinks,
    /// What the user said about this stream, newest first.
    comments: Vec<HeadsDownMessage>,
}

async fn list_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<ListedStream>>> {
    let mut statuses = Vec::new();
    for raw in query.all("status") {
        let status = WorkStreamStatus::parse(raw)
            .ok_or_else(|| ApiError::bad_request(format!("unknown status: {raw}")))?;
        statuses.push(status);
    }
    let options = ListStreamsOptions {
        statuses: (!statuses.is_empty()).then_some(statuses),
        ..ListStreamsOptions::default()
    };
    let db = state.db.pool()?;
    let streams = list_streams(db, &options).await?;
    let ids: Vec<Uuid> = streams.iter().map(|s| s.id).collect();
    let mut comments = comments_by_stream(db, &ids, COMMENTS_SHOWN).await?;
    Ok(Json(
        streams
            .into_iter()
            .map(|stream| ListedStream {
                comments: comments.remove(&stream.id).unwrap_or_default(),
                stream,
            })
            .collect(),
    ))
}

async fn propose_route(
    State(state): State<AppState>,
    body: Bytes,
    decider: Option<Decider>,
) -> ApiResult<Json<QuickTaskProposal>> {
    let mut input: ProposeInput = json_body(&body)?;
    input.check().map_err(ApiError::bad_request)?;
    let db = state.db.pool()?.clone();
    let decider = decider.unwrap_or_else(|| llm_decider(state.clone()));
    match propose_quick_task(&db, input, &decider).await {
        Ok(proposal) => Ok(Json(proposal)),
        Err(detail) => {
            tracing::error!("[work-streams] quick-task propose failed: {detail}");
            Err(
                ApiError::new(StatusCode::BAD_GATEWAY, "could not propose a task")
                    .with_detail(detail),
            )
        }
    }
}

async fn quick_task_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<WorkStreamWithLinks>)> {
    let mut proposal: QuickTaskProposal = json_body(&body)?;
    proposal.check().map_err(ApiError::bad_request)?;
    let db = state.db.pool()?;
    for link in &proposal.links {
        if let WorkStreamLinkRef::Workspace { workspace_id } = &link.link_ref {
            let exists = match Uuid::parse_str(workspace_id) {
                Ok(id) => get_workspace(db, id).await?.is_some(),
                Err(_) => false,
            };
            if !exists {
                return Err(ApiError::bad_request("that workspace no longer exists"));
            }
        }
    }
    let stream = create_stream_for_kind(db, proposal)
        .await
        .map_err(|e| match e {
            QuickTaskError::Invalid(message) => ApiError::bad_request(message),
            QuickTaskError::AlreadyShipping(_) => ApiError::conflict(e.to_string()),
            QuickTaskError::Db(e) => e.into(),
        })?;
    Ok((StatusCode::CREATED, Json(stream)))
}

async fn get_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<WorkStreamWithLinks>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    get_stream(state.db.pool()?, id)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

#[derive(Deserialize)]
struct PatchBody {
    status: Option<WorkStreamStatus>,
    priority: Option<Priority>,
    paused: Option<bool>,
}

async fn patch_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<WorkStream>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    let body: PatchBody = json_body(&body)?;
    let patch = UpdateStreamInput {
        status: body.status,
        priority: body.priority,
        paused: body.paused,
        ..UpdateStreamInput::default()
    };
    let db = state.db.pool()?;
    let stream = update_stream(db, id, patch, UpdateOptions::default())
        .await?
        .ok_or_else(ApiError::not_found)?;
    if stream.status.is_closed() {
        delete_unread_comments_on(db, id).await?;
    }
    Ok(Json(stream))
}

fn ship_error(e: ShipUpdateError) -> ApiError {
    match e {
        ShipUpdateError::Refused(message) => ApiError::bad_request(message),
        ShipUpdateError::HeadMoved => ApiError::conflict(e.to_string()),
        ShipUpdateError::Db(e) => e.into(),
    }
}

/// A PR's head commit: what the GET answers, and what the page sends back to
/// mark it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SafeHead {
    head_sha: String,
}

/// The PR's head commit on GitHub, for the page to show before it's marked.
async fn safe_head_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<SafeHead>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    let check_pr = github_pr_state_check(state.clone());
    safe_to_ship_head(state.db.pool()?, id, &check_pr)
        .await
        .map_err(ship_error)?
        .map(|head_sha| Json(SafeHead { head_sha }))
        .ok_or_else(ApiError::not_found)
}

/// The user marking a ship stream's PR safe to ship at the commit they were
/// shown. Only the user does this, from the Heads down page.
async fn mark_safe_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<WorkStream>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    let SafeHead { head_sha } = json_body(&body)?;
    if head_sha.is_empty() {
        return Err(ApiError::bad_request("headSha is required"));
    }
    let check_pr = github_pr_state_check(state.clone());
    mark_safe_to_ship(state.db.pool()?, id, &head_sha, &check_pr, Timestamp::now())
        .await
        .map_err(ship_error)?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn clear_safe_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<WorkStream>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    clear_safe_to_ship(state.db.pool()?, id)
        .await
        .map_err(ship_error)?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}
