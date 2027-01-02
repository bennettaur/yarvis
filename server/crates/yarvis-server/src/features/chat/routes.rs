//! The chat routes under `/api/chat`: the provider list, the turn budget,
//! sessions, a turn streamed over SSE, and the answers to its approval
//! requests.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use futures_util::{FutureExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use yarvis_llm::catalog::ModelCapability;
use yarvis_llm::effort::ReasoningEffort;
use yarvis_llm::error::{client_error, describe_error, error_detail};
use yarvis_llm::registry::{available_providers, resolve_model};

use super::agent::{AgentEvent, AgentTurnParams, ModelRef, not_users_own, run_agent_turn};
use super::config::{
    ChatConfig, MAX_COMPACT_AT_TOKENS, MAX_OUTPUT_TOKENS_CEILING, MAX_STEPS_CEILING,
    MAX_TOOL_RESULT_CHARS_CEILING, MIN_COMPACT_AT_TOKENS, get_chat_budget, get_chat_config,
    save_chat_config,
};
use super::service::{
    ChatMessage, ChatSession, DeleteOutcome, Role, create_session, delete_session, get_messages,
    list_sessions, rewind_to_message,
};
use super::types::{ChatMessageMetadata, MessageSource};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::llm::provider_context;
use crate::features::mcp::chat_tools::{ApprovalHooks, ApprovalRequest, ApprovalRequested};
use crate::features::mcp::service::list_mcp_servers;
use crate::features::workspaces::tools::send_target_label;
use crate::features::{Patch, QueryPairs, json_body, parse_uuid};

/// A turn can send nothing for minutes: a slow tool, an approval nobody has
/// answered yet, a model thinking without streaming its reasoning. Proxies
/// and clients close a stream that stays silent, so it pings well inside
/// their timeouts. Only the user's Stop ends a turn that hangs.
const HEARTBEAT: Duration = Duration::from_secs(25);

const PING: &str = r#"{"type":"ping"}"#;

/// Longest screen context a client may send, in UTF-16 units.
const MAX_CONTEXT_CHARS: usize = 8000;

/// Frames waiting for a slow client before the turn waits for it.
const FRAME_BUFFER: usize = 64;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", post(chat_route))
        .route("/providers", get(providers_route))
        .route("/config", get(get_config_route).put(put_config_route))
        .route(
            "/sessions",
            get(list_sessions_route).post(create_session_route),
        )
        .route("/sessions/{id}", delete(delete_session_route))
        .route("/sessions/{id}/messages", get(messages_route))
        .route("/approvals/{approval_id}", post(approval_route))
}

/// Chat-capable models by default: everything reaching this route is picking
/// a model to think with, and a catalogue can also hold speech models.
/// `?capability=` asks for another kind.
async fn providers_route(State(state): State<AppState>, query: QueryPairs) -> ApiResult<Response> {
    let capability = match query.get("capability") {
        None => ModelCapability::Chat,
        Some(raw) => ModelCapability::parse(raw)
            .ok_or_else(|| ApiError::bad_request(format!("unknown capability: {raw}")))?,
    };
    let ctx = provider_context(&state.secrets, &state.settings).await?;
    Ok(Json(available_providers(&ctx, Some(capability))).into_response())
}

async fn get_config_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    state.db.pool()?;
    Ok(Json(
        json!({ "config": get_chat_config(&state.settings).await? }),
    ))
}

/// The ceilings guard against a mistyped figure, not the right budget: a
/// turn that runs out of steps has paid for its calls and returns no reply,
/// so the useful values are far from either bound.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigBody {
    max_steps: u32,
    /// Required, but `null` leaves the provider's own limit.
    #[serde(default)]
    max_output_tokens: Patch<u32>,
    /// Optional, so a client that predates it leaves the stored value alone.
    tool_result_chars: Option<u32>,
    compact_at_tokens: u64,
}

fn in_range<T: PartialOrd + std::fmt::Display>(
    field: &str,
    value: T,
    min: T,
    max: T,
) -> ApiResult<T> {
    if value < min || value > max {
        return Err(ApiError::bad_request(format!(
            "{field} must be between {min} and {max}"
        )));
    }
    Ok(value)
}

