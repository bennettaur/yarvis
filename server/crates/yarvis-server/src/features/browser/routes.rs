//! The browser bridge's endpoints, mounted at `/browser` outside the device
//! token wall. Like attention ingest, they authenticate with their own scoped
//! token, so the extension's host reaches these routes without a device
//! token. The same host posts the browsing history (`history`).
//! With the side panel's chat mounted, that token also runs agent
//! turns and reads recent chats from every surface, since the panel picks
//! from them.

use axum::Json;
use axum::body::Body;
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};

use super::bridge::{BrowserProfile, CommandResult, POLL_HOLD, PollResult};
use crate::AppState;
use crate::error::ApiError;
use crate::features::{QueryPairs, read_body};

/// A page's text is capped by the tool asking for it; this bounds a
/// misbehaving sender.
const MAX_RESULT_BYTES: usize = 2_000_000;

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .nest("/chat", super::chat::router())
        .route("/ping", get(ping))
        .route("/next", get(next))
        .route("/result", post(result))
        .route("/history", post(super::history::record_route))
}

/// Proof the request is addressed to this machine's loopback and carries the
/// browser token. Device tokens and the other scoped tokens are refused.
pub struct BrowserToken;

impl FromRequestParts<AppState> for BrowserToken {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        // A page can resolve a name it controls to 127.0.0.1 and reach a
        // loopback port, so the Host must name loopback itself.
        let host = parts
            .headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        if !is_loopback_host(host) {
            return Err(ApiError::forbidden("unexpected host"));
        }
        let presented = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        match presented {
            Some(token)
                if same_secret(token.as_bytes(), state.session_tokens.browser.as_bytes()) =>
            {
                Ok(Self)
            }
            _ => Err(ApiError::unauthorized()),
        }
    }
}

/// `127.0.0.1` or `localhost`, with or without a port.
fn is_loopback_host(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    matches!(name, "127.0.0.1" | "localhost")
}

fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Lets the host show an instance as connected without waiting out a long poll.
async fn ping(_: BrowserToken) -> StatusCode {
    StatusCode::NO_CONTENT
}

/// Control, format and private-use characters, which a profile name typed in
/// the extension never needs and a model would read back.
pub(super) fn is_hidden(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{AD}' | '\u{600}'..='\u{605}' | '\u{61C}' | '\u{6DD}' | '\u{70F}' | '\u{180E}'
            | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E000}'..='\u{F8FF}' | '\u{E0001}' | '\u{E0020}'..='\u{E007F}'
            | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}')
}

/// How a Chrome profile identifies itself. The name is what the user typed
/// in the extension and what a model passes back, so it is kept short and
/// printable, the same cleaning `extension/profile.js` applies when it is saved.
pub(super) fn parse_profile(id: Option<&str>, name: Option<&str>) -> Option<BrowserProfile> {
    let id = id.filter(|id| {
        (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })?;
    let cleaned: String = name?.chars().filter(|c| !is_hidden(*c)).collect();
    let name: String = cleaned.trim().chars().take(40).collect();
    if name.is_empty() {
        return None;
    }
    Some(BrowserProfile {
        id: id.to_string(),
        name,
    })
}

/// Long poll: answers with the next command, or 204 once the hold expires.
/// A client that goes away mid-hold drops this handler, and the bridge gives
/// back any command it had already handed over.
async fn next(_: BrowserToken, State(state): State<AppState>, query: QueryPairs) -> Response {
    let Some(profile) = parse_profile(query.get("profile"), query.get("name")) else {
        return ApiError::bad_request("profile id and name required").into_response();
    };
    match state.browser.next(profile, POLL_HOLD).await {
        PollResult::Superseded => ApiError::conflict("another host is polling").into_response(),
        PollResult::Idle => StatusCode::NO_CONTENT.into_response(),
        PollResult::Command(item) => Json(item).into_response(),
    }
}

fn too_large() -> ApiError {
    ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "result too large")
}

/// Holds the result to the shape the extension sends. A long `error` is cut
/// rather than refused: a 400 here would leave the tool waiting out its
/// timeout.
fn parse_result(body: Value) -> Option<(String, CommandResult)> {
    let mut object = match body {
        Value::Object(object) => object,
        _ => return None,
    };
    let id = match object.remove("id") {
        Some(Value::String(id)) if (1..=64).contains(&id.chars().count()) => id,
        _ => return None,
    };
    let ok = object.remove("ok")?.as_bool()?;
    let error = match object.remove("error") {
        None => None,
        Some(Value::String(error)) => Some(error.chars().take(1000).collect()),
        Some(_) => return None,
    };
    Some((
        id,
        CommandResult {
            ok,
            data: object.remove("data"),
            error,
        },
    ))
}

async fn result(
    _: BrowserToken,
    State(state): State<AppState>,
    parts: axum::http::HeaderMap,
    body: Body,
) -> Result<Json<Value>, ApiError> {
    let declared = parts
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if declared > MAX_RESULT_BYTES as u64 {
        return Err(too_large());
    }
    let body = read_body(body, MAX_RESULT_BYTES, "result too large").await?;
    let parsed: Value =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad_request("invalid JSON"))?;
    let (id, result) =
        parse_result(parsed).ok_or_else(|| ApiError::bad_request("invalid result"))?;
    // A late answer, after the tool gave up, is not the sender's mistake.
    Ok(Json(
        json!({ "delivered": state.browser.complete(&id, result) }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_the_host_to_loopback() {
        assert!(is_loopback_host("127.0.0.1:8765"));
        assert!(is_loopback_host("localhost:8765"));
        assert!(is_loopback_host("localhost"));
        assert!(!is_loopback_host("evil.example:8765"));
        assert!(!is_loopback_host("127.0.0.1.evil.example:8765"));
        assert!(!is_loopback_host(""));
    }

    #[test]
    fn strips_control_characters_from_the_profile_name() {
        assert_eq!(
            parse_profile(Some("p1"), Some("\u{1b}work\n")),
            Some(BrowserProfile {
                id: "p1".into(),
                name: "work".into()
            })
        );
        assert_eq!(parse_profile(Some("p1"), Some(" \u{200B} ")), None);
        assert_eq!(parse_profile(Some("p 1"), Some("work")), None);
        assert_eq!(parse_profile(None, Some("work")), None);
    }

    #[test]
    fn cuts_a_long_error_rather_than_refusing_it() {
        let (_, result) =
            parse_result(json!({ "id": "x", "ok": false, "error": "e".repeat(5000) })).unwrap();
        assert_eq!(result.error.unwrap().len(), 1000);
        assert!(parse_result(json!({})).is_none());
        assert!(parse_result(json!({ "id": "x", "ok": "yes" })).is_none());
    }
}
