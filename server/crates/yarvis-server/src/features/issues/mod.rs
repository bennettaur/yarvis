//! Issues across GitHub, JIRA and Azure Boards.
//! Ported from `sidecar/src/issues/`.

pub mod tools;
pub mod types;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/issues`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
