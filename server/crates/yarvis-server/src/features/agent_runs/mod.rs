//! Headless Claude Code, OpenCode and Pi runs that viewers follow live.
//! Ported from `sidecar/src/agentRuns/`.

pub mod service;
pub mod state;

pub use state::State;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/agent-runs`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
