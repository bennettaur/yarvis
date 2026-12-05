//! Specialists: the agents chat can delegate to, defined as markdown files.
//! Ported from `sidecar/src/agents/`.

pub mod frontmatter;
pub mod state;
pub mod tools;

pub use state::State;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/specialists`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}

/// `/api/sidecar/api/decision-playground`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn decision_playground_router() -> Router<AppState> {
    Router::new()
}
