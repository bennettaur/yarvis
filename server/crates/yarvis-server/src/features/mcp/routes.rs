//! Ported from `sidecar/src/mcp/routes.ts`.

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/mcp`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
