//! The model catalog, complexity and decision-model routes.

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/model-catalog`, `/complexity-models` and `/decision-model`.
/// Merged at the root, since the three are siblings. Registers no routes
/// until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
