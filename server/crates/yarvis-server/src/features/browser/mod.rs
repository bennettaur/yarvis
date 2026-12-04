//! The Chrome bridge: the extension's native host polls for work and posts answers.
//! Ported from `sidecar/src/browser/`.

pub mod discovery;
pub mod state;
pub mod tools;

pub use state::BrowserBridge;

use axum::Router;

use crate::AppState;

/// `/browser`, outside `/api`. Registers no routes until the module is ported.
pub fn router() -> Router<AppState> {
    Router::new()
}
