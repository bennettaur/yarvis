//! Artifacts the assistant writes: documents and diagrams the user can open and edit.
//! Ported from `sidecar/src/artifacts/`.

pub mod diagram;
pub mod scene;
pub mod service;
pub mod state;
pub mod text_metrics;
pub mod tools;

pub use state::{ArtifactChange, ArtifactsHub};

use std::convert::Infallible;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::sse::{Event, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde_json::{Value, json};
use uuid::Uuid;

use self::service::{
    ARTIFACT_LIST_LIMIT, Artifact, ArtifactSummary, delete_artifact, delete_artifacts,
    get_artifact, list_artifacts,
};
use self::state::ArtifactSubscription;
use super::{json_body, parse_uuid};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::chat::tool_family::ArtifactWriter;

/// Heartbeat interval so an idle stream isn't dropped.
const HEARTBEAT: Duration = Duration::from_secs(15);

/// `/api/sidecar/api/artifacts`. The UI reads these so the user can see what
/// the assistant wrote, and delete what they don't want kept; the agent
/// writes them through its tools.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route))
        .route("/delete", post(bulk_delete_route))
        .route("/{id}", get(get_route).delete(delete_route))
        .route("/{id}/stream", get(stream_route))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Json<Vec<ArtifactSummary>>> {
    Ok(Json(list_artifacts(state.db.pool()?, None).await?))
}

async fn get_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Artifact>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    get_artifact(state.db.pool()?, id)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn delete_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?;
    let Some(id) = parse_uuid(&id) else {
        return Ok(Json(json!({ "deleted": false })));
    };
    let deleted = delete_artifact(db, &state.artifacts, id, ArtifactWriter::Chat).await?;
    Ok(Json(json!({ "deleted": deleted })))
}

/// The tab can only select what one listing shows, so a bulk delete never
/// needs more. A POST rather than a DELETE with a body, which some clients
/// and proxies drop.
async fn bulk_delete_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?;
    #[derive(serde::Deserialize)]
    struct Body {
        ids: Vec<String>,
    }
    let body: Body = json_body(&body)?;
    if body.ids.is_empty() || body.ids.len() > ARTIFACT_LIST_LIMIT {
        return Err(ApiError::bad_request(format!(
            "ids must hold 1 to {ARTIFACT_LIST_LIMIT} ids"
        )));
    }
    let ids = body
        .ids
        .iter()
        .map(|id| parse_uuid(id))
        .collect::<Option<Vec<Uuid>>>()
        .ok_or_else(|| ApiError::bad_request("ids must be uuids"))?;
    let deleted = delete_artifacts(db, &state.artifacts, &ids).await?;
    Ok(Json(json!({ "deleted": deleted })))
}

fn frame(kind: &str) -> Result<Event, Infallible> {
    Ok(Event::default().data(json!({ "type": kind }).to_string()))
}

struct Follow {
    subscription: ArtifactSubscription,
    pending: Option<ArtifactChange>,
    started: bool,
    done: bool,
}

impl Follow {
    /// A delete outranks an update still waiting to be sent.
    fn note(&mut self, change: ArtifactChange) {
        if self.pending != Some(ArtifactChange::Deleted) {
            self.pending = Some(change);
        }
    }
}

/// Follows one artifact while a pane shows it. Frames carry no content: the
/// pane re-reads the artifact on `updated`, so several writes in a row
/// collapse into one fetch and a slow reader never queues the document.
async fn stream_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    let db = state.db.pool()?;
    // Otherwise a pane following a deleted artifact would hold a stream open
    // that nothing ever writes to.
    if get_artifact(db, id).await?.is_none() {
        return Err(ApiError::not_found());
    }
    let mut follow = Follow {
        subscription: state.artifacts.subscribe(&id.to_string()),
        pending: None,
        started: false,
        done: false,
    };
    // A delete between the check above and subscribing reached no listener.
    if get_artifact(db, id).await?.is_none() {
        follow.pending = Some(ArtifactChange::Deleted);
    }
    let frames = futures_util::stream::unfold(follow, |mut follow| async move {
        if follow.done {
            return None;
        }
        // The pane counts the stream as live from its first frame.
        if !follow.started {
            follow.started = true;
            return Some((frame("ping"), follow));
        }
        if follow.pending.is_none() {
            match tokio::time::timeout(HEARTBEAT, follow.subscription.recv()).await {
                Ok(Some(change)) => follow.note(change),
                Ok(None) => return None,
                Err(_) => {}
            }
        }
        while let Some(change) = follow.subscription.try_recv() {
            follow.note(change);
        }
        // A wait that ended with nothing pending was the heartbeat timer.
        let kind = follow.pending.take().map_or("ping", ArtifactChange::as_str);
        follow.done = kind == "deleted";
        Some((frame(kind), follow))
    });
    Ok(Sse::new(frames))
}
