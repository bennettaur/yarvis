//! Review prep: PRs waiting on the user, prepared ahead of time.
//! Ported from `sidecar/src/reviewPrep/`.

pub mod service;
pub mod state;
pub mod tools;

pub use state::State;

use axum::Router;

use crate::AppState;
use crate::features::jobs::scheduler::JobDefinition;

/// `/api/sidecar/api/review-prep`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}

pub fn jobs() -> Vec<JobDefinition> {
    Vec::new()
}