async fn put_config_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<Value>> {
    state.db.pool()?;
    let body: ConfigBody = json_body(&body)?;
    let max_output_tokens = match body.max_output_tokens {
        Patch::Absent => return Err(ApiError::bad_request("maxOutputTokens is required")),
        Patch::Null => None,
        Patch::Value(tokens) => Some(in_range(
            "maxOutputTokens",
            tokens,
            256,
            MAX_OUTPUT_TOKENS_CEILING,
        )?),
    };
    let tool_result_chars = match body.tool_result_chars {
        Some(chars) => in_range("toolResultChars", chars, 100, MAX_TOOL_RESULT_CHARS_CEILING)?,
        None => get_chat_config(&state.settings).await?.tool_result_chars,
    };
    let input = ChatConfig {
        max_steps: in_range("maxSteps", body.max_steps, 1, MAX_STEPS_CEILING)?,
        max_output_tokens,
        tool_result_chars,
        compact_at_tokens: in_range(
            "compactAtTokens",
            body.compact_at_tokens,
            MIN_COMPACT_AT_TOKENS,
            MAX_COMPACT_AT_TOKENS,
        )?,
    };
    let saved = save_chat_config(&state.settings, input).await?;
    Ok(Json(json!({ "config": saved })))
}

async fn list_sessions_route(State(state): State<AppState>) -> ApiResult<Json<Vec<ChatSession>>> {
    Ok(Json(list_sessions(state.db.pool()?).await?))
}

#[derive(Deserialize, Default)]
struct CreateSessionBody {
    title: Option<String>,
}

async fn create_session_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<ChatSession>)> {
    let db = state.db.pool()?;
    // A missing or unreadable body is a session with no title.
    let body: CreateSessionBody = serde_json::from_slice::<Value>(&body).map_or_else(
        |_| Ok(CreateSessionBody::default()),
        |v| serde_json::from_value(v).map_err(|e| ApiError::bad_request(e.to_string())),
    )?;
    let session = create_session(db, body.title.as_deref(), false).await?;
    Ok((StatusCode::CREATED, Json(session)))
}

/// The user's own action: no agent tool deletes a chat.
async fn delete_session_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let db = state.db.pool()?;
    let id = parse_uuid(&id).ok_or_else(|| ApiError::bad_request("invalid session id"))?;
    match delete_session(db, &state.running_turns, id).await? {
        DeleteOutcome::Deleted => {
            state.mounted_tools.unmount_all(&id.to_string());
            Ok(StatusCode::NO_CONTENT)
        }
        DeleteOutcome::NotFound => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "This chat was already deleted.",
        )),
        DeleteOutcome::Running => Err(ApiError::new(
            StatusCode::CONFLICT,
            "A reply is still running in this chat. Stop it or let it finish, then delete the chat.",
        )),
        DeleteOutcome::HeadsDown => Err(ApiError::new(
            StatusCode::CONFLICT,
            "This chat belongs to a heads-down pass, so it can't be deleted.",
        )),
    }
}

