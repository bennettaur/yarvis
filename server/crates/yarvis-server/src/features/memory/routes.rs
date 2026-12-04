//! The memory and knowledge routes, under `/api/memory`.

use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use yarvis_llm::effort::ReasoningEffort;
use yarvis_llm::error::{LlmError, client_error, timeout_error};
use yarvis_llm::generate::{GenerateOptions, generate_text};
use yarvis_llm::registry::resolve_model;
use yarvis_llm::types::Message;
use yarvis_llm::url_safety::{OutboundUrlOptions, validate_outbound_url};

use super::debug::{DebugScope, memory_debug};
use super::embedder::{EMBEDDINGS_URL_OPTIONS, choose_embedder, choose_embedder_and_config};
use super::embeddings_config::{
    EmbeddingsConfig, delete_embeddings_config, upsert_embeddings_config,
};
use super::ingest::{fetch_url_text, ingest_document};
use super::recap::{
    RecapRange, assemble_recap_context, date_range, recap_material, recap_system_prompt,
};
use super::store::{
    MemoryListOptions, MemoryRecord, MemorySearchOptions, MemoryStore, MemoryWrite,
};
use super::{EMBED_DIM, MemoryError, MemoryKind};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::fencing::new_nonce;
use crate::features::llm::provider_context;
use crate::features::tasks::tasks_completed_between;
use crate::features::{Patch, QueryPairs, is_uuid, json_body};

/// Caps the recap's model call, so a hung provider can't hold the request.
const RECAP_TIMEOUT: Duration = Duration::from_secs(30);

/// The most results one search returns.
const MAX_SEARCH_LIMIT: i64 = 100;

/// Rows re-embedded per embedding call.
const REEMBED_BATCH: i64 = 64;

pub fn router(state: &AppState) -> Router<AppState> {
    Router::new()
        .route("/", get(list_route).post(add_route))
        .route("/search", get(search_route))
        .route("/notes", post(add_note_route))
        .route("/ingest", post(ingest_route))
        .route("/recap", post(recap_route))
        .route(
            "/embeddings/config",
            get(get_config_route)
                .put(put_config_route)
                .delete(delete_config_route),
        )
        .route("/reembed", post(reembed_route))
        .route("/{id}", delete(delete_route))
        // Every memory route answered 503 without a database, the embeddings
        // config ones included.
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            require_database,
        ))
}

async fn require_database(State(state): State<AppState>, request: Request, next: Next) -> Response {
    match state.db.pool() {
        Ok(_) => next.run(request).await,
        Err(e) => ApiError::from(e).into_response(),
    }
}

fn store(state: &AppState) -> ApiResult<MemoryStore> {
    Ok(MemoryStore::new(state.db.pool()?.clone()))
}

