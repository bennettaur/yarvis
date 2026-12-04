//! Issues across GitHub, JIRA and Azure Boards.
//! Ported from `sidecar/src/issues/`.

pub mod service;
pub mod status_names;
pub mod tools;
pub mod types;
pub mod validation;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/issues`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
