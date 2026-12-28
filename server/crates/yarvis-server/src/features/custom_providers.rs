//! User-configured proxy providers: CRUD
//! over the `customProviders` section of `settings.json`, and the connection
//! and model tests Settings runs before a chat turn depends on one.
//!
//! Only the structure lives here. The API key and header values are in the
//! secrets blob (`crate::custom_providers`), read when a test needs them.
//!
//! A section that doesn't fit the row type (a row that isn't an object, a
//! field of the wrong type) answers 500, logged once, and is never saved
//! over: `with_section` writes nothing when it can't read what is there.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;
use yarvis_llm::catalog::ProviderModelRow;
use yarvis_llm::catalog::{ModelCapability, ModelInfo, catalog_for};
use yarvis_llm::complexity::ModelSelection;
use yarvis_llm::decision::{DecisionRequest, SystemOneDecision, decide};
use yarvis_llm::effort::ReasoningEffort;
use yarvis_llm::error::{
    ApiError as ProviderError, LlmError, client_error, describe_error, error_detail, timeout_error,
};
use yarvis_llm::generate::{GenerateOptions, generate_text};
use yarvis_llm::guarded::get_same_origin;
use yarvis_llm::http::default_http_client;
use yarvis_llm::registry::{
    CUSTOM_PROVIDER_PREFIX, CustomProvider, CustomProviderApiKind, CustomProviderSecrets,
    ProviderContext, ollama_url, resolve_model,
};
use yarvis_llm::system_one::NoulQuestion;
use yarvis_llm::types::Message;
use yarvis_llm::url_safety::{OutboundUrlOptions, validate_outbound_url};

use super::voice::providers::{custom_speech, serves_speech};
use super::voice::speech::{SpeechError, TranscribeInput};
use super::{Patch, json_body, secrets_root};
use crate::AppState;
use crate::custom_providers::{provider_secrets, validate_header_name};
use crate::error::{ApiError, ApiResult};
use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const SETTINGS_KEY: &str = "customProviders";

/// A provider as the routes return it. `api_kind` stays a string, since a
/// hand-edited or newer row may name a kind this build doesn't know.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProviderRow {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_kind: String,
    pub models: Vec<ModelInfo>,
    pub header_names: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A row as it sits in `settings.json`. A provider saved before models
/// carried tags stores bare ids, and the file can be edited by hand, so
/// `models` is kept as stored and checked as it is read. Writing a row back
/// untouched keeps whatever it held.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredRow {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    api_kind: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    models: Value,
    #[serde(default)]
    header_names: Vec<String>,
    #[serde(default)]
    created_at: String,
    #[serde(default)]
    updated_at: String,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

type Section = BTreeMap<String, StoredRow>;

impl StoredRow {
    fn into_row(self) -> CustomProviderRow {
        CustomProviderRow {
            models: tagged_models(&self.models),
            id: self.id,
            name: self.name,
            base_url: self.base_url,
            api_kind: self.api_kind,
            header_names: self.header_names,
            created_at: self.created_at,
            updated_at: self.updated_at,
            extra: self.extra,
        }
    }
}

impl From<&CustomProviderRow> for StoredRow {
    fn from(row: &CustomProviderRow) -> Self {
        Self {
            id: row.id.clone(),
            name: row.name.clone(),
            base_url: row.base_url.clone(),
            api_kind: row.api_kind.clone(),
            // The normalized list, so an update rewrites a row's models even
            // when the patch left them alone.
            models: models_value(&row.models),
            header_names: row.header_names.clone(),
            created_at: row.created_at.clone(),
            updated_at: row.updated_at.clone(),
            extra: row.extra.clone(),
        }
    }
}

fn models_value(models: &[ModelInfo]) -> Value {
    serde_json::to_value(models).expect("a model list serializes")
}

