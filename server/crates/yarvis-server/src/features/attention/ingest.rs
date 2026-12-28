//! The hooks' endpoints, mounted at `/ingest` on the loopback session
//! listener, outside the device-token wall.
//!
//! Only the scoped attention token gets in, and all it can do is create
//! attention items and put permission prompts in front of the user. A Claude
//! session's shell holding that token can raise a flag, or ask, without
//! reaching the rest of the API. Answering a prompt needs a device token
//! (`/api/attention/permissions`).

use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use sqlx::PgPool;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::MAX_SESSION_KEY;
use super::category::workspace_category;
use super::nav_target::nav_target_for;
use super::permissions::{
    NewPermissionRequest, PendingPermissions, PermissionDecision, PermissionRequestInfo,
    hook_output_for, summarize_permission, truncate,
};
use super::service::{
    AttentionKind, AttentionSource, NewAttention, create_attention, resolve_answered_prompt_items,
};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::{is_uuid, parse_uuid};

/// Header carrying the PTY id, from the session's `YARVIS_SESSION_KEY`.
pub const SESSION_KEY_HEADER: &str = "x-yarvis-session-key";

/// Header carrying the PTY's `YARVIS_SESSION_TOKEN`; see
/// [`session_token_matches`].
pub const SESSION_TOKEN_HEADER: &str = "x-yarvis-session-token";

/// Header the permission hooks name their workspace in.
pub const WORKSPACE_ID_HEADER: &str = "x-yarvis-workspace-id";

/// How long Claude Code waits for the permission hook (the hook's `timeout`
/// in the workspace's Claude settings).
pub const PERMISSION_HOOK_TIMEOUT: Duration = Duration::from_secs(86_400);

/// How long `/ingest/permission` holds a request open waiting for the user.
/// Claude Code shows its own dialog while the hook waits, and whichever is
/// answered first wins, so a long hold never keeps the user from the
/// terminal. Just under the hook's own timeout, so the reply beats curl's
/// deadline.
pub const PERMISSION_HOLD: Duration = Duration::from_secs(PERMISSION_HOOK_TIMEOUT.as_secs() - 10);

/// Largest hook body accepted. A Write's input carries the whole file, so
/// this is generous, but it stops a token holder parking huge bodies in
/// memory.
const MAX_PERMISSION_BODY_BYTES: usize = 2 * 1024 * 1024;

/// Caps on what a reply or prompt pulled from the transcript adds to the
/// request.
const MAX_CONTEXT_CHARS: usize = 2_000;

/// True when `token` is the core's signature of `session_key`: an HMAC under
/// a key no session holds, so a process can't mint a token for a terminal it
/// isn't running in. Every terminal holds the ingest token, which is why that
/// token is not the key.
pub fn session_token_matches(signing_key: &str, session_key: &str, token: &str) -> bool {
    if token.len() != 64
        || !token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return false;
    }
    let Ok(expected) = (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&token[i..i + 2], 16))
        .collect::<Result<Vec<u8>, _>>()
    else {
        return false;
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(signing_key.as_bytes())
        .expect("HMAC accepts a key of any length");
    mac.update(format!("session:{session_key}").as_bytes());
    mac.verify_slice(&expected).is_ok()
}

/// Whether PTY id `key` is one of workspace `workspace_id`'s terminals.
pub fn session_key_belongs_to(key: &str, workspace_id: &str) -> bool {
    key == format!("ws-claude:{workspace_id}") || key.starts_with(&format!("ws:{workspace_id}/"))
}

/// Compares two secrets in time that doesn't depend on where they differ.
fn same_secret(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `/ingest`, outside `/api`. Every handler takes [`AttentionToken`] first,
/// so the token is checked before anything else.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/attention", post(attention_route))
        .route("/permission", post(permission_route))
        .route("/permission/settled", post(settled_route))
}

/// Proof the request carries the scoped attention token and the database is
/// up.
pub struct AttentionToken;

impl FromRequestParts<AppState> for AttentionToken {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        IngestToken::from_request_parts(parts, state).await?;
        state.db.pool()?;
        Ok(Self)
    }
}

