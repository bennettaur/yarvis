//! Ported from `sidecar/src/workspaces/routes.ts`.

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/workspaces`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}

/// `/api/sidecar/api/repos`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn repos_router() -> Router<AppState> {
    Router::new()
}
