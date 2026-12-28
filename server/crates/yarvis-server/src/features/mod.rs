//! The app's features. Clients call each one at `/api/sidecar/api/<path>`.
//! `docs/rust-port.md` has the conventions.
//!
//! [`scopes::native_guard`] authenticates every request with the scope its
//! path needs and puts the device in the request's extensions.

pub mod activity;
pub mod agent_runs;
pub mod agent_tools;
pub mod agents;
pub mod alarms;
pub mod artifacts;
pub mod attention;
pub mod azure;
pub mod azure_boards;
pub mod browser;
pub mod cc;
pub mod channel;
pub mod chat;
pub mod claude_tasks;
pub mod clipboard;
pub mod code_mode;
pub mod core;
pub mod custom_providers;
pub mod digest;
pub mod events;
pub mod factory;
pub mod fencing;
pub mod github;
pub mod google;
pub mod heads_down;
pub mod help;
pub mod improvements;
pub mod issues;
pub mod jira;
pub mod jobs;
pub mod keep_awake;
pub mod lib;
pub mod llm;
pub mod logs;
pub mod mcp;
pub mod mcp_server;
pub mod memory;
pub mod offload;
pub mod omni;
pub mod pr;
pub mod projects;
pub mod questions;
pub mod reflections;
pub mod revert_investigation;
pub mod review_prep;
pub mod review_workspaces;
pub mod scheduled_tasks;
pub mod scopes;
pub mod settings;
pub mod signed_approvals;
pub mod startup;
pub mod tasks;
pub mod telegram;
pub mod todos;
pub mod verification_reports;
pub mod verify;
pub mod voice;
pub mod web;
pub mod wip;
pub mod work_streams;
pub mod workspaces;

use axum::Router;
use axum::body::Bytes;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use uuid::Uuid;

use crate::AppState;
use crate::error::ApiError;

/// The whole secrets blob, from the cache when it is fresh. A failed read is
/// a 500 with the cause logged, never an empty blob.
pub(crate) async fn secrets_root(state: &AppState) -> Result<serde_json::Value, ApiError> {
    state
        .secrets
        .read_root_async()
        .await
        .map_err(ApiError::internal)
}

pub fn router(state: &AppState) -> Router<AppState> {
    Router::new()
        .nest("/alarms", alarms::router())
        .nest("/attention", attention::router())
        .nest("/browser-history", browser::history::settings_router())
        .nest("/calendar", google::router())
        .nest("/cc", cc::router())
        .nest("/clipboard", clipboard::router())
        .nest("/custom-providers", custom_providers::router())
        .nest("/events", events::router())
        .nest("/memory", memory::router(state))
        .nest("/omni", omni::router())
        .nest("/projects", projects::router())
        .nest("/tasks", tasks::router())
        .nest("/todos", todos::router())
        .nest("/voice", voice::router())
        .merge(llm::routes::router())
        .nest("/activity", activity::router())
        .nest("/agent-runs", agent_runs::router())
        .nest("/artifacts", artifacts::router())
        .nest("/azure", azure::router())
        .nest("/azure-boards", azure_boards::router())
        .nest("/chat", chat::router())
        .nest("/decision-evals", chat::tool_review_evals::router())
        .nest("/decision-playground", agents::decision_playground_router())
        .nest("/decision-records", agents::decision_records_router())
        .nest("/factory", factory::router())
        .nest("/offload", offload::router())
        .nest("/github", github::router())
        .nest("/github-auth", github::auth_router())
        .nest("/heads-down", heads_down::routes::router())
        .nest("/improvements", improvements::router())
        .nest("/issues", issues::router())
        .nest("/jira", jira::router())
        .nest("/jobs", jobs::routes::router())
        .nest("/keep-awake", keep_awake::router())
        .nest("/logs", logs::router())
        .nest("/mcp", mcp::routes::router())
        .nest("/mcp-endpoint", mcp_server::router())
        .nest(
            "/mutation-testing-config",
            review_workspaces::mutation_routes::config_router(),
        )
        .nest("/pr", pr::routes::router())
        .nest("/pr-models", pr::model_routes::router())
        .nest(
            "/prevention-suggestions",
            review_workspaces::verification::prevention::router(),
        )
        .nest("/questions", questions::router())
        .nest("/repos", workspaces::routes::repos_router())
        .nest("/review-prep", review_prep::router())
        .nest("/review-workspaces", review_workspaces::routes::router())
        .nest("/revert-investigations", revert_investigation::router())
        .nest("/scheduled-tasks", scheduled_tasks::routes::router())
        .nest("/signed-approvals", signed_approvals::router())
        .nest("/specialists", agents::router())
        .nest("/telegram", telegram::router())
        .nest("/verification-reports", verification_reports::router())
        .nest("/wip", wip::router())
        .nest("/work-streams", work_streams::router())
        .nest("/workspaces", workspaces::routes::router())
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            scopes::native_guard,
        ))
}

/// The routes agent sessions, their hooks and the browser host call, outside
/// `/api`, each behind its own scoped token rather than a device token.
/// Served only on the session listener ([`crate::session_listener`]), on
/// loopback, never on the main one.
pub fn session_router(state: &AppState) -> Router<AppState> {
    // Every handler also checks the attention token itself. The layer keeps a
    // route that forgets to from being open; it covers the fallback too, so
    // unknown paths answer 401.
    let ingest = Router::new()
        .merge(attention::ingest::router())
        .nest("/activity", activity::ingest_router())
        .nest("/agent-session", workspaces::agent_session_ingest::router())
        .nest("/channel", channel::router())
        .nest("/github-read", factory::gh_read::route::router())
        .nest("/shaping", factory::shaping::web_fetch::router())
        .fallback(|| async { axum::http::StatusCode::NOT_FOUND })
        .layer(axum::middleware::from_extractor_with_state::<
            attention::ingest::IngestToken,
            AppState,
        >(state.clone()));
    Router::new()
        .nest("/ingest", ingest)
        .nest("/browser", browser::router())
        .nest("/mcp", mcp_server::endpoint_router())
}

