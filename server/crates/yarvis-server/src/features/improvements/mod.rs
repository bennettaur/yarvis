//! What Yarvis suggests would help it do its work: a new specialist, a change
//! to something it has, or a tool it lacks. Suggestions wait under Settings →
//! Assistant until the user accepts or dismisses them. Accepting a specialist
//! writes its file; accepting anything else only keeps the idea.

mod routes;
pub mod service;
pub mod tools;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/improvements`.
pub fn router() -> Router<AppState> {
    routes::router()
}
