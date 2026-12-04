//! GitHub PR dashboard routes, at `/api/github`.
//! Ported from `sidecar/src/github/routes.ts`.

use axum::Router;

use crate::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
}
