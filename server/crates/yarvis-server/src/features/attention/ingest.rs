//! The hooks' endpoints: agent sessions raise attention items and permission
//! prompts here, with the scoped attention token.

use axum::Router;

use crate::AppState;

/// `/ingest`, outside `/api`. Registers no routes until the module is ported.
pub fn router() -> Router<AppState> {
    Router::new()
}
