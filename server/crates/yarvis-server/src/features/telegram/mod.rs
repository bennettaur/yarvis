//! The Telegram remote-control bot.
//! Ported from `sidecar/src/telegram/`.

pub mod state;

pub use state::State;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/telegram`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}

pub fn start(_state: &AppState) {
    // F0-STUB: telegram::start
}
