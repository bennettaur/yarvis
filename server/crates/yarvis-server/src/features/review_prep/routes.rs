use axum::body::Bytes;
use axum::extract::State as AxumState;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use yarvis_db::Timestamp;

use super::config::{MAX_READY, ReviewPrepConfig, get_review_prep_config, save_max_ready};
use super::service::{ReviewPrepRow, SLOT_STATES, backlog_preps};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::json_body;
use crate::features::review_workspaces::kickoff::short_pr_name;

/// What the review stream holds: the PRs holding a slot, and the backlog behind them.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewStream {
    max_ready: usize,
    slots: Vec<StreamSlot>,
    /// Oldest first, which is the order they start in.
    backlog: Vec<StreamBacklogged>,
}

#[derive(Serialize)]
struct StreamSlot {
    pr: String,
    state: String,
    risk: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamBacklogged {
    pr: String,
    backlogged_at: Option<Timestamp>,
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/stream", get(stream))
        .route("/config", get(get_config).patch(patch_config))
}

async fn get_config(AxumState(state): AxumState<AppState>) -> Json<ReviewPrepConfig> {
    Json(get_review_prep_config(&state.settings).await)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfigPatch {
    max_ready: usize,
}

async fn patch_config(
    AxumState(state): AxumState<AppState>,
    body: Bytes,
) -> ApiResult<Json<ReviewPrepConfig>> {
    let patch: ConfigPatch = json_body(&body)?;
    if !(1..=MAX_READY).contains(&patch.max_ready) {
        return Err(ApiError::bad_request(format!(
            "maxReady must be from 1 to {MAX_READY}"
        )));
    }
    Ok(Json(
        save_max_ready(&state.settings, patch.max_ready).await?,
    ))
}

async fn stream(AxumState(state): AxumState<AppState>) -> ApiResult<Json<ReviewStream>> {
    let db = state.db.pool()?;
    let (config, slots, backlog) = tokio::join!(
        get_review_prep_config(&state.settings),
        sqlx::query_as::<_, ReviewPrepRow>("SELECT * FROM review_preps WHERE state = ANY($1)")
            .bind(&SLOT_STATES[..])
            .fetch_all(db),
        backlog_preps(db),
    );
    Ok(Json(ReviewStream {
        max_ready: config.max_ready,
        slots: slots?
            .into_iter()
            .map(|row| StreamSlot {
                pr: short_pr_name(&row.pr_ref),
                state: row.state,
                risk: row.risk,
            })
            .collect(),
        backlog: backlog?
            .into_iter()
            .map(|row| StreamBacklogged {
                pr: short_pr_name(&row.pr_ref),
                backlogged_at: row.backlogged_at,
            })
            .collect(),
    }))
}
