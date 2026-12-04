//! Work streams: what heads-down mode is working on, and watches.
//! Ported from `sidecar/src/workStreams/`.

pub mod tools;
pub mod types;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/work-streams`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
