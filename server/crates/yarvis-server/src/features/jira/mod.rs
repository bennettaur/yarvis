//! JIRA issues: routes and agent tools.
//! Ported from `sidecar/src/jira/`.

pub mod tools;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/jira`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
