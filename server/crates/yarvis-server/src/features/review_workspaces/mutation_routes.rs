//! Ported from `sidecar/src/reviewWorkspaces/mutationRoutes.ts`.

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/mutation-testing-config`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn config_router() -> Router<AppState> {
    Router::new()
}
