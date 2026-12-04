//! Ported from `sidecar/src/workspaces/agentSessionIngest.ts`.

use axum::Router;

use crate::AppState;

/// `/ingest/agent-session`, outside `/api`. Registers no routes until the module is ported.
pub fn router() -> Router<AppState> {
    Router::new()
}
