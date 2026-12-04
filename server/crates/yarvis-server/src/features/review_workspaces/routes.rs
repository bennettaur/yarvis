//! Ported from `sidecar/src/reviewWorkspaces/routes.ts`.

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/review-workspaces`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
