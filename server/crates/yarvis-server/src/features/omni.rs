//! The Omni view (`sidecar/src/omni/`): UI generation, and the named layouts
//! the user saves to `omni_layouts`.
//!
//! The server owns the system prompt, so every client gets the same one and
//! none can replace it. Clients send the conversation and the provider/model,
//! and the response streams the model's raw output: conversational text
//! interleaved with json-render JSONL spec patches, which the client splits and
//! compiles into a live spec.

use std::convert::Infallible;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{StreamExt, future};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::effort::ReasoningEffort;
use yarvis_llm::error::{client_error, describe_error};
use yarvis_llm::generate::{GenerateOptions, StreamEvent, stream_text};
use yarvis_llm::registry::resolve_model;
use yarvis_llm::types::Message;

use super::{is_uuid, json_body, llm};
use crate::AppState;
use crate::error::{ApiError, ApiResult};

/// The component catalog's prompt. `src/omni/catalog.ts` in the web UI is the
/// source (the UI types its renderers against it); `prompt.test.ts` beside it
/// fails when this copy falls behind.
const SYSTEM_PROMPT: &str = include_str!("omni_prompt.md");

const MAX_MESSAGE_CHARS: usize = 32 * 1024;
const MAX_MESSAGES: usize = 200;
const MAX_NAME_CHARS: usize = 120;
/// A rendered layout is small; cap output so a runaway generation can't spend
/// unbounded tokens.
const MAX_OUTPUT_TOKENS: u32 = 8000;
/// Room for the longest conversation the limits above allow, even with every
/// BMP character JSON-escaped to six bytes. axum's default is 2 MiB.
const MAX_BODY_BYTES: usize = 40 * 1024 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/generate", post(generate))
        .route("/layouts", get(list_route).post(save_route))
        .route("/layouts/{id}", get(get_route).delete(delete_route))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    User,
    Assistant,
}

#[derive(Deserialize)]
struct ChatMessage {
    role: Role,
    content: String,
}

/// Strict, so a client that sends `system` gets a 400 instead of having its
/// prompt silently ignored.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerateBody {
    messages: Vec<ChatMessage>,
    provider: String,
    model: String,
    /// May be left out, but not sent as `null`.
    #[serde(default, deserialize_with = "reject_null")]
    effort: Option<ReasoningEffort>,
}

fn reject_null<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ReasoningEffort>, D::Error> {
    ReasoningEffort::deserialize(d).map(Some)
}

impl GenerateBody {
    fn check(&self) -> Result<(), String> {
        if self.messages.is_empty() || self.messages.len() > MAX_MESSAGES {
            return Err(format!("messages must hold 1 to {MAX_MESSAGES} entries"));
        }
        // The byte length bounds the character count, so most skip counting.
        if self.messages.iter().any(|m| {
            m.content.len() > MAX_MESSAGE_CHARS && m.content.chars().count() > MAX_MESSAGE_CHARS
        }) {
            return Err(format!(
                "a message is longer than {MAX_MESSAGE_CHARS} characters"
            ));
        }
        // A trailing assistant turn would be a prefill the model continues,
        // and some providers reject one outright.
        if !matches!(self.messages.last().map(|m| &m.role), Some(Role::User)) {
            return Err("the last message must be from the user".into());
        }
        if self.provider.is_empty() || self.model.is_empty() {
            return Err("provider and model are required".into());
        }
        Ok(())
    }
}

/// One server-sent event of a generation.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Chunk {
    Delta { text: String },
    Error { message: String },
    Done,
}

async fn generate(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let body: GenerateBody = json_body(&body)?;
    body.check().map_err(ApiError::bad_request)?;

    let context = llm::provider_context(&state.secrets, &state.settings).await?;
    let model =
        resolve_model(&context, &body.provider, &body.model, body.effort).map_err(|error| {
            tracing::error!("[omni] model resolution failed: {}", describe_error(&error));
            ApiError::bad_request(client_error(&error))
        })?;

    let mut options = GenerateOptions::new(model);
    options.system = Some(SYSTEM_PROMPT.to_string());
    options.messages = body
        .messages
        .into_iter()
        .map(|m| match m.role {
            Role::User => Message::user(m.content),
            Role::Assistant => Message::assistant_text(m.content),
        })
        .collect();
    options.max_output_tokens = Some(MAX_OUTPUT_TOKENS);

    // Dropping the stream, as a client that disconnects does, cancels the
    // provider call.
    let events = stream_text(options).filter_map(|event| {
        let chunk = match event {
            StreamEvent::TextDelta(text) if !text.is_empty() => Some(Chunk::Delta { text }),
            StreamEvent::Error(error) => {
                tracing::error!("[omni] model error: {}", describe_error(&error));
                Some(Chunk::Error {
                    message: client_error(&error),
                })
            }
            StreamEvent::Finish(_) => Some(Chunk::Done),
            _ => None,
        };
        future::ready(chunk.map(|chunk| {
            let data = serde_json::to_string(&chunk).expect("a chunk serializes");
            Ok::<_, Infallible>(Event::default().data(data))
        }))
    });
    Ok(Sse::new(events).into_response())
}

