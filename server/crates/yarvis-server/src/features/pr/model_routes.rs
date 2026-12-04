//! Ported from `sidecar/src/pr/modelRoutes.ts`.

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/pr-models`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