/// Compaction summaries are `system` rows meant for the model, not the thread.
async fn messages_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<ChatMessage>>> {
    let db = state.db.pool()?;
    let id = parse_uuid(&id).ok_or_else(|| ApiError::bad_request("invalid session id"))?;
    let mut messages = get_messages(db, id).await?;
    messages.retain(|m| m.role != Role::System);
    Ok(Json(messages))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatBody {
    session_id: String,
    message: String,
    provider: String,
    model: String,
    context: Option<String>,
    /// Only `voice` can be named: a turn the user spoke rather than typed,
    /// which puts the destructive tools behind a confirmation. Absent is the
    /// composer, where the user read what they sent.
    source: Option<String>,
    /// Ask the provider for the model's reasoning. Off by default, since it
    /// costs tokens and time on the providers that support it.
    reasoning: Option<bool>,
    effort: Option<ReasoningEffort>,
    /// A user message to restart from: it and everything after it are
    /// dropped before `message` runs, which is how an edit is sent.
    rewind_to: Option<String>,
}

struct ChatRequest {
    session_id: uuid::Uuid,
    message: String,
    provider: String,
    model: String,
    context: Option<String>,
    voice: bool,
    reasoning: bool,
    effort: Option<ReasoningEffort>,
    rewind_to: Option<uuid::Uuid>,
}

fn validate(body: ChatBody) -> ApiResult<ChatRequest> {
    let session_id = parse_uuid(&body.session_id)
        .ok_or_else(|| ApiError::bad_request("sessionId must be a UUID"))?;
    for (field, value) in [
        ("message", &body.message),
        ("provider", &body.provider),
        ("model", &body.model),
    ] {
        if value.is_empty() {
            return Err(ApiError::bad_request(format!("{field} is required")));
        }
    }
    if body
        .context
        .as_deref()
        .is_some_and(|c| c.encode_utf16().count() > MAX_CONTEXT_CHARS)
    {
        return Err(ApiError::bad_request(format!(
            "context must be at most {MAX_CONTEXT_CHARS} characters"
        )));
    }
    let voice = match body.source.as_deref() {
        None => false,
        Some("voice") => true,
        Some(_) => return Err(ApiError::bad_request("source must be \"voice\"")),
    };
    let rewind_to = match body.rewind_to.as_deref() {
        None => None,
        Some(raw) => {
            Some(parse_uuid(raw).ok_or_else(|| ApiError::bad_request("rewindTo must be a UUID"))?)
        }
    };
    Ok(ChatRequest {
        session_id,
        message: body.message,
        provider: body.provider,
        model: body.model,
        context: body.context,
        voice,
        reasoning: body.reasoning.unwrap_or(false),
        effort: body.effort,
        rewind_to,
    })
}

/// MCP server id to display name, so a call can name its server. A
/// settings file that can't be read names each server by its id instead,
/// rather than failing the turn.
async fn server_names(state: &AppState) -> HashMap<String, String> {
    match list_mcp_servers(state).await {
        Ok(servers) => servers.into_iter().map(|s| (s.id, s.name)).collect(),
        Err(error) => {
            tracing::warn!("[chat] couldn't read the MCP servers: {error}");
            HashMap::new()
        }
    }
}

/// An approval request as the chat UI reads it. An MCP tool's id is
/// `mcp:<server>:<tool>`; a built-in's is its bare name.
/// `workspace` is the one a send is addressed to, from `send_target_label`.
fn approval_frame(
    request: &ApprovalRequest,
    names: &HashMap<String, String>,
    workspace: Option<String>,
) -> Value {
    let (name, server) = match request.id.split_once(':') {
        None => (request.id.clone(), String::new()),
        Some((_, rest)) => {
            let (server_id, tool) = rest.split_once(':').unwrap_or((rest, ""));
            let server = names
                .get(server_id)
                .cloned()
                .unwrap_or_else(|| server_id.to_string());
            (tool.to_string(), server)
        }
    };
    let mut frame = json!({
        "type": "tool_approval_request",
        "id": request.approval_id,
        // So the client can offer "always allow" without rebuilding the id.
        "toolId": request.id,
        "name": name,
        "server": server,
        "args": request.args,
    });
    if let Some(hash) = &request.content_hash {
        frame["contentHash"] = json!(hash);
    }
    if let Some(reason) = &request.reason {
        frame["reason"] = json!(reason);
    }
    if let Some(review) = &request.decision_review {
        frame["decisionReview"] = json!(review);
    }
    if let Some(workspace) = workspace {
        frame["workspace"] = json!(workspace);
    }
    frame
}

/// A turn's event as the chat UI reads it. `done` leaves out the text, which
/// the deltas already carried.
fn event_frame(event: &AgentEvent) -> Value {
    match event {
        AgentEvent::Error {
            message, detail, ..
        } => {
            let mut frame = json!({ "type": "error", "message": message });
            if let Some(detail) = detail {
                frame["detail"] = json!(detail);
            }
            frame
        }
        AgentEvent::Done {
            finish_reason,
            steps,
            ..
        } => {
            let mut frame = json!({ "type": "done" });
            if let Some(reason) = finish_reason {
                frame["finishReason"] = json!(reason);
            }
            if let Some(steps) = steps {
                frame["steps"] = json!(steps);
            }
            frame
        }
        other => serde_json::to_value(other).unwrap_or_else(|_| json!({ "type": "ping" })),
    }
}

async fn chat_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    state.db.pool()?;
    let request = validate(json_body(&body)?)?;

    let ctx = provider_context(&state.secrets, &state.settings).await?;
    let model = resolve_model(&ctx, &request.provider, &request.model, request.effort).map_err(
        |error| {
            tracing::error!("[chat] model resolution failed: {}", describe_error(&error));
            ApiError::bad_request(client_error(&error)).with_detail(error_detail(&error))
        },
    )?;
    let mut user_metadata = request.voice.then(|| ChatMessageMetadata {
        source: Some(MessageSource::Voice),
        ..ChatMessageMetadata::default()
    });
    // After the model resolves, so a request that can't run leaves the
    // history alone.
    if let Some(message_id) = request.rewind_to {
        let db = state.db.pool()?;
        // Read here rather than asked of the client, which could send it as typed.
        let history = get_messages(db, request.session_id).await?;
        let kept = history
            .iter()
            .find(|m| m.id == message_id)
            .and_then(not_users_own);
        if kept.is_some() {
            user_metadata = kept;
        }
        if !rewind_to_message(db, request.session_id, message_id).await? {
            return Err(ApiError::new(
                StatusCode::NOT_FOUND,
                "rewindTo is not a user message in this session",
            ));
        }
    }
    let names = server_names(&state).await;
    let budget = get_chat_budget(&state.settings, &ctx, &request.provider, &request.model).await?;

    let (frames, rx) = mpsc::channel::<String>(FRAME_BUFFER);
    // This surface holds a live channel to the user, so it can ask for
    // approval; the answer comes back on POST /approvals/{id}.
    let approval = {
        let (state, frames, names) = (state.clone(), frames.clone(), names.clone());
        ApprovalHooks {
            on_request: Arc::new(move |request| {
                let (state, frames, names) = (state.clone(), frames.clone(), names.clone());
                async move {
                    let workspace = send_target_label(&state, &request.id, &request.args).await;
                    let frame = approval_frame(&request, &names, workspace).to_string();
                    let _ = frames.send(frame).await;
                    ApprovalRequested::default()
                }
                .boxed()
            }),
            denied_message: None,
        }
    };

    let session_id = request.session_id;
    let mut params = AgentTurnParams::new(state.clone(), model, session_id, request.message);
    params.model_ref = Some(ModelRef {
        provider: request.provider,
        model: request.model,
    });
    params.context = request.context;
    params.user_metadata = user_metadata;
    params.server_names = names;
    params.show_reasoning = request.reasoning;
    params.approval = Some(approval);
    params.budget = budget;
    params.provider_ctx = Some(Arc::new(ctx));

    tokio::spawn(drive_turn(params, frames, session_id));
    Ok(Sse::new(sse_frames(rx)).into_response())
}

