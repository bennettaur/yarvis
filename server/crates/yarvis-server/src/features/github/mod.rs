//! GitHub routes, the sign-in flow and review syncing.
//! Ported from `sidecar/src/github/`.

pub mod state;

pub use state::State;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/github`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}

/// `/api/sidecar/api/github-auth`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn auth_router() -> Router<AppState> {
    Router::new()
}
