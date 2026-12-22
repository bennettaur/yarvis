//! The hooks on a shaping session's web fetches. A session that has read
//! private code could send it out in a URL, or reach this machine or a work
//! network, and Claude Code's WebFetch checks neither. So:
//!
//! - a URL the user typed goes ahead ([`prompt_route`] records those);
//! - a private address is refused, typed or not;
//! - any other URL asks the user.
//!
//! Looking up an untyped host to check it tells that name to its DNS server
//! before the user is asked. "Typed" means submitted in a prompt, so it takes
//! in pastes and what the Yarvis assistant types into the terminal.
//!
//! This narrows one way out for a model that isn't working against it. It is
//! not a sandbox: Bash and MCP tools can reach the network too, under the
//! user's own approvals.

use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use url::{Host, Url};
use uuid::Uuid;
use yarvis_llm::url_safety::{OutboundUrlOptions, is_refused_address, validate_outbound_url};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::attention::ingest::{AttentionToken, session_key_belongs_to, session_origin};
use crate::features::json_body;
use crate::features::web::provenance::{is_user_given_url, urls_in};

/// A prompt can carry a long paste.
const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_URL_BYTES: usize = 4096;
const MAX_URLS_PER_PROMPT: usize = 200;
const MAX_TYPED_URLS: i32 = 2000;
/// Well under the hook's own limit, so a slow lookup still gets an answer.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(4);

/// `/ingest/shaping`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/prompt", post(prompt_route))
        .route("/web-fetch", post(web_fetch_route))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// The workspace whose own terminal is asking.
fn calling_workspace(state: &AppState, headers: &HeaderMap) -> ApiResult<Uuid> {
    let origin = session_origin(state, headers)?;
    origin
        .workspace_id
        .filter(|id| session_key_belongs_to(&origin.session_key, &id.to_string()))
        .ok_or_else(|| ApiError::forbidden("not one of the workspace's terminals"))
}

#[derive(Deserialize)]
struct PromptHook {
    prompt: String,
}

/// Keeps the URLs of a prompt the user typed, and nothing else of it.
async fn prompt_route(
    _: AttentionToken,
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<StatusCode> {
    let workspace_id = calling_workspace(&state, &headers)?;
    let hook: PromptHook = json_body(&body)?;
    let urls: Vec<String> = urls_in([hook.prompt.as_str()])
        .into_iter()
        .filter(|url| url.len() <= MAX_URL_BYTES)
        .take(MAX_URLS_PER_PROMPT)
        .collect();
    if !urls.is_empty() {
        sqlx::query(
            "UPDATE factory_shaping_runs
             SET typed_urls = ARRAY(SELECT DISTINCT unnest(typed_urls || $2)), updated_at = now()
             WHERE workspace_id = $1 AND cardinality(typed_urls) < $3",
        )
        .bind(workspace_id)
        .bind(&urls)
        .bind(MAX_TYPED_URLS)
        .execute(state.db.pool()?)
        .await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct WebFetchHook {
    tool_input: WebFetchInput,
}

#[derive(Deserialize)]
struct WebFetchInput {
    url: String,
}

/// Answers the `PreToolUse` hook. The reply is the hook's output.
async fn web_fetch_route(
    _: AttentionToken,
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let workspace_id = calling_workspace(&state, &headers)?;
    let hook: WebFetchHook = json_body(&body)?;
    let decision = decide(state.db.pool()?, workspace_id, &hook.tool_input.url).await?;
    Ok(Json(decision.hook_output()))
}

#[derive(Debug, PartialEq, Eq)]
pub enum FetchDecision {
    Allow,
    Ask(String),
    Deny(String),
}

impl FetchDecision {
    /// What Claude Code reads from a `PreToolUse` hook.
    pub fn hook_output(&self) -> Value {
        let (decision, reason) = match self {
            Self::Allow => ("allow", "The user gave this URL."),
            Self::Ask(why) => ("ask", why.as_str()),
            Self::Deny(why) => ("deny", why.as_str()),
        };
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": decision,
                "permissionDecisionReason": reason,
            }
        })
    }
}

async fn decide(db: &PgPool, workspace_id: Uuid, raw: &str) -> sqlx::Result<FetchDecision> {
    let url = match validate_outbound_url(raw, OutboundUrlOptions::default()) {
        Ok(url) => url,
        Err(e) => return Ok(FetchDecision::Deny(e.to_string())),
    };
    match resolves_privately(&url).await {
        Some(false) => {}
        Some(true) => {
            return Ok(FetchDecision::Deny(
                "refusing to reach a private address".into(),
            ));
        }
        None => {
            return Ok(FetchDecision::Ask(
                "Yarvis couldn't look up this address to check it isn't private.".into(),
            ));
        }
    }
    let typed: Option<Vec<String>> =
        sqlx::query_scalar("SELECT typed_urls FROM factory_shaping_runs WHERE workspace_id = $1")
            .bind(workspace_id)
            .fetch_optional(db)
            .await?;
    let typed = typed.unwrap_or_default().into_iter().collect();
    Ok(if is_user_given_url(raw, &typed) {
        FetchDecision::Allow
    } else {
        FetchDecision::Ask(
            "You didn't type this URL. Check it carries nothing private before you allow it."
                .into(),
        )
    })
}

/// Whether any address the URL's host resolves to is private. `None` when the
/// lookup fails. A literal address was checked with the URL.
async fn resolves_privately(url: &Url) -> Option<bool> {
    let Some(Host::Domain(name)) = url.host() else {
        return Some(false);
    };
    let port = url.port_or_known_default()?;
    let lookup = tokio::net::lookup_host((name, port));
    let addresses = tokio::time::timeout(RESOLVE_TIMEOUT, lookup)
        .await
        .ok()?
        .ok()?;
    Some(
        addresses
            .into_iter()
            .any(|a| is_refused_address(a.ip(), OutboundUrlOptions::default())),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn looks_up_a_name_to_see_whether_it_is_private() {
        let check = async |url: &str| resolves_privately(&Url::parse(url).unwrap()).await;
        assert_eq!(check("http://localhost/").await, Some(true));
        let unresolvable = format!("http://{}.test/", "a".repeat(64));
        assert_eq!(check(&unresolvable).await, None);
    }
}