/// Runs the turn and writes its events to the stream. A client that goes
/// away drops the turn, which stops it.
async fn drive_turn(params: AgentTurnParams, frames: mpsc::Sender<String>, session_id: uuid::Uuid) {
    let started = Instant::now();
    let mut last_event = ("start", Instant::now());
    let mut turn = run_agent_turn(params);
    loop {
        let event = tokio::select! {
            event = turn.next() => event,
            _ = frames.closed() => {
                // A Stop and a dropped connection look the same from here.
                // Logged either way, so a turn that failed with only a
                // browser "Load failed" leaves something to match.
                tracing::warn!(
                    "[chat] client closed the stream mid-turn (a Stop or a dropped connection) session={session_id} after={}s lastEvent={} {}s earlier",
                    started.elapsed().as_secs(),
                    last_event.0,
                    last_event.1.elapsed().as_secs(),
                );
                return;
            }
        };
        let Some(event) = event else { return };
        last_event = (event_name(&event), Instant::now());
        if frames.send(event_frame(&event).to_string()).await.is_err() {
            return;
        }
    }
}

fn event_name(event: &AgentEvent) -> &'static str {
    match event {
        AgentEvent::Delta { .. } => "delta",
        AgentEvent::Reasoning { .. } => "reasoning",
        AgentEvent::ToolCall { .. } => "tool_call",
        AgentEvent::ToolResult { .. } => "tool_result",
        AgentEvent::Attention { .. } => "attention",
        AgentEvent::Error { .. } => "error",
        AgentEvent::Done { .. } => "done",
    }
}

