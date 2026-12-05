//! Specialist routes, mounted under `/api/specialists`.
//!
//! Read-only, because the files are the source of truth: the panel lists
//! what is loaded, names the folder, shows any file that failed to parse,
//! and offers a reload. Ported from `sidecar/src/agents/routes.ts`.

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};

use super::catalog::SpecialistCatalog;
use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list))
        // Picks up a file the user just added or edited, without a restart.
        .route("/reload", post(reload))
}

async fn list(State(state): State<AppState>) -> Json<SpecialistCatalog> {
    Json(super::catalog(&state).await.as_ref().clone())
}

async fn reload(State(state): State<AppState>) -> Json<SpecialistCatalog> {
    Json(super::reload_catalog(&state).await.as_ref().clone())
}
