//! Investigations into whether a merged PR should be reverted.
//! Ported from `sidecar/src/revertInvestigation/`.

use axum::Router;

use crate::AppState;
use crate::features::jobs::scheduler::JobDefinition;

/// `/api/sidecar/api/revert-investigations`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}

pub fn jobs() -> Vec<JobDefinition> {
    Vec::new()
}
