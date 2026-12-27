//! Reports on how PR verification has been doing: which checks raised real
//! problems, which were noise, and how often the user agreed.

pub mod job;
pub mod missed;
pub mod numbers;
pub mod own_prs;
pub mod period;
mod redact;
pub mod routes;
pub mod service;
pub mod session;
pub mod suggestions;

use axum::Router;

use crate::AppState;
use crate::features::jobs::scheduler::JobDefinition;

/// `/api/sidecar/api/verification-reports`.
pub fn router() -> Router<AppState> {
    routes::router()
}

pub fn jobs() -> Vec<JobDefinition> {
    vec![job::reflect_report_job()]
}
