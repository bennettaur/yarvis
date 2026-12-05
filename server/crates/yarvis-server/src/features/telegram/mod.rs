//! The Telegram remote-control bot: chat with Yarvis and run a few commands
//! from a Telegram chat on the allowlist. Ported from `sidecar/src/telegram/`.

pub mod access;
pub mod bot;
pub mod client;
pub mod commands;
pub mod config;
pub mod otp_gate;
pub mod security_log;
pub mod service;
pub mod state;
pub mod totp;

pub use bot::{BotError, start};
pub use state::State;

use axum::extract::{Query, State as AxumState};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;

/// `/api/sidecar/api/telegram`.
pub fn router() -> Router<AppState> {
    Router::new().route("/security-events", get(security_events))
}

#[derive(Deserialize)]
struct SinceQuery {
    since: Option<String>,
}

/// Auth events newer than `since`, the highest sequence the desktop app has
/// seen, so it only notifies about new activity. A missing or non-numeric
/// `since` returns everything.
async fn security_events(
    AxumState(state): AxumState<AppState>,
    Query(query): Query<SinceQuery>,
) -> Json<Value> {
    // As JavaScript's `Number`: "" is 0, and anything unparsable is ignored.
    let since = query
        .since
        .as_deref()
        .map(str::trim)
        .map(|s| {
            if s.is_empty() {
                Some(0.0)
            } else {
                s.parse::<f64>().ok()
            }
        })
        .and_then(|n| n.filter(|n| n.is_finite()))
        .unwrap_or(0.0);
    Json(json!({ "events": state.telegram.security_events_since(since) }))
}