/// JavaScript's `Number(text)` for a query parameter: blank is 0, and hex,
/// octal, binary and `Infinity` parse as they do there.
fn js_number(text: &str) -> f64 {
    let t = text.trim_matches(super::is_js_space);
    if t.is_empty() {
        return 0.0;
    }
    let radix = |prefix: [&str; 2], radix: u32| {
        prefix
            .iter()
            .find_map(|p| t.strip_prefix(p))
            .map(|digits| u64::from_str_radix(digits, radix).map_or(f64::NAN, |n| n as f64))
    };
    if let Some(n) = radix(["0x", "0X"], 16)
        .or_else(|| radix(["0o", "0O"], 8))
        .or_else(|| radix(["0b", "0B"], 2))
    {
        return n;
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    // Rust also reads "inf" and "nan", which JavaScript doesn't.
    if t.bytes()
        .any(|b| b.is_ascii_alphabetic() && !matches!(b, b'e' | b'E'))
    {
        return f64::NAN;
    }
    t.parse().unwrap_or(f64::NAN)
}

#[derive(Serialize)]
struct Page {
    items: Vec<MemoryRecord>,
    total: i64,
    limit: i64,
    offset: i64,
}

/// Browses memories newest first, a page at a time with a total. `?kind=` may
/// repeat; an unknown kind is refused rather than ignored, so a typo doesn't
/// silently read everything.
async fn list_route(State(state): State<AppState>, query: QueryPairs) -> ApiResult<Json<Page>> {
    let mut kinds = Vec::new();
    for raw in query.all("kind") {
        let kind = MemoryKind::parse(raw)
            .ok_or_else(|| ApiError::bad_request(format!("unknown kind: {raw}")))?;
        kinds.push(kind);
    }
    let raw_limit = js_number(query.get("limit").unwrap_or("100"));
    let limit = if raw_limit.fract() == 0.0 && raw_limit > 0.0 {
        raw_limit.min(500.0) as i64
    } else {
        100
    };
    let raw_offset = js_number(query.get("offset").unwrap_or("0"));
    let offset = if raw_offset.fract() == 0.0 && raw_offset >= 0.0 && raw_offset.is_finite() {
        raw_offset as i64
    } else {
        0
    };
    let options = MemoryListOptions {
        kinds,
        limit: Some(limit),
        offset: Some(offset),
        include_superseded: query.get("includeSuperseded") == Some("true"),
        ..MemoryListOptions::default()
    };
    let memory = store(&state)?;
    let (items, total) = tokio::join!(memory.list(&options), memory.count(&options));
    Ok(Json(Page {
        items: items?,
        total: total?,
        limit,
        offset,
    }))
}

async fn search_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<MemoryRecord>>> {
    let Some(q) = query.get("q").filter(|q| !q.is_empty()) else {
        return Err(ApiError::bad_request("missing q"));
    };
    let raw_limit = js_number(query.get("limit").unwrap_or("10"));
    // The sidecar passed any limit through to Postgres, which refused a
    // negative or fractional one with a 500.
    let limit = if raw_limit.is_finite() {
        raw_limit.clamp(0.0, MAX_SEARCH_LIMIT as f64) as i64
    } else {
        10
    };
    let embedder = choose_embedder(&state).await?;
    let results = store(&state)?
        .search(&embedder, q, limit, &MemorySearchOptions::default())
        .await?;
    Ok(Json(results))
}

#[derive(Deserialize)]
struct AddBody {
    content: String,
    #[serde(default)]
    kind: Patch<String>,
}

/// The route's schema: non-empty content, and a kind only from those a person
/// may write.
fn parse_add(body: &Bytes) -> ApiResult<(String, Option<MemoryKind>)> {
    let body: AddBody = json_body(body)?;
    if body.content.is_empty() {
        return Err(ApiError::bad_request("content must not be empty"));
    }
    let kind = match body.kind {
        Patch::Absent => None,
        Patch::Null => return Err(ApiError::bad_request("kind must be a string")),
        Patch::Value(raw) => Some(
            MemoryKind::parse(&raw)
                .filter(|k| MemoryKind::WRITABLE.contains(k))
                .ok_or_else(|| ApiError::bad_request(format!("kind can't be {raw}")))?,
        ),
    };
    Ok((body.content, kind))
}

async fn add_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let (content, kind) = parse_add(&body)?;
    add(&state, &content, kind.unwrap_or_default()).await
}

/// A note is a memory of kind `note`, whatever kind the body names.
async fn add_note_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let (content, _) = parse_add(&body)?;
    add(&state, &content, MemoryKind::Note).await
}

async fn add(state: &AppState, content: &str, kind: MemoryKind) -> ApiResult<Response> {
    let embedder = choose_embedder(state).await?;
    let write = MemoryWrite {
        kind: Some(kind),
        ..MemoryWrite::default()
    };
    let record = store(state)?.add(&embedder, content, write).await?;
    Ok((StatusCode::CREATED, Json(record)).into_response())
}

async fn delete_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    // A malformed id names no memory. The sidecar sent it to a uuid column,
    // which answered with a 500.
    let deleted = match is_uuid(&id)
        .then(|| uuid::Uuid::parse_str(&id).ok())
        .flatten()
    {
        Some(id) => store(&state)?.delete(id).await?,
        None => false,
    };
    Ok(Json(json!({ "deleted": deleted })))
}

#[derive(Deserialize)]
struct IngestBody {
    #[serde(default)]
    url: Patch<String>,
    #[serde(default)]
    text: Patch<String>,
    #[serde(default)]
    title: Patch<String>,
}

fn optional_string(field: Patch<String>, name: &str) -> ApiResult<Option<String>> {
    match field {
        Patch::Absent => Ok(None),
        Patch::Null => Err(ApiError::bad_request(format!("{name} must be a string"))),
        Patch::Value(v) => Ok(Some(v)),
    }
}

