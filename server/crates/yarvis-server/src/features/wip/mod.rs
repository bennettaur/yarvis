//! The work-in-progress page.
//! Ported from `sidecar/src/wip/`.

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/wip`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