/// Bare ids were all entered as chat models, since that is all the form
/// asked for, so they read back as `chat`. A tag this build doesn't know is
/// dropped, and an entry with no usable id is skipped rather than failing
/// every read of the section.
fn tagged_models(stored: &Value) -> Vec<ModelInfo> {
    let Some(entries) = stored.as_array() else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| match entry {
            Value::String(id) if !id.is_empty() => Some(ModelInfo {
                id: id.clone(),
                capabilities: vec![ModelCapability::Chat],
                compact_at_tokens: None,
            }),
            Value::Object(fields) => {
                let id = fields.get("id")?.as_str().filter(|id| !id.is_empty())?;
                let capabilities = fields
                    .get("capabilities")
                    .and_then(Value::as_array)
                    .map(|tags| {
                        tags.iter()
                            .filter_map(Value::as_str)
                            .filter_map(ModelCapability::parse)
                            .collect()
                    })
                    .unwrap_or_default();
                Some(ModelInfo {
                    id: id.to_string(),
                    capabilities,
                    compact_at_tokens: None,
                })
            }
            _ => None,
        })
        .collect()
}

/// JavaScript's `<` on strings, which compares UTF-16 code units.
fn js_string_order(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// What `new Date().toISOString()` gives.
fn now_iso() -> String {
    yarvis_db::Timestamp::now().to_js_string()
}

fn new_id() -> String {
    uuid::Builder::from_random_bytes(rand::random())
        .into_uuid()
        .to_string()
}

#[derive(Debug, Clone)]
pub struct CustomProviderInput {
    pub name: String,
    pub base_url: String,
    pub api_kind: CustomProviderApiKind,
    pub models: Vec<ModelInfo>,
    pub header_names: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CustomProviderUpdate {
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub api_kind: Option<CustomProviderApiKind>,
    pub models: Option<Vec<ModelInfo>>,
    pub header_names: Option<Vec<String>>,
}

pub async fn list_custom_providers(
    settings: &SettingsStore,
) -> Result<Vec<CustomProviderRow>, SectionError> {
    let section = settings
        .read_section_async::<Section>(SETTINGS_KEY)
        .await?
        .unwrap_or_default();
    let mut rows: Vec<CustomProviderRow> = section.into_values().map(StoredRow::into_row).collect();
    rows.sort_by(|a, b| js_string_order(&a.name, &b.name));
    Ok(rows)
}

pub async fn get_custom_provider(
    settings: &SettingsStore,
    id: &str,
) -> Result<Option<CustomProviderRow>, SectionError> {
    let section = settings.read_section_async::<Section>(SETTINGS_KEY).await?;
    Ok(section
        .and_then(|mut s| s.remove(id))
        .map(StoredRow::into_row))
}

pub async fn create_custom_provider(
    settings: &SettingsStore,
    input: CustomProviderInput,
) -> Result<CustomProviderRow, SectionError> {
    settings
        .with_section_async(SETTINGS_KEY, move |current: Option<Section>| {
            let now = now_iso();
            let row = CustomProviderRow {
                id: new_id(),
                name: input.name,
                base_url: input.base_url,
                api_kind: input.api_kind.as_str().to_string(),
                models: input.models,
                header_names: input.header_names,
                created_at: now.clone(),
                updated_at: now,
                extra: Map::new(),
            };
            let mut section = current.unwrap_or_default();
            section.insert(row.id.clone(), StoredRow::from(&row));
            (SectionUpdate::Save(section), row)
        })
        .await
}

pub async fn update_custom_provider(
    settings: &SettingsStore,
    id: &str,
    patch: CustomProviderUpdate,
) -> Result<Option<CustomProviderRow>, SectionError> {
    let id = id.to_string();
    settings
        .with_section_async(SETTINGS_KEY, move |current: Option<Section>| {
            let mut section = current.unwrap_or_default();
            let Some(existing) = section.remove(&id) else {
                return (SectionUpdate::Keep, None);
            };
            let mut row = existing.into_row();
            if let Some(name) = patch.name {
                row.name = name;
            }
            if let Some(base_url) = patch.base_url {
                row.base_url = base_url;
            }
            if let Some(kind) = patch.api_kind {
                row.api_kind = kind.as_str().to_string();
            }
            if let Some(models) = patch.models {
                row.models = models;
            }
            if let Some(header_names) = patch.header_names {
                row.header_names = header_names;
            }
            row.updated_at = now_iso();
            section.insert(id, StoredRow::from(&row));
            (SectionUpdate::Save(section), Some(row))
        })
        .await
}

pub async fn delete_custom_provider(
    settings: &SettingsStore,
    id: &str,
) -> Result<bool, SectionError> {
    let id = id.to_string();
    settings
        .with_section_async(SETTINGS_KEY, move |current: Option<Section>| {
            let mut section = current.unwrap_or_default();
            if section.remove(&id).is_none() {
                return (SectionUpdate::Keep, false);
            }
            (SectionUpdate::Save(section), true)
        })
        .await
}

const MAX_BASE_URL_LEN: usize = 2048;
const MAX_MODEL_ID_LEN: usize = 256;

/// JavaScript's `\s` and `String.prototype.trim` set: Unicode `White_Space`
/// without U+0085, plus the byte order mark.
fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

/// No whitespace or control characters, which no model id has and which
/// would split a log line. Returns the id trimmed, as zod's `.trim()` did.
fn parse_model_id(raw: &str) -> Result<String, ApiError> {
    let id = raw.trim_matches(is_js_space);
    let len = id.chars().count();
    if len == 0 || len > MAX_MODEL_ID_LEN {
        return Err(ApiError::bad_request(format!(
            "model id must be 1 to {MAX_MODEL_ID_LEN} characters"
        )));
    }
    if id.chars().any(|c| is_js_space(c) || c < ' ') {
        return Err(ApiError::bad_request(
            "model id must not contain spaces or control characters",
        ));
    }
    Ok(id.to_string())
}

/// A model as a request names it: a bare id, read as a chat model the same
/// way a saved one is, or an id with its capability tags.
#[derive(Deserialize)]
#[serde(untagged)]
enum ModelEntry {
    Bare(String),
    Tagged {
        id: String,
        capabilities: Vec<String>,
    },
}

fn parse_models(entries: Vec<ModelEntry>) -> Result<Vec<ModelInfo>, ApiError> {
    entries
        .into_iter()
        .map(|entry| {
            let (id, capabilities) = match entry {
                ModelEntry::Bare(id) => (parse_model_id(&id)?, vec![ModelCapability::Chat]),
                ModelEntry::Tagged { id, capabilities } => {
                    if capabilities.is_empty() {
                        return Err(ApiError::bad_request(
                            "a model needs at least one capability",
                        ));
                    }
                    let capabilities = capabilities
                        .iter()
                        .map(|tag| {
                            ModelCapability::parse(tag).ok_or_else(|| {
                                ApiError::bad_request(format!("unknown capability: {tag}"))
                            })
                        })
                        .collect::<Result<_, _>>()?;
                    (parse_model_id(&id)?, capabilities)
                }
            };
            Ok(ModelInfo {
                id,
                capabilities,
                compact_at_tokens: None,
            })
        })
        .collect()
}

fn check_header_names(names: Vec<String>) -> Result<Vec<String>, ApiError> {
    for name in &names {
        validate_header_name(name).map_err(ApiError::bad_request)?;
    }
    Ok(names)
}

/// The static SSRF check, with loopback allowed for local providers such as
/// an Ollama server. The URL is saved as given.
fn check_base_url(raw: String) -> Result<String, ApiError> {
    if raw.chars().count() > MAX_BASE_URL_LEN {
        return Err(ApiError::bad_request(format!(
            "url must be at most {MAX_BASE_URL_LEN} characters"
        )));
    }
    validate_outbound_url(
        &raw,
        OutboundUrlOptions {
            allow_loopback: true,
        },
    )
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(raw)
}

/// Non-empty, and free of the control characters that would split the log
/// lines a failed test writes with it.
fn check_name(raw: String) -> Result<String, ApiError> {
    if raw.is_empty() {
        return Err(ApiError::bad_request("name must not be empty"));
    }
    if raw.chars().any(|c| c < ' ') {
        return Err(ApiError::bad_request(
            "name must not contain control characters",
        ));
    }
    Ok(raw)
}

/// A field zod marked optional: absent is fine, `null` is not.
fn reject_null<T>(field: Patch<T>, what: &str) -> Result<Option<T>, ApiError> {
    match field {
        Patch::Absent => Ok(None),
        Patch::Null => Err(ApiError::bad_request(format!("{what} must not be null"))),
        Patch::Value(value) => Ok(Some(value)),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    name: String,
    base_url: String,
    api_kind: CustomProviderApiKind,
    #[serde(default)]
    models: Patch<Vec<ModelEntry>>,
    #[serde(default)]
    header_names: Patch<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateBody {
    #[serde(default)]
    name: Patch<String>,
    #[serde(default)]
    base_url: Patch<String>,
    #[serde(default)]
    api_kind: Patch<CustomProviderApiKind>,
    #[serde(default)]
    models: Patch<Vec<ModelEntry>>,
    #[serde(default)]
    header_names: Patch<Vec<String>>,
}

fn create_input(body: CreateBody) -> Result<CustomProviderInput, ApiError> {
    Ok(CustomProviderInput {
        name: check_name(body.name)?,
        base_url: check_base_url(body.base_url)?,
        api_kind: body.api_kind,
        models: parse_models(reject_null(body.models, "models")?.unwrap_or_default())?,
        header_names: check_header_names(
            reject_null(body.header_names, "headerNames")?.unwrap_or_default(),
        )?,
    })
}

fn update_input(body: UpdateBody) -> Result<CustomProviderUpdate, ApiError> {
    Ok(CustomProviderUpdate {
        name: reject_null(body.name, "name")?
            .map(check_name)
            .transpose()?,
        base_url: reject_null(body.base_url, "baseUrl")?
            .map(check_base_url)
            .transpose()?,
        api_kind: reject_null(body.api_kind, "apiKind")?,
        models: reject_null(body.models, "models")?
            .map(parse_models)
            .transpose()?,
        header_names: reject_null(body.header_names, "headerNames")?
            .map(check_header_names)
            .transpose()?,
    })
}

/// Mounted at `/custom-providers`. Rows live in `settings.json`, so these
/// work without the database.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route).post(create_route))
        .route(
            "/{id}",
            get(get_route).patch(patch_route).delete(delete_route),
        )
        .route("/{id}/test", post(test_route))
        .route("/{id}/test-model", post(test_model_route))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Json<Vec<CustomProviderRow>>> {
    Ok(Json(list_custom_providers(&state.settings).await?))
}

async fn get_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<CustomProviderRow>> {
    get_custom_provider(&state.settings, &id)
        .await?
        .map(Json)
        .ok_or_else(ApiError::not_found)
}

async fn create_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let input = create_input(json_body(&body)?)?;
    let row = create_custom_provider(&state.settings, input).await?;
    Ok((StatusCode::CREATED, Json(row)).into_response())
}

async fn patch_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<CustomProviderRow>> {
    let patch = update_input(json_body(&body)?)?;
    let before = get_custom_provider(&state.settings, &id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let row = update_custom_provider(&state.settings, &id, patch)
        .await?
        .ok_or_else(ApiError::not_found)?;
    // Only models new to the provider: one the user removed from the
    // catalogue but left on the provider stays removed.
    let mut added: Vec<ModelInfo> = row
        .models
        .iter()
        .filter(|m| before.models.iter().all(|b| b.id != m.id))
        .cloned()
        .collect();
    // System One serves decision models only, whatever the form tagged them.
    if row.api_kind == CustomProviderApiKind::Systemone.as_str() {
        for model in &mut added {
            model.capabilities = vec![ModelCapability::Decision];
        }
    }
    super::llm::extend_saved_catalog(
        &state.settings,
        format!("{CUSTOM_PROVIDER_PREFIX}{id}"),
        added,
    )
    .await?;
    Ok(Json(row))
}

async fn delete_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    if delete_custom_provider(&state.settings, &id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

/// Whether the proxy answers with the saved URL and credentials, and which
/// models it lists.
async fn test_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<TestResult>> {
    let row = get_custom_provider(&state.settings, &id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let secrets = saved_secrets(&state, &id).await?;
    Ok(Json(test_provider_connection(&row, &secrets).await))
}

#[derive(Deserialize)]
struct TestModelBody {
    model: String,
}

/// Runs the chat, decision and transcription checks that fit the model's
/// tags, each through the code the app uses for it.
async fn test_model_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<ModelTestResult>> {
    let body: TestModelBody = json_body(&body)?;
    let model = parse_model_id(&body.model)?;
    let row = get_custom_provider(&state.settings, &id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    // Only once the provider exists: the secrets store can be a slow `op` call.
    let (secrets, model_rows) = tokio::join!(
        saved_secrets(&state, &id),
        super::llm::list_provider_models(&state.settings),
    );
    let model_rows = model_rows?;
    let checks = model_checks(&row, &model_rows, &model);
    if checks.is_empty() {
        return Err(ApiError::bad_request(format!(
            "nothing to test: no tag on {model} is one this provider's API can be tested for"
        )));
    }
    Ok(Json(
        test_provider_model(model_rows, &row, secrets?, &model, checks).await,
    ))
}

/// This provider's saved key and header values.
async fn saved_secrets(state: &AppState, id: &str) -> ApiResult<CustomProviderSecrets> {
    Ok(provider_secrets(&secrets_root(state).await?, id))
}

// Two questions, asked separately because they fail for different reasons:
// can Yarvis reach the proxy with the saved credentials at all, and does each
// model answer through the code the app itself uses for it. The second is
// the one that catches a protocol mismatch, such as a gateway reply the
// client can't parse, which a bare reachability check would pass.

/// What the UI shows for a test. `models` on a passed connection test,
/// `reply` on a passed model check, `error` and `detail` on a failure.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct TestResult {
    ok: bool,
    latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    models: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

/// One way the app uses a model, tested on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum ModelCheck {
    Chat,
    Decision,
    Transcription,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct ModelCheckResult {
    check: ModelCheck,
    #[serde(flatten)]
    result: TestResult,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct ModelTestResult {
    checks: Vec<ModelCheckResult>,
}

const LIST_TIMEOUT: Duration = Duration::from_secs(15);
/// Long enough for a cold model behind a proxy to load and answer one line.
const MODEL_TIMEOUT: Duration = Duration::from_secs(60);
const MODEL_TEST_PROMPT: &str = "Reply with the single word OK.";
/// Room for a model that thinks before answering. Anthropic's smallest
/// thinking budget is 1024 tokens, and the answer has to fit beside it.
const MODEL_TEST_MAX_OUTPUT_TOKENS: u32 = 2048;
/// Low, so a model tagged `reasoning` is tested with an effort without a
/// long wait.
const MODEL_TEST_EFFORT: ReasoningEffort = ReasoningEffort::Low;
const MAX_REPLY_CHARS: usize = 200;
const DECISION_TEST_STATE: &str = "The front door is open.";
const DECISION_TEST_QUESTION: &str = "Is the front door open?";
/// "And so, my fellow Americans", from John F. Kennedy's 1961 inaugural
/// address, which is in the public domain. 16 kHz mono, the rate speech models
/// take.
const TEST_SPEECH: &[u8] = include_bytes!("../../assets/voice/test_speech.wav");
/// Shorter values are too likely to match ordinary text to be worth
/// scrubbing. Counted in UTF-16 units.
const MIN_SCRUBBED_SECRET_CHARS: usize = 6;

fn elapsed_ms(started: Instant) -> u64 {
    (started.elapsed().as_secs_f64() * 1000.0).round() as u64
}

/// Replaces this provider's saved key and header values in `text`.
///
/// `redact_secrets` only knows common credential shapes and header names. A
/// gateway that echoes back the request it refused can repeat a custom
/// header with any name, and this text is what the UI offers to copy into a
/// bug report.
pub(crate) fn scrub_saved_secrets(secrets: &CustomProviderSecrets, text: String) -> String {
    secrets
        .api_key
        .iter()
        .chain(secrets.headers.values())
        .filter(|value| value.encode_utf16().count() >= MIN_SCRUBBED_SECRET_CHARS)
        .fold(text, |out, value| {
            if out.contains(value.as_str()) {
                out.replace(value.as_str(), "[redacted]")
            } else {
                out
            }
        })
}

/// Why a test failed: the line for the log, the one the UI shows, and the
/// full diagnosis when there is more to say.
struct TestFailure {
    log: String,
    error: String,
    detail: Option<String>,
}

impl From<&LlmError> for TestFailure {
    fn from(error: &LlmError) -> Self {
        Self {
            log: describe_error(error),
            error: client_error(error),
            detail: Some(error_detail(error)),
        }
    }
}

/// A speech error is one line that already holds the status and the start of
/// the provider's answer.
impl From<SpeechError> for TestFailure {
    fn from(error: SpeechError) -> Self {
        Self {
            log: error.to_string(),
            error: error.to_string(),
            detail: None,
        }
    }
}

/// A failed test as the UI shows it, logged once with the same scrubbing.
fn failure(
    secrets: &CustomProviderSecrets,
    provider_name: &str,
    what: &str,
    started: Instant,
    failure: TestFailure,
) -> TestResult {
    let scrub = |text: String| scrub_saved_secrets(secrets, text);
    tracing::warn!(
        "[custom-providers] {what} for {provider_name} failed: {}",
        scrub(failure.log)
    );
    TestResult {
        ok: false,
        latency_ms: elapsed_ms(started),
        models: None,
        reply: None,
        error: Some(scrub(failure.error)),
        detail: failure.detail.map(scrub),
    }
}

/// The model list endpoint and auth headers for the API the proxy speaks.
fn model_list_request(
    row: &CustomProviderRow,
    secrets: &CustomProviderSecrets,
) -> (String, Vec<(String, String)>) {
    // The secrets store is written through a check on each name, but the
    // blob can be edited by hand, and a reserved name would override auth.
    let mut headers: Vec<(String, String)> = secrets
        .headers
        .iter()
        .filter(|(name, _)| validate_header_name(name).is_ok())
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let api_key = secrets.api_key.as_deref().filter(|k| !k.is_empty());
    let base = row.base_url.trim_end_matches('/');
    match row.api_kind.as_str() {
        "anthropic" => {
            if let Some(key) = api_key {
                headers.push(("x-api-key".into(), key.into()));
            }
            headers.push(("anthropic-version".into(), "2023-06-01".into()));
            (format!("{base}/models"), headers)
        }
        "ollama" => {
            if let Some(key) = api_key {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
            (ollama_url(&row.base_url, "/api/tags"), headers)
        }
        // Its base URL is the server root, as Ollama's is.
        "systemone" => {
            if let Some(key) = api_key {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
            (format!("{base}/v1/models"), headers)
        }
        _ => {
            if let Some(key) = api_key {
                headers.push(("Authorization".into(), format!("Bearer {key}")));
            }
            (format!("{base}/models"), headers)
        }
    }
}

/// Model ids from an OpenAI- or Anthropic-shaped `{ data: [{ id }] }` or
/// Ollama's `{ models: [{ name }] }`, or `None` for a body that is neither.
fn model_ids_from(body: &Value) -> Option<Vec<String>> {
    let entries = body
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| body.get("models").and_then(Value::as_array))?;
    Some(
        entries
            .iter()
            .filter_map(|entry| {
                // `id ?? name`: a present id wins even when it isn't a string.
                entry
                    .get("id")
                    .filter(|id| !id.is_null())
                    .or_else(|| entry.get("name"))?
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .map(str::to_string)
            })
            .collect(),
    )
}

/// Asks the proxy which models it serves, which proves the URL and
/// credentials work.
///
/// The request is nothing but credentials, so it never follows a redirect to
/// another host. Each hop gets the static check the base URL got when it was
/// saved, with loopback allowed for local providers.
async fn test_provider_connection(
    row: &CustomProviderRow,
    secrets: &CustomProviderSecrets,
) -> TestResult {
    let started = Instant::now();
    let (url, headers) = model_list_request(row, secrets);
    let fail =
        |error: &LlmError| failure(secrets, &row.name, "connection test", started, error.into());
    // Shaped like a provider's error answer, so the usual helpers redact it
    // and keep the body.
    let http_failure = |message: &str, status: StatusCode, body: String| {
        fail(&LlmError::Api(ProviderError {
            message: message.to_string(),
            status: Some(status.as_u16()),
            url: Some(url.clone()),
            body: Some(body),
            ..Default::default()
        }))
    };
    let fetched = match get_same_origin(&default_http_client(), &url, &headers, LIST_TIMEOUT).await
    {
        Ok(fetched) => fetched,
        Err(e) => return fail(&e),
    };
    // A web `Response.text()` drops a leading byte order mark; `JSON.parse`
    // then reads what is left.
    let bytes = fetched
        .body
        .strip_prefix(b"\xEF\xBB\xBF")
        .unwrap_or(&fetched.body);
    let status = fetched.status;
    let text = || String::from_utf8_lossy(bytes).into_owned();
    if status.is_redirection() {
        return http_failure(
            "The provider redirected without saying where",
            status,
            text(),
        );
    }
    if !status.is_success() {
        return http_failure(
            "The provider refused the model list request",
            status,
            text(),
        );
    }
    let Ok(body) = serde_json::from_slice::<Value>(bytes) else {
        return http_failure("The provider's model list wasn't JSON", status, text());
    };
    match model_ids_from(&body) {
        Some(models) => TestResult {
            ok: true,
            latency_ms: elapsed_ms(started),
            models: Some(models),
            reply: None,
            error: None,
            detail: None,
        },
        None => http_failure("The provider's reply wasn't a model list", status, text()),
    }
}

/// The provider as `yarvis_llm` resolves it.
pub(crate) fn llm_provider(row: &CustomProviderRow) -> Result<CustomProvider, LlmError> {
    let api_kind = CustomProviderApiKind::parse(&row.api_kind)
        .ok_or_else(|| LlmError::Config(format!("unknown api kind: {}", row.api_kind)))?;
    Ok(CustomProvider {
        id: row.id.clone(),
        name: row.name.clone(),
        base_url: row.base_url.clone(),
        api_kind,
        models: row.models.clone(),
        header_names: row.header_names.clone(),
    })
}

/// Which checks fit a model's tags and this provider's API. The tags come from
/// the saved catalogue rows. A model those leave out or disable goes by the
/// provider's own list, since every model in it has a Test button. One in
/// neither is tested as a chat model, what a new one starts as.
fn model_checks(
    row: &CustomProviderRow,
    model_rows: &[ProviderModelRow],
    model_id: &str,
) -> Vec<ModelCheck> {
    // System One serves decision models only, whatever they are tagged.
    if row.api_kind == CustomProviderApiKind::Systemone.as_str() {
        return vec![ModelCheck::Decision];
    }
    let provider_id = format!("{CUSTOM_PROVIDER_PREFIX}{}", row.id);
    let catalog = catalog_for(&provider_id, model_rows, || row.models.clone());
    let Some(model) = catalog.iter().chain(&row.models).find(|m| m.id == model_id) else {
        return vec![ModelCheck::Chat];
    };
    let mut checks = Vec::new();
    if model.has(ModelCapability::Chat) {
        checks.push(ModelCheck::Chat);
    }
    if model.has(ModelCapability::Decision) {
        checks.push(ModelCheck::Decision);
    }
    if model.has(ModelCapability::Stt) && serves_speech(row) {
        checks.push(ModelCheck::Transcription);
    }
    checks
}

/// Runs each check on `model_id`. `model_rows` are the saved catalogue rows,
/// which decide whether the model is tagged `reasoning`.
async fn test_provider_model(
    model_rows: Vec<ProviderModelRow>,
    row: &CustomProviderRow,
    secrets: CustomProviderSecrets,
    model_id: &str,
    checks: Vec<ModelCheck>,
) -> ModelTestResult {
    // Fails only on an API kind this build doesn't know, which each check reports.
    let context = llm_provider(row).map(|provider| ProviderContext {
        custom_providers: vec![provider],
        custom_secrets: HashMap::from([(row.id.clone(), secrets.clone())]),
        model_rows,
        ..ProviderContext::new()
    });
    let selection = ModelSelection {
        provider: format!("{CUSTOM_PROVIDER_PREFIX}{}", row.id),
        model: model_id.to_string(),
        // Dropped for a model that isn't tagged `reasoning`.
        effort: Some(MODEL_TEST_EFFORT),
    };
    let mut results = Vec::new();
    // In turn, not at once: a local server often runs one request at a time,
    // and a check waiting on another could time out on a model that works.
    for check in checks {
        let started = Instant::now();
        let (what, outcome) = match check {
            ModelCheck::Chat => ("chat test", chat_reply(&context, &selection).await),
            ModelCheck::Decision => ("decision test", decision_reply(&context, &selection).await),
            ModelCheck::Transcription => (
                "transcription test",
                transcription_reply(row, &secrets, model_id).await,
            ),
        };
        let result = match outcome {
            Ok(reply) => TestResult {
                ok: true,
                latency_ms: elapsed_ms(started),
                models: None,
                reply: Some(
                    scrub_saved_secrets(&secrets, reply)
                        .trim_matches(is_js_space)
                        .chars()
                        .take(MAX_REPLY_CHARS)
                        .collect(),
                ),
                error: None,
                detail: None,
            },
            Err(test_failure) => {
                let what = format!("{what} of {model_id}");
                failure(&secrets, &row.name, &what, started, test_failure)
            }
        };
        results.push(ModelCheckResult { check, result });
    }
    ModelTestResult { checks: results }
}

/// Sends one short prompt the way a chat turn would. Retries are off: this is
/// a diagnostic the user is watching, so it should show the first failure, not
/// wait out a backoff.
async fn chat_reply(
    context: &Result<ProviderContext, LlmError>,
    selection: &ModelSelection,
) -> Result<String, TestFailure> {
    let context = context.as_ref().map_err(TestFailure::from)?;
    let model = resolve_model(
        context,
        &selection.provider,
        &selection.model,
        selection.effort,
    )
    .map_err(|e| TestFailure::from(&e))?;
    let mut options = GenerateOptions::new(model);
    options.messages = vec![Message::user(MODEL_TEST_PROMPT)];
    options.max_output_tokens = Some(MODEL_TEST_MAX_OUTPUT_TOKENS);
    options.max_retries = 0;
    let result = tokio::time::timeout(MODEL_TIMEOUT, generate_text(options))
        .await
        .unwrap_or_else(|_| Err(timeout_error(None, MODEL_TIMEOUT)))
        .map_err(|e| TestFailure::from(&e))?;
    Ok(result.text)
}

#[derive(Deserialize)]
struct TestVerdict {
    answer: bool,
}

/// Asks one yes/no question the way the app asks its decision model. The
/// answer is shown, not checked: the test is whether Yarvis can read it.
async fn decision_reply(
    context: &Result<ProviderContext, LlmError>,
    selection: &ModelSelection,
) -> Result<String, TestFailure> {
    let context = context.as_ref().map_err(TestFailure::from)?;
    let schema = json!({
        "type": "object",
        "properties": { "answer": { "type": "boolean" } },
        "required": ["answer"],
        "additionalProperties": false,
    });
    let verdict: TestVerdict = decide(
        context,
        selection,
        DecisionRequest {
            system: &format!(
                "{DECISION_TEST_QUESTION} Answer with JSON: {{\"answer\": true}} for yes or {{\"answer\": false}} for no."
            ),
            prompt: DECISION_TEST_STATE,
            schema: &schema,
            system_one: Some(SystemOneDecision {
                questions: BTreeMap::from([(
                    "answer".to_string(),
                    NoulQuestion {
                        instructions: DECISION_TEST_QUESTION.into(),
                        criteria: None,
                    },
                )]),
                to_answer: Box::new(|probabilities| TestVerdict {
                    answer: probabilities["answer"] >= 0.5,
                }),
            }),
            ollama_max_tokens: None,
            // As in `chat_reply`: show the first failure.
            max_retries: Some(0),
            timeout: None,
            cancel: CancellationToken::new(),
        },
    )
    .await
    .map_err(|e| TestFailure::from(&e))?;
    Ok(if verdict.answer { "Yes" } else { "No" }.to_string())
}

/// Transcribes the bundled clip the way the voice loop does.
async fn transcription_reply(
    row: &CustomProviderRow,
    secrets: &CustomProviderSecrets,
    model_id: &str,
) -> Result<String, TestFailure> {
    let text = custom_speech(row, secrets.clone())
        .transcribe(TranscribeInput {
            audio: Bytes::from_static(TEST_SPEECH),
            content_type: "audio/wav",
            model: model_id,
            language: None,
        })
        .await?;
    if text.is_empty() {
        let error = "The provider heard no speech in the test clip".to_string();
        return Err(TestFailure {
            log: error.clone(),
            error,
            detail: None,
        });
    }
    Ok(text)
}
