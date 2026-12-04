//! What agent sessions and chat turns are doing right now, for the activity feed.
//! Ported from `sidecar/src/activity/`.

pub mod state;

pub use state::ActivityHub;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/activity`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}

/// `/ingest/activity`, outside `/api`. Registers no routes until the module is ported.
pub fn ingest_router() -> Router<AppState> {
    Router::new()
}
