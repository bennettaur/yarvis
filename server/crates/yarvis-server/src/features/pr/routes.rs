//! Ported from `sidecar/src/pr/routes.ts`.

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/pr`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