/// The turn's frames, with a ping whenever it has been quiet for a while.
fn sse_frames(
    rx: mpsc::Receiver<String>,
) -> impl futures_util::Stream<Item = Result<Event, Infallible>> {
    futures_util::stream::unfold(rx, |mut rx| async move {
        let data = match tokio::time::timeout(HEARTBEAT, rx.recv()).await {
            Ok(Some(frame)) => frame,
            Ok(None) => return None,
            Err(_) => PING.to_string(),
        };
        Some((Ok(Event::default().data(data)), rx))
    })
}

#[derive(Deserialize)]
struct ApprovalBody {
    approved: bool,
}

/// The user's answer to a pending call. The turn's tool waits until this
/// resolves it. `delivered` is false when the call had stopped waiting.
async fn approval_route(
    State(state): State<AppState>,
    Path(approval_id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let body: ApprovalBody = json_body(&body)?;
    let delivered = state.tool_approvals.resolve(&approval_id, body.approved);
    Ok(Json(json!({ "delivered": delivered })))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::features::chat::types::ToolActivityStatus;
    use crate::features::mcp::chat_tools::ToolReviewOutcome;

    fn request(id: &str, reason: Option<&str>) -> ApprovalRequest {
        ApprovalRequest {
            approval_id: "c1".into(),
            id: id.into(),
            args: json!({ "q": 1 }),
            reason: reason.map(str::to_string),
            description: None,
            content_hash: id.starts_with("mcp:").then(|| "h1".to_string()),
            messages: Arc::new(Vec::new()),
            decision_review: None,
        }
    }

    #[test]
    fn names_an_mcp_tool_and_its_server_in_an_approval_request() {
        let names = HashMap::from([("srv".to_string(), "Notion".to_string())]);
        assert_eq!(
            approval_frame(
                &request("mcp:srv:search:pages", Some("asked")),
                &names,
                None
            ),
            json!({
                "type": "tool_approval_request",
                "id": "c1",
                "toolId": "mcp:srv:search:pages",
                "name": "search:pages",
                "server": "Notion",
                "args": { "q": 1 },
                "contentHash": "h1",
                "reason": "asked",
            })
        );
    }

    #[test]
    fn carries_the_decision_models_verdict() {
        let mut asked = request("delete_task", None);
        assert!(
            approval_frame(&asked, &HashMap::new(), None)
                .get("decisionReview")
                .is_none()
        );
        asked.decision_review = Some(ToolReviewOutcome::failed());
        assert_eq!(
            approval_frame(&asked, &HashMap::new(), None)["decisionReview"],
            json!({ "decision": "no-answer", "reason": "the review failed" })
        );
    }

    #[test]
    fn leaves_the_server_empty_for_a_built_in() {
        let frame = approval_frame(&request("delete_task", None), &HashMap::new(), None);
        assert_eq!(frame["name"], "delete_task");
        assert_eq!(frame["server"], "");
        assert!(frame.get("reason").is_none());
    }

    #[test]
    fn sends_events_as_the_chat_ui_reads_them() {
        let error = AgentEvent::Error {
            message: "boom".into(),
            detail: None,
            transient: true,
            saved: false,
            model_stopped: false,
        };
        assert_eq!(
            event_frame(&error),
            json!({ "type": "error", "message": "boom" })
        );
        let done = AgentEvent::Done {
            text: "the reply".into(),
            finish_reason: Some("stop".into()),
            steps: Some(2),
        };
        assert_eq!(
            event_frame(&done),
            json!({ "type": "done", "finishReason": "stop", "steps": 2 })
        );
        let result = AgentEvent::ToolResult {
            id: "c1".into(),
            status: ToolActivityStatus::Denied,
            result: Some("no".into()),
            duration_ms: Some(4),
        };
        assert_eq!(
            event_frame(&result),
            json!({ "type": "tool_result", "id": "c1", "status": "denied", "result": "no", "durationMs": 4 })
        );
    }
}