/// Proof the request carries the scoped attention token. The device tokens
/// and the session's own token are refused, which is the point of the scope.
pub struct IngestToken;

impl FromRequestParts<AppState> for IngestToken {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let presented = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        match presented {
            Some(token)
                if same_secret(token.as_bytes(), state.session_tokens.attention.as_bytes()) =>
            {
                Ok(Self)
            }
            _ => Err(ApiError::unauthorized()),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum IngestKind {
    Permission,
    Idle,
    Completed,
    Error,
    Info,
}

impl IngestKind {
    fn kind(self) -> AttentionKind {
        match self {
            Self::Permission => AttentionKind::Permission,
            Self::Idle => AttentionKind::Idle,
            Self::Completed => AttentionKind::Completed,
            Self::Error => AttentionKind::Error,
            Self::Info => AttentionKind::Info,
        }
    }

    /// A human summary for each kind, as the hook carries no message.
    fn default_body(self) -> &'static str {
        match self {
            Self::Permission => "Needs permission to continue",
            Self::Idle => "Waiting for your input",
            Self::Completed => "Finished — ready for you",
            Self::Error => "Hit an error",
            Self::Info => "Wants your attention",
        }
    }
}

/// What a Claude Code hook posts. The values baked into the workspace's
/// `.claude/settings.json` command are safe literals (a uuid, a fixed kind);
/// the session key comes from the PTY's `YARVIS_SESSION_KEY`, so an item
/// points at the exact terminal tab that raised it. `workspaceId` is absent
/// for a session outside any workspace. Unknown fields are dropped, as zod
/// did, and the parsed body is kept as the item's payload.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IngestBody {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_id: Option<String>,
    session_key: String,
    kind: IngestKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hook_event: Option<String>,
}

impl IngestBody {
    fn parse(body: &Bytes) -> Result<(Self, Option<Uuid>), ApiError> {
        let body: Self =
            serde_json::from_slice(body).map_err(|e| ApiError::bad_request(e.to_string()))?;
        let workspace_id = match &body.workspace_id {
            Some(raw) => Some(
                parse_uuid(raw)
                    .ok_or_else(|| ApiError::bad_request("workspaceId must be a uuid"))?,
            ),
            None => None,
        };
        let key_len = body.session_key.chars().count();
        if key_len == 0 || key_len > MAX_SESSION_KEY {
            return Err(ApiError::bad_request(format!(
                "sessionKey must be 1 to {MAX_SESSION_KEY} characters"
            )));
        }
        if body
            .hook_event
            .as_ref()
            .is_some_and(|e| e.chars().count() > 64)
        {
            return Err(ApiError::bad_request(
                "hookEvent must be at most 64 characters",
            ));
        }
        Ok((body, workspace_id))
    }
}

