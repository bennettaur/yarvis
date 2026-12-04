//! The MCP endpoint Yarvis serves to Claude Code sessions, behind its own scoped token.
//! Ported from `sidecar/src/mcpServer/`.

pub mod state;

pub use state::State;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/mcp-endpoint`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}

/// `/mcp`, outside `/api`. Registers no routes until the module is ported.
pub fn endpoint_router() -> Router<AppState> {
    Router::new()
}
