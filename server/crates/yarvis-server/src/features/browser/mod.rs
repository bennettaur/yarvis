//! The Chrome bridge: the extension's native host polls for work and posts
//! answers, and the side panel chats through the same host.

pub mod bridge;
pub mod chat;
pub mod chat_runtime;
pub mod discovery;
pub mod history;
pub mod history_tools;
pub mod host;
pub mod listen;
pub mod routes;
pub mod tools;

pub use bridge::BrowserBridge;

use axum::Router;

use crate::AppState;

/// `/browser`, outside `/api`, behind the browser token.
pub fn router() -> Router<AppState> {
    routes::router()
}