async fn workspace_name(db: &PgPool, workspace_id: Option<Uuid>) -> sqlx::Result<Option<String>> {
    let Some(id) = workspace_id else {
        return Ok(None);
    };
    sqlx::query_scalar("SELECT name FROM workspaces WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

async fn attention_route(
    _: AttentionToken,
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (body, workspace_id) = IngestBody::parse(&body)?;
    // Every terminal holds the ingest token, so one could otherwise raise an
    // item under another workspace's name.
    if workspace_id.is_some_and(|id| !session_key_belongs_to(&body.session_key, &id.to_string())) {
        return Err(ApiError::forbidden(
            "sessionKey isn't one of that workspace's terminals",
        ));
    }
    let db = state.db.pool()?;
    let workspace = workspace_id.map(|id| id.to_string());
    let item = create_attention(
        db,
        NewAttention {
            session_key: Some(body.session_key.clone()),
            workspace_id,
            body: Some(body.kind.default_body().into()),
            nav_target: Some(nav_target_for(&body.session_key, workspace.as_deref()).to_value()),
            payload: Some(serde_json::to_value(&body).expect("the body serializes")),
            ..NewAttention::new(
                AttentionSource::ClaudeHook,
                body.kind.kind(),
                workspace_category(db, workspace_id).await?,
                workspace_name(db, workspace_id)
                    .await?
                    .unwrap_or_else(|| "Claude session".into()),
            )
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": item.id }))))
}

/// Who a permission hook speaks for. The hook can't put these in the body,
/// which is Claude Code's stdin, so it sends them as headers.
pub struct SessionOrigin {
    pub session_key: String,
    /// The caller's word: check it with [`session_key_belongs_to`] before
    /// acting on the workspace.
    pub workspace_id: Option<Uuid>,
}

/// The session a hook speaks for, from its headers. Every terminal holds the
/// ingest token; only this one holds its own session token, so a hook can't
/// act under another terminal's name.
pub fn session_origin(state: &AppState, headers: &HeaderMap) -> Result<SessionOrigin, ApiError> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let workspace_id = match header(WORKSPACE_ID_HEADER).filter(|v| !v.is_empty()) {
        Some(raw) if is_uuid(raw) => parse_uuid(raw),
        Some(_) => return Err(ApiError::bad_request("workspaceId must be a uuid")),
        None => None,
    };
    let session_key = header(SESSION_KEY_HEADER).unwrap_or_default();
    let key_len = session_key.chars().count();
    if key_len == 0 || key_len > MAX_SESSION_KEY {
        return Err(ApiError::bad_request(format!(
            "sessionKey must be 1 to {MAX_SESSION_KEY} characters"
        )));
    }
    let token = header(SESSION_TOKEN_HEADER).unwrap_or_default();
    if !session_token_matches(&state.session_tokens.signing_key, session_key, token) {
        return Err(ApiError::forbidden(
            "session token does not match the session key",
        ));
    }
    Ok(SessionOrigin {
        session_key: session_key.to_string(),
        workspace_id,
    })
}

/// The stdin Claude Code gives a `PermissionRequest` hook, which the hook
/// posts as is. Only the fields the app shows are read.
#[derive(Deserialize)]
struct PermissionHook {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    permission_mode: Option<String>,
    tool_name: String,
    #[serde(default)]
    tool_input: Map<String, Value>,
}

impl PermissionHook {
    fn parse(body: &Bytes) -> Result<Self, ApiError> {
        let hook: Self =
            serde_json::from_slice(body).map_err(|e| ApiError::bad_request(e.to_string()))?;
        let too_long =
            |v: &Option<String>, max: usize| v.as_ref().is_some_and(|v| v.chars().count() > max);
        let name_len = hook.tool_name.chars().count();
        if name_len == 0
            || name_len > 256
            || too_long(&hook.session_id, 256)
            || too_long(&hook.cwd, 4096)
            || too_long(&hook.permission_mode, 64)
        {
            return Err(ApiError::bad_request("the hook input is malformed"));
        }
        Ok(hook)
    }
}

/// An empty reply: the hook prints nothing, so Claude Code shows its own
/// dialog.
fn no_decision(status: StatusCode) -> Response {
    status.into_response()
}

async fn read_hook_body(body: Body) -> Result<Bytes, Box<Response>> {
    crate::features::read_body(body, MAX_PERMISSION_BODY_BYTES, "too large")
        .await
        .map_err(|e| {
            Box::new(if e.status == StatusCode::PAYLOAD_TOO_LARGE {
                no_decision(StatusCode::PAYLOAD_TOO_LARGE)
            } else {
                e.into_response()
            })
        })
}

/// Holds the hook's connection until the user answers in the app. The reply
/// is the hook's stdout: a decision, or an empty body to leave the prompt to
/// Claude Code's own dialog.
async fn permission_route(
    _: AttentionToken,
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let arrived = Instant::now();
    if !state.attention_permissions.can_hold_another(None) {
        return no_decision(StatusCode::NO_CONTENT);
    }
    let origin = match session_origin(&state, &headers) {
        Ok(origin) => origin,
        Err(e) => return e.into_response(),
    };
    let body = match read_hook_body(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let hook = match PermissionHook::parse(&body) {
        Ok(hook) => hook,
        Err(e) => return e.into_response(),
    };
    if !state
        .attention_permissions
        .can_hold_another(Some(&origin.session_key))
    {
        return no_decision(StatusCode::NO_CONTENT);
    }
    let db = match state.db.pool() {
        Ok(db) => db.clone(),
        Err(e) => return ApiError::from(e).into_response(),
    };
    let workspace_name = match workspace_name(&db, origin.workspace_id).await {
        Ok(name) => name,
        Err(e) => return ApiError::from(e).into_response(),
    };

    // What the agent said just before asking is the best answer to "why does
    // it want this". Missing context never blocks the request.
    let activity = match (&hook.cwd, &hook.session_id) {
        (Some(cwd), Some(session_id)) => {
            crate::features::cc::read_session_activity_by_id(&state.claude_home, cwd, session_id, 1)
                .await
                .ok()
                .flatten()
        }
        _ => None,
    };
    let clip = |text: Option<&str>| text.map(|t| truncate(t, MAX_CONTEXT_CHARS));

    let request = NewPermissionRequest {
        session_key: origin.session_key,
        workspace_id: origin.workspace_id.map(|id| id.to_string()),
        workspace_name,
        tool_name: hook.tool_name,
        tool_input: hook.tool_input,
        cwd: hook.cwd,
        permission_mode: hook.permission_mode,
        last_reply: clip(
            activity
                .as_ref()
                .and_then(|a| a.last_reply.as_ref())
                .map(|t| t.text.as_str()),
        ),
        last_prompt: clip(
            activity
                .as_ref()
                .and_then(|a| a.prompts.last())
                .map(|t| t.text.as_str()),
        ),
    };

    // The wait runs on its own task, so the clean-up after a hook hangs up
    // still happens: the drop guard cancels `hook_gone` when this handler is
    // dropped with the connection.
    let hook_gone = CancellationToken::new();
    let guard = hook_gone.clone().drop_guard();
    // Counted from arrival, so the lookups above can't push the reply past
    // curl's own deadline.
    let hold = PERMISSION_HOLD.saturating_sub(arrived.elapsed());
    let wait = tokio::spawn(hold_for_decision(
        db,
        state.attention_permissions.clone(),
        request,
        hold,
        hook_gone,
    ));
    let decision = wait.await.ok().flatten();
    guard.disarm();

    match hook_output_for(decision.as_ref()) {
        Some(output) => Json(output).into_response(),
        None => no_decision(StatusCode::NO_CONTENT),
    }
}

/// Parks the request, raises its item and waits for the user, a timeout or
/// the hook hanging up. Then resolves the session's prompt items once
/// nothing from it waits any more.
async fn hold_for_decision(
    db: PgPool,
    store: PendingPermissions,
    request: NewPermissionRequest,
    hold: Duration,
    hook_gone: CancellationToken,
) -> Option<PermissionDecision> {
    let session_key = request.session_key.clone();
    // Another request may have taken the last slot since the route checked.
    let mut parked = store.park(request)?;
    let raised = tokio::spawn(raise_permission_item(db.clone(), parked.info.clone()));

    let decision = tokio::select! {
        decision = &mut parked.decision => decision.ok(),
        _ = tokio::time::sleep(hold) => None,
        _ = hook_gone.cancelled() => None,
    };
    drop(parked);

    // Answered here or in the terminal, or the hook ended, means this request
    // no longer blocks anyone. A timeout or a hand-back leaves the terminal
    // dialog waiting, so the item stays for the user to follow.
    let handled = decision
        .as_ref()
        .is_some_and(|d| *d != PermissionDecision::Terminal);
    let gone = decision.is_none() && hook_gone.is_cancelled();
    // The item may still be on its way in; resolving first would leave it
    // pending.
    let _ = raised.await;
    if (handled || gone) && !store.has_pending(&session_key) {
        if let Err(e) = resolve_answered_prompt_items(&db, &session_key).await {
            tracing::warn!("[attention] couldn't resolve a session's prompt items: {e}");
        }
        // Another request from the session may have arrived while that ran;
        // raise its item again so it isn't lost.
        if let Some(next) = store.list(Some(&session_key)).pop() {
            raise_permission_item(db, next).await;
        }
    }
    decision
}

/// Raises (or refreshes) the session's permission item to show this
/// request. A failure to store it is logged and never blocks the request.
async fn raise_permission_item(db: PgPool, info: PermissionRequestInfo) {
    let summary = summarize_permission(&info.tool_name, &info.tool_input);
    let workspace_id = info.workspace_id.as_deref().and_then(parse_uuid);
    let raised = async {
        let category = workspace_category(&db, workspace_id).await?;
        create_attention(
            &db,
            NewAttention {
                session_key: Some(info.session_key.clone()),
                workspace_id,
                body: Some(summary),
                nav_target: Some(
                    nav_target_for(&info.session_key, info.workspace_id.as_deref()).to_value(),
                ),
                payload: Some(json!({ "requestId": info.id, "toolName": info.tool_name })),
                ..NewAttention::new(
                    AttentionSource::ClaudeHook,
                    AttentionKind::Permission,
                    category,
                    info.workspace_name
                        .clone()
                        .unwrap_or_else(|| "Claude session".into()),
                )
            },
        )
        .await
    };
    if let Err(e) = raised.await {
        tracing::error!("[attention] could not raise a permission item: {e}");
    }
}

/// The stdin of the hooks that settle held prompts; only these fields are
/// read.
#[derive(Deserialize)]
struct SettledHook {
    hook_event_name: String,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default)]
    tool_input: Option<Map<String, Value>>,
}

/// Tells the app a session has moved past its held prompts, which the user
/// answered in Claude Code's own dialog. PostToolUse names the call that ran;
/// Stop and UserPromptSubmit mean the turn is over, so nothing it asked waits.
async fn settled_route(
    _: AttentionToken,
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let origin = match session_origin(&state, &headers) {
        Ok(origin) => origin,
        Err(e) => return e.into_response(),
    };
    let body = match read_hook_body(body).await {
        Ok(body) => body,
        Err(response) => return *response,
    };
    let hook: SettledHook = match serde_json::from_slice(&body) {
        Ok(hook) => hook,
        Err(e) => return ApiError::bad_request(e.to_string()).into_response(),
    };
    if hook.hook_event_name.chars().count() > 64
        || hook
            .tool_name
            .as_ref()
            .is_some_and(|t| t.chars().count() > 256)
    {
        return ApiError::bad_request("the hook input is malformed").into_response();
    }
    let store = &state.attention_permissions;
    match hook.hook_event_name.as_str() {
        "PostToolUse" => {
            if let Some(tool_name) = hook.tool_name.as_deref().filter(|t| !t.is_empty()) {
                let input = hook.tool_input.unwrap_or_default();
                store.settle(&origin.session_key, Some((tool_name, &input)));
                // A builder working while its factory step waits on the user
                // is back under the time limit.
                crate::features::factory::turn_end::tool_used(
                    &state,
                    &origin.session_key,
                    tool_name,
                );
            }
        }
        "Stop" => {
            store.settle(&origin.session_key, None);
            // A factory step's session that stopped without reporting is
            // reminded, then escalated.
            crate::features::factory::turn_end::turn_ended(&state, &origin.session_key);
        }
        "UserPromptSubmit" => store.settle(&origin.session_key, None),
        _ => {}
    }
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_token_is_the_signing_keys_hmac_of_the_session_key() {
        // As the core signs a PTY's `YARVIS_SESSION_TOKEN`.
        let mut mac = Hmac::<Sha256>::new_from_slice(b"key").unwrap();
        mac.update(b"session:ws-claude:a");
        let token: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(session_token_matches("key", "ws-claude:a", &token));
        assert!(!session_token_matches("key", "ws-claude:b", &token));
        assert!(!session_token_matches("other", "ws-claude:a", &token));
        assert!(!session_token_matches("key", "ws-claude:a", "not-hex"));
        assert!(!session_token_matches(
            "key",
            "ws-claude:a",
            &token.to_uppercase()
        ));
        assert!(!session_token_matches("key", "ws-claude:a", ""));
    }

    #[test]
    fn a_session_key_belongs_to_its_workspace_only() {
        assert!(session_key_belongs_to("ws-claude:w1", "w1"));
        assert!(session_key_belongs_to("ws:w1/t2/p1", "w1"));
        assert!(!session_key_belongs_to("ws:w10/t2/p1", "w1"));
        assert!(!session_key_belongs_to("tab:terminal/t1", "w1"));
    }
}
