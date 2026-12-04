//! The bounded, redacted tail of the server's log that `/api/logs` serves.
//! Ported from `sidecar/src/lib/log.ts`.

pub mod state;

pub use state::LogTail;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/logs`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
