//! Chat turns: the agent loop, its tool set and its routes.

pub mod agent;
pub mod builtin_tools;
pub mod compaction;
pub mod config;
pub mod destructive_tools;
pub mod meeting;
pub mod routes;
pub mod running;
pub mod service;
pub mod system_prompt;
pub mod tool_family;
pub mod tool_replay;
pub mod tool_review;
pub mod tool_review_evals;
pub mod types;
pub mod usage;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/chat`.
pub fn router() -> Router<AppState> {
    routes::router()
}
