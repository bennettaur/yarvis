//! Azure Boards work items: routes and agent tools.
//! Ported from `sidecar/src/azureBoards/`.

pub mod tools;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/azure-boards`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
