//! What the PR's provider says about a review workspace's PR: CI checks,
//! scanning alerts and bot comments, and what the PRs stacked above it change
//! in it. Ported from the evidence and upstack routes in
//! `sidecar/src/reviewWorkspaces/routes.ts`.

use std::sync::Arc;

use axum::extract::{Path, State as AxumState};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use super::service::{ReviewWorkspaceError, get_review_pr};
use super::state::State;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::parse_uuid;
use crate::features::pr::evidence::pr_evidence;
use crate::features::pr::source::{PrCodeSource, pr_source_for};
use crate::features::pr::types::PrRef;
use crate::features::pr::upstack::upstack_changes;

/// Builds the provider a PR's evidence is read from, in place of
/// [`pr_source_for`]. The error is user-facing, like its.
pub type EvidenceSource =
    Arc<dyn Fn(&PrRef) -> Result<Arc<dyn PrCodeSource>, String> + Send + Sync>;

impl State {
    /// Reads a PR's evidence and upstack layers from `source`, for tests.
    pub fn with_evidence_source(mut self, source: EvidenceSource) -> Self {
        self.evidence_source = Some(source);
        self
    }
}

/// `…/prs/{pr_id}/evidence` and `…/prs/{pr_id}/upstack`, for the
/// review-workspace router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/{id}/prs/{pr_id}/evidence", get(evidence_route))
        .route("/{id}/prs/{pr_id}/upstack", get(upstack_route))
}

/// The PR's checks and their annotations, code scanning alerts and bot
/// comments.
async fn evidence_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let source = source_for(&state, &id, &pr_id).await?;
    let evidence = pr_evidence(source.as_ref())
        .await
        .map_err(|e| fail(ReviewWorkspaceError::internal(e.to_string())))?;
    Ok(Json(json!(evidence)))
}

/// What the PRs stacked on this one change in it, so a finding already fixed
/// upstack can say so.
async fn upstack_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let source = source_for(&state, &id, &pr_id).await?;
    Ok(Json(json!(upstack_changes(source.as_ref()).await)))
}

/// The workspace's PR's provider; a provider that isn't set up is a 400
/// naming what is missing.
async fn source_for(
    state: &AppState,
    raw_ws: &str,
    raw_pr: &str,
) -> ApiResult<Arc<dyn PrCodeSource>> {
    let (ws, pr) = pr_ids(raw_ws, raw_pr)?;
    let db = state
        .db
        .pool()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let pr = get_review_pr(db, ws, pr).await.map_err(fail)?;
    let source = match &state.review_workspaces.evidence_source {
        Some(source) => source(&pr.pr_ref),
        None => pr_source_for(state, &pr.pr_ref).await,
    };
    source.map_err(ApiError::bad_request)
}

/// Both ids of a PR path, checked as uuids so a malformed one is a 400 rather
/// than a Postgres cast error.
fn pr_ids(raw_ws: &str, raw_pr: &str) -> ApiResult<(Uuid, Uuid)> {
    let ws =
        parse_uuid(raw_ws).ok_or_else(|| ApiError::bad_request("invalid review workspace id"))?;
    let pr = parse_uuid(raw_pr).ok_or_else(|| ApiError::bad_request("invalid pull request id"))?;
    Ok((ws, pr))
}

fn fail(e: ReviewWorkspaceError) -> ApiError {
    if e.status().is_none() {
        tracing::error!("[review-workspaces] {e}");
    }
    e.into()
}
