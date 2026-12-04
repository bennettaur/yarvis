//! Azure DevOps pull-request routes.
//! Ported from `sidecar/src/azure/`.

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/azure`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
