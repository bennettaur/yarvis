//! Questions the assistant asks the user through the attention bell.
//! Ported from `sidecar/src/questions/`.

pub mod state;
pub mod tools;

pub use state::State;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/questions`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
