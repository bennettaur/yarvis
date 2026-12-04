//! Azure DevOps PR dashboard routes, at `/api/azure`.
//! Ported from `sidecar/src/azure/routes.ts`.

use axum::Router;

use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
}