/// A 502 naming what went wrong, as the sidecar answered any ingest failure.
fn bad_gateway(message: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::BAD_GATEWAY, message)
}

async fn ingest_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let body: IngestBody = json_body(&body)?;
    let url = optional_string(body.url, "url")?;
    let text = optional_string(body.text, "text")?;
    let title = optional_string(body.title, "title")?;
    if url.as_deref().is_some_and(|u| url::Url::parse(u).is_err()) {
        return Err(ApiError::bad_request("url must be a URL"));
    }
    if text.as_deref() == Some("") {
        return Err(ApiError::bad_request("text must not be empty"));
    }
    if url.is_none() && text.is_none() {
        return Err(ApiError::bad_request("provide either url or text"));
    }

    let (text, source, title) = match url {
        Some(url) => {
            let fetched = fetch_url_text(&url, OutboundUrlOptions::default())
                .await
                .map_err(bad_gateway)?;
            let title = title.unwrap_or(fetched.title);
            (fetched.text, url, title)
        }
        None => {
            let source = title.clone().unwrap_or_else(|| "pasted text".into());
            // An untitled paste is stored with an empty title, as it was.
            (text.unwrap_or_default(), source, title.unwrap_or_default())
        }
    };
    let embedder = choose_embedder(&state).await?;
    // The provider's failure is named as the sidecar named it. A database
    // error is not, since its text can quote the statement.
    let result = ingest_document(&store(&state)?, &embedder, &text, &source, Some(&title))
        .await
        .map_err(|e| match e {
            MemoryError::Embed(_) => bad_gateway(e.to_string()),
            other => ApiError::from(other),
        })?;
    Ok((StatusCode::CREATED, Json(result)).into_response())
}

#[derive(Deserialize)]
struct RecapBody {
    range: RecapRange,
    #[serde(default)]
    provider: Patch<String>,
    #[serde(default)]
    model: Patch<String>,
    #[serde(default)]
    effort: Patch<ReasoningEffort>,
}

#[derive(Serialize)]
struct Recap {
    label: &'static str,
    recap: String,
    tasks: Vec<crate::features::tasks::Task>,
    notes: Vec<MemoryRecord>,
}

async fn recap_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<Recap>> {
    let body: RecapBody = json_body(&body)?;
    let provider = optional_string(body.provider, "provider")?;
    let model = optional_string(body.model, "model")?;
    if provider.as_deref() == Some("") || model.as_deref() == Some("") {
        return Err(ApiError::bad_request(
            "provider and model must not be empty",
        ));
    }
    let effort = match body.effort {
        Patch::Absent => None,
        Patch::Null => return Err(ApiError::bad_request("effort must be a string")),
        Patch::Value(effort) => Some(effort),
    };

    let window = date_range(body.range, Local::now());
    let memory = store(&state)?;
    let notes_options = MemoryListOptions {
        kinds: vec![MemoryKind::Note],
        since: Some(window.from),
        ..MemoryListOptions::default()
    };
    let (tasks, notes) = tokio::join!(
        tasks_completed_between(
            state.db.pool()?,
            yarvis_db::Timestamp(window.from),
            yarvis_db::Timestamp(window.to),
        ),
        memory.list(&notes_options),
    );
    let (tasks, notes) = (tasks?, notes?);
    let context = assemble_recap_context(&tasks, &notes);

    // Summarized with the chosen model when there is one; otherwise the raw
    // material, so a recap works fully offline.
    let recap = match (provider, model) {
        (Some(provider), Some(model)) => {
            match summarize(&state, &provider, &model, effort, window.label, &context).await {
                Ok(text) => text,
                Err(reason) => format!("(could not summarize: {reason})\n\n{context}"),
            }
        }
        _ => context,
    };
    Ok(Json(Recap {
        label: window.label,
        recap,
        tasks,
        notes,
    }))
}

