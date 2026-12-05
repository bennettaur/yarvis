//! Investigations into why a PR the user shipped was reverted.
//! Ported from `sidecar/src/revertInvestigation/`.

pub mod detect;
pub mod job;
pub mod prompt;
pub mod routes;
pub mod service;

use axum::Router;

use crate::AppState;
use crate::features::jobs::scheduler::JobDefinition;

/// `/api/sidecar/api/revert-investigations`.
pub fn router() -> Router<AppState> {
    routes::router()
}

pub fn jobs() -> Vec<JobDefinition> {
    vec![job::revert_investigation_job(service::StartDeps::default())]
}
