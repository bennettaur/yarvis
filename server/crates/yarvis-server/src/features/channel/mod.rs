//! The channel relay: messages to a Claude Code session as channel events, not keystrokes.
//! Ported from `sidecar/src/channel/`.

pub mod protocol;
pub mod state;

pub use state::ChannelHub;

use axum::Router;

use crate::AppState;

/// `/ingest/channel`, outside `/api`. Registers no routes until the module is ported.
pub fn router() -> Router<AppState> {
    Router::new()
}
