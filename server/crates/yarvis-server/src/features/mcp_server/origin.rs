//! Who is calling the endpoint, read from the headers a workspace's
//! `.mcp.json` sets.

use std::sync::LazyLock;

use axum::http::HeaderMap;
use regex::Regex;

use super::WORKSPACE_HEADER;
use crate::features::attention::ingest::{
    SESSION_KEY_HEADER, SESSION_TOKEN_HEADER, session_key_belongs_to, session_token_matches,
};

const MAX_SESSION_KEY: usize = 256;

/// A uuid by shape, as Postgres takes it: the RFC version and variant bits
/// aren't checked.
pub const UUID_SHAPE: &str = "^[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$";

static UUID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(UUID_SHAPE).expect("the uuid pattern compiles"));

pub fn is_uuid_shaped(value: &str) -> bool {
    UUID_RE.is_match(value)
}

/// Where a question comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuestionOrigin {
    /// Set only when the session token proves the caller runs in that terminal.
    pub session_key: Option<String>,
    pub workspace_id: Option<String>,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or_default()
}

const MAX_CLIENT_NAME: usize = 40;

/// What the client calls itself: the product in its `User-Agent`, such as
/// `claude-code` in `claude-code/2.1.0 (cli)`. The endpoint keeps no session,
/// so the name given in the MCP handshake isn't there on a later call. It is
/// only the caller's claim, so it is held to a short plain token.
pub fn client_name(headers: &HeaderMap) -> Option<String> {
    let product = header(headers, "user-agent")
        .split(['/', ' '])
        .next()
        .unwrap_or_default();
    let plain = !product.is_empty()
        && product.len() <= MAX_CLIENT_NAME
        && product
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    plain.then(|| product.to_string())
}

/// Which session is asking. The key counts only when the session token
/// matches it, as on attention ingest: the key decides which workspace's
/// prompts a question opens and chains with, so a process in one terminal
/// mustn't claim another's. With a verified key the workspace must be the
/// key's own; without one it is the caller's unchecked claim, which only
/// groups the item. A missing or malformed value reads as absent, since an
/// unset variable in `.mcp.json` expands to an empty string.
pub fn question_origin(headers: &HeaderMap, signing_key: &str) -> QuestionOrigin {
    let session_key = header(headers, SESSION_KEY_HEADER);
    let workspace_id = header(headers, WORKSPACE_HEADER);
    let token = header(headers, SESSION_TOKEN_HEADER);
    // `chat:` keys belong to the in-app assistant's questions, which show as
    // "Yarvis"; a coding agent claiming one could post under that name.
    let valid = !session_key.is_empty()
        && session_key.len() <= MAX_SESSION_KEY
        && !session_key.starts_with("chat:")
        && session_token_matches(signing_key, session_key, token);
    let workspace_ok = is_uuid_shaped(workspace_id)
        && (!valid || session_key_belongs_to(session_key, workspace_id));
    QuestionOrigin {
        session_key: valid.then(|| session_key.to_string()),
        workspace_id: workspace_ok.then(|| workspace_id.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderName, HeaderValue};
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;

    use super::*;

    const SIGNING_KEY: &str = "test-token";
    const KEY: &str = "ws-claude:11111111-1111-1111-1111-111111111111";

    fn token_for(key: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(SIGNING_KEY.as_bytes()).unwrap();
        mac.update(format!("session:{key}").as_bytes());
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn origin(pairs: &[(&str, &str)]) -> QuestionOrigin {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        question_origin(&headers, SIGNING_KEY)
    }

    #[test]
    fn reads_the_session_and_workspace_a_workspaces_mcp_json_sends() {
        let token = token_for(KEY);
        assert_eq!(
            origin(&[
                ("X-Yarvis-Session-Key", KEY),
                ("X-Yarvis-Session-Token", &token),
                ("X-Yarvis-Workspace", "11111111-1111-1111-1111-111111111111"),
            ]),
            QuestionOrigin {
                session_key: Some(KEY.into()),
                workspace_id: Some("11111111-1111-1111-1111-111111111111".into()),
            }
        );
    }

    #[test]
    fn names_a_client_by_its_user_agent_product() {
        let named = |agent: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("user-agent", HeaderValue::from_str(agent).unwrap());
            client_name(&headers)
        };
        assert_eq!(
            named("claude-code/2.1.0 (cli)").as_deref(),
            Some("claude-code")
        );
        assert_eq!(named("opencode").as_deref(), Some("opencode"));
        assert_eq!(named("<script>/1"), None);
        assert_eq!(named(&"x".repeat(41)), None);
        assert_eq!(client_name(&HeaderMap::new()), None);
    }

    #[test]
    fn treats_missing_empty_malformed_or_oversized_values_as_absent() {
        assert_eq!(origin(&[]), QuestionOrigin::default());
        // What an unset `${VAR:-}` expands to.
        assert_eq!(
            origin(&[("X-Yarvis-Session-Key", ""), ("X-Yarvis-Workspace", "")]),
            QuestionOrigin::default()
        );
        let long = "x".repeat(257);
        assert_eq!(
            origin(&[
                ("X-Yarvis-Session-Key", &long),
                ("X-Yarvis-Workspace", "not-a-uuid")
            ]),
            QuestionOrigin::default()
        );
    }

    #[test]
    fn refuses_a_chat_session_key_which_only_the_in_app_assistant_may_use() {
        let token = token_for("chat:some-chat");
        assert_eq!(
            origin(&[
                ("X-Yarvis-Session-Key", "chat:some-chat"),
                ("X-Yarvis-Session-Token", &token),
            ])
            .session_key,
            None
        );
    }

    #[test]
    fn refuses_a_session_key_without_its_own_terminals_token() {
        assert_eq!(origin(&[("X-Yarvis-Session-Key", KEY)]).session_key, None);
        let other = token_for("ws-claude:other");
        assert_eq!(
            origin(&[
                ("X-Yarvis-Session-Key", KEY),
                ("X-Yarvis-Session-Token", &other)
            ])
            .session_key,
            None
        );
    }

    #[test]
    fn drops_a_workspace_that_isnt_the_verified_sessions_own() {
        let token = token_for(KEY);
        assert_eq!(
            origin(&[
                ("X-Yarvis-Session-Key", KEY),
                ("X-Yarvis-Session-Token", &token),
                ("X-Yarvis-Workspace", "22222222-2222-2222-2222-222222222222"),
            ]),
            QuestionOrigin {
                session_key: Some(KEY.into()),
                workspace_id: None,
            }
        );
    }
}