/// The recap from the model, or why not. `client_error` keeps the message and
/// status but never the raw URL or response body.
async fn summarize(
    state: &AppState,
    provider: &str,
    model: &str,
    effort: Option<ReasoningEffort>,
    label: &str,
    context: &str,
) -> Result<String, String> {
    let ctx = provider_context(&state.secrets, &state.settings)
        .await
        .map_err(|e| {
            tracing::warn!("[memory] recap couldn't read the provider settings: {e}");
            "couldn't read the provider settings".to_string()
        })?;
    let attempt = async {
        let mut options = GenerateOptions::new(resolve_model(&ctx, provider, model, effort)?);
        let nonce = new_nonce();
        options.system = Some(recap_system_prompt(label, &nonce));
        options.messages = vec![Message::user(recap_material(context, &nonce))];
        options.max_retries = 2;
        tokio::time::timeout(RECAP_TIMEOUT, generate_text(options))
            .await
            .unwrap_or_else(|_| Err(timeout_error(None, RECAP_TIMEOUT)))
    };
    let result: Result<_, LlmError> = attempt.await;
    result.map(|r| r.text).map_err(|e| client_error(&e))
}

/// The structural config (no secrets) and whether stored memories match the
/// active embedder. The UI uses the health to warn and offer a re-embed after
/// a change of provider or dimension.
async fn get_config_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let (embedder, config) = choose_embedder_and_config(&state).await?;
    let health = store(&state)?.embedder_health(embedder.identity()).await?;
    memory_debug(DebugScope::Memory, || {
        let provider = config.as_ref().map_or_else(
            || "none (direct Gemini/hash)".to_string(),
            |c| format!("{}@{}", c.model, c.base_url),
        );
        let stored: i64 = health.stored.iter().map(|g| g.count).sum();
        format!(
            "config: provider={provider} | health: active={}/{} stored={stored} mismatched={} ok={}",
            health.active.kind, health.active.model, health.mismatched_count, health.ok
        )
    });
    Ok(Json(json!({ "config": config, "health": health })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigBody {
    base_url: String,
    model: String,
    #[serde(default)]
    api_kind: Patch<String>,
    dimensions: f64,
    #[serde(default)]
    header_names: Patch<Vec<String>>,
}

fn parse_config(body: &Bytes) -> ApiResult<EmbeddingsConfig> {
    let body: ConfigBody = json_body(body)?;
    // Refuses userinfo, schemes other than http(s) and private hosts.
    // Loopback stays allowed, for a local Ollama server.
    if let Err(e) = validate_outbound_url(&body.base_url, EMBEDDINGS_URL_OPTIONS) {
        return Err(ApiError::bad_request(format!("baseUrl: {e}")));
    }
    if body.model.is_empty() {
        return Err(ApiError::bad_request("model must not be empty"));
    }
    let api_kind = match body.api_kind {
        Patch::Absent => "openai".to_string(),
        Patch::Value(kind) if kind == "openai" => kind,
        _ => return Err(ApiError::bad_request("apiKind must be \"openai\"")),
    };
    if body.dimensions.fract() != 0.0 || body.dimensions <= 0.0 || !body.dimensions.is_finite() {
        return Err(ApiError::bad_request(
            "dimensions must be a positive integer",
        ));
    }
    let header_names = match body.header_names {
        Patch::Absent => Vec::new(),
        Patch::Null => return Err(ApiError::bad_request("headerNames must be an array")),
        Patch::Value(names) if names.iter().any(String::is_empty) => {
            return Err(ApiError::bad_request("header names must not be empty"));
        }
        Patch::Value(names) => names,
    };
    // The model's output must fit the memories column. Refused here, at save
    // time, rather than failing every later memory request.
    if body.dimensions != EMBED_DIM as f64 {
        return Err(ApiError::bad_request(format!(
            "dimensions must be {EMBED_DIM} to match the memories column; got {}",
            body.dimensions
        )));
    }
    Ok(EmbeddingsConfig {
        base_url: body.base_url,
        model: body.model,
        api_kind,
        dimensions: body.dimensions as i64,
        header_names,
        extra: Map::new(),
    })
}

async fn put_config_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<EmbeddingsConfig>> {
    let config = parse_config(&body)?;
    Ok(Json(
        upsert_embeddings_config(&state.settings, config).await?,
    ))
}

async fn delete_config_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let deleted = delete_embeddings_config(&state.settings).await?;
    Ok(Json(json!({ "deleted": deleted })))
}

/// Re-embeds every memory with the active embedder, after a switch of
/// provider. Secrets are read per request, so unlike the sidecar no restart is
/// needed first.
async fn reembed_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let embedder = choose_embedder(&state).await?;
    let count = store(&state)?.reembed_all(&embedder, REEMBED_BATCH).await?;
    Ok(Json(json!({ "reembedded": count })))
}