/// The request's query string as its pairs, for routes that take a key more
/// than once (`?type=a&type=b`), which `axum::extract::Query` can't read.
pub struct QueryPairs(Vec<(String, String)>);

impl QueryPairs {
    /// The first value for `key`, as Hono's `c.req.query(key)` gave it.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Every value for `key`, in order.
    pub fn all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.0
            .iter()
            .filter(move |(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
}

impl<S: Send + Sync> FromRequestParts<S> for QueryPairs {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let query = parts.uri.query().unwrap_or_default();
        Ok(Self(
            url::form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect(),
        ))
    }
}

/// Reads at most `limit` bytes of a request body; more is a 413 with
/// `message`. For a route whose cap is above axum's 2 MB default body limit,
/// which applies only to the `Bytes`/`Json` extractors, not to a raw `Body`.
pub(crate) async fn read_body(
    body: axum::body::Body,
    limit: usize,
    message: &str,
) -> Result<Bytes, ApiError> {
    use http_body_util::{BodyExt, LengthLimitError, Limited};
    match Limited::new(body, limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(e) if e.downcast_ref::<LengthLimitError>().is_some() => Err(ApiError::new(
            axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            message,
        )),
        Err(e) => Err(ApiError::bad_request(format!(
            "couldn't read the request: {e}"
        ))),
    }
}

/// Parses a JSON body: a body that isn't JSON, or doesn't match `T`, is a 400
/// naming what was wrong. The error is a string, which the web UI reads.
/// `T` may borrow from the body.
pub fn json_body<'a, T: serde::Deserialize<'a>>(body: &'a Bytes) -> Result<T, ApiError> {
    serde_json::from_slice(body).map_err(|e| ApiError::bad_request(e.to_string()))
}

/// Whether `id` is shaped like a UUID. Matched by shape rather than parsed:
/// Postgres accepts ids whose version bits a strict parser would refuse.
pub fn is_uuid(id: &str) -> bool {
    let bytes = id.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// [`is_uuid`], then parsed: `Uuid::parse_str` alone also accepts the braced,
/// simple and urn forms, which zod's `.uuid()` refused.
pub fn parse_uuid(raw: &str) -> Option<Uuid> {
    is_uuid(raw).then(|| Uuid::parse_str(raw).ok()).flatten()
}

/// Whether `url` is an http(s) link: the only kind a client opens from a
/// Join button or an attachment, so a `file:` or `javascript:` URL never is.
pub fn is_web_link(url: &str) -> bool {
    let lower = url.get(..8).unwrap_or(url).to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

/// Lowercase hex, two characters a byte. Hashes in this form are stored and
/// compared, so it must not change.
pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// 16 random bytes as 32 hex characters, for nonces and request ids.
pub fn random_hex() -> String {
    hex(&rand::random::<[u8; 16]>())
}

/// The longest query an OAuth callback takes. Its query is a code, a state
/// and maybe an error, so anything bigger isn't one.
pub const MAX_CALLBACK_QUERY: usize = 8 * 1024;

/// A field a PATCH body may set, clear (`null`) or leave alone (absent).
/// A plain `Option<Option<T>>` reads both absent and `null` as `None`. Mark
/// the field `#[serde(default)]` so an absent one stays `Absent`.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Patch<T> {
    #[default]
    Absent,
    Null,
    Value(T),
}

impl<T> Patch<T> {
    /// `None` when absent, `Some(None)` when cleared.
    pub fn into_option(self) -> Option<Option<T>> {
        match self {
            Self::Absent => None,
            Self::Null => Some(None),
            Self::Value(v) => Some(Some(v)),
        }
    }

    /// For a field zod declared `.optional()` but not `.nullish()`, where
    /// `null` is invalid rather than a clear.
    pub fn non_null(self, field: &str) -> Result<Option<T>, ApiError> {
        match self {
            Self::Absent => Ok(None),
            Self::Value(v) => Ok(Some(v)),
            Self::Null => Err(ApiError::bad_request(format!("{field} can't be null"))),
        }
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for Patch<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(deserializer)? {
            None => Self::Null,
            Some(v) => Self::Value(v),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uuid_shape() {
        assert!(is_uuid("00000000-0000-4000-8000-000000000000"));
        assert!(is_uuid("ABCDEF00-0000-0000-0000-000000000000"));
        assert!(!is_uuid("not-a-uuid"));
        assert!(!is_uuid("00000000-0000-4000-8000-00000000000g"));
    }

    #[test]
    fn web_links_are_http_or_https_only() {
        assert!(is_web_link("https://meet.google.com/abc"));
        assert!(is_web_link("HTTP://example.com"));
        assert!(!is_web_link("file:///etc/passwd"));
        assert!(!is_web_link("javascript:alert(1)"));
        assert!(!is_web_link("http"));
    }

    #[test]
    fn patch_tells_absent_from_null() {
        #[derive(serde::Deserialize)]
        struct Body {
            #[serde(default)]
            a: Patch<String>,
            #[serde(default)]
            b: Patch<String>,
            #[serde(default)]
            c: Patch<String>,
        }
        let body: Body = serde_json::from_str(r#"{"a": null, "b": "x"}"#).unwrap();
        assert_eq!(body.a, Patch::Null);
        assert_eq!(body.b, Patch::Value("x".into()));
        assert_eq!(body.c, Patch::Absent);
    }
}
