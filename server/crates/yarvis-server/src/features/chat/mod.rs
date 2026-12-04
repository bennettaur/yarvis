//! Chat turns: the agent loop, its tool set and its routes.
//! Ported from `sidecar/src/chat/`.

pub mod builtin_tools;
pub mod compaction;
pub mod config;
pub mod destructive_tools;
pub mod service;
pub mod tool_family;
pub mod tool_replay;
pub mod tool_review;
pub mod types;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/chat`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