/// A saved layout: a json-render spec the user built and wants to reload.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct OmniLayout {
    pub id: Uuid,
    pub name: String,
    pub spec: Value,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A layout without its spec, which can be large, for the list.
#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct LayoutSummary {
    pub id: Uuid,
    pub name: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// Every layout, most recently saved first.
pub async fn list_layout_summaries(pool: &PgPool) -> sqlx::Result<Vec<LayoutSummary>> {
    sqlx::query_as(
        "SELECT id, name, created_at, updated_at FROM omni_layouts ORDER BY updated_at DESC",
    )
    .fetch_all(pool)
    .await
}

pub async fn get_layout(pool: &PgPool, id: Uuid) -> sqlx::Result<Option<OmniLayout>> {
    sqlx::query_as("SELECT id, name, spec, created_at, updated_at FROM omni_layouts WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// Upserts by name, so saving an existing name overwrites it rather than
/// piling up duplicates.
pub async fn save_layout(pool: &PgPool, name: &str, spec: &Value) -> sqlx::Result<OmniLayout> {
    let updated = sqlx::query_as(
        "UPDATE omni_layouts SET spec = $2, updated_at = now() \
         WHERE id = (SELECT id FROM omni_layouts WHERE name = $1 LIMIT 1) \
         RETURNING id, name, spec, created_at, updated_at",
    )
    .bind(name)
    .bind(spec)
    .fetch_optional(pool)
    .await?;
    if let Some(layout) = updated {
        return Ok(layout);
    }
    sqlx::query_as(
        "INSERT INTO omni_layouts (name, spec) VALUES ($1, $2) \
         RETURNING id, name, spec, created_at, updated_at",
    )
    .bind(name)
    .bind(spec)
    .fetch_one(pool)
    .await
}

pub async fn delete_layout(pool: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let deleted = sqlx::query("DELETE FROM omni_layouts WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(deleted.rows_affected() > 0)
}

#[derive(Deserialize)]
struct SaveBody {
    name: String,
    /// Kept whole: the keys beyond `root` and `elements` are saved too.
    spec: Map<String, Value>,
}

fn save_input(body: &Bytes) -> ApiResult<(String, Value)> {
    let SaveBody { name, spec } = json_body(body)?;
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::bad_request(format!(
            "name must be 1 to {MAX_NAME_CHARS} characters"
        )));
    }
    let has_root = spec
        .get("root")
        .and_then(Value::as_str)
        .is_some_and(|root| !root.is_empty());
    if !has_root || !spec.get("elements").is_some_and(Value::is_object) {
        return Err(ApiError::bad_request(
            "spec needs a root id and an elements object",
        ));
    }
    Ok((name, Value::Object(spec)))
}

/// An id in the path, held to the RFC's version and variant digits as zod's
/// `uuid()` was. The all-zero and all-`f` ids pass too.
fn layout_id(id: &str) -> ApiResult<Uuid> {
    let rfc = is_uuid(id)
        && matches!(id.as_bytes()[14], b'1'..=b'8')
        && matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b' | b'A' | b'B');
    let special = id == "00000000-0000-0000-0000-000000000000"
        || id == "ffffffff-ffff-ffff-ffff-ffffffffffff";
    Uuid::parse_str(id)
        .ok()
        .filter(|_| rfc || special)
        .ok_or_else(|| ApiError::bad_request("invalid id"))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Json<Vec<LayoutSummary>>> {
    Ok(Json(list_layout_summaries(state.db.pool()?).await?))
}

async fn save_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<OmniLayout>)> {
    let pool = state.db.pool()?;
    let (name, spec) = save_input(&body)?;
    let layout = save_layout(pool, &name, &spec).await?;
    Ok((StatusCode::CREATED, Json(layout)))
}

async fn get_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<OmniLayout>> {
    let pool = state.db.pool()?;
    let layout = get_layout(pool, layout_id(&id)?).await?;
    layout.map(Json).ok_or_else(ApiError::not_found)
}

async fn delete_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let pool = state.db.pool()?;
    if !delete_layout(pool, layout_id(&id)?).await? {
        return Err(ApiError::not_found());
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}
