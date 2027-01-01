//! Which providers exist, which models they offer, and how to build a
//! [`LanguageModel`] for a provider/model pair.
//!
//! Built-in providers use their bare name (`anthropic`, `bedrock`, `gemini`,
//! `cerebras`). User-configured proxies are namespaced as `custom:<id>` so
//! they never collide with the built-in ids. Everything this reads, from API
//! keys to the saved catalogue, comes in through [`ProviderContext`], so the
//! caller decides where it is stored.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::aws::BedrockAuth;
use crate::catalog::{
    ModelCapability, ModelInfo, ProviderModelRow, catalog_for, catalog_for_builtin, with_capability,
};
use crate::complexity::ModelSelection;
use crate::effort::ReasoningEffort;
use crate::error::LlmError;
use crate::gemini_decisions::is_gemini_decision_model;
use crate::http::{HttpClient, default_http_client, join_url};
use crate::model::LanguageModel;
use crate::providers::anthropic::{self, AnthropicModel};
use crate::providers::bedrock::{BedrockConfig, BedrockModel};
use crate::providers::gemini::{self, GeminiModel};
use crate::providers::openai_chat::{CEREBRAS_BASE_URL, OpenAiChatModel};
use crate::providers::openai_responses::{OpenAiResponsesModel, ResponsesOptions};
use crate::providers::{ClientConfig, supports_adaptive_thinking};
use crate::scrub::{SavedValues, ScrubbedModel};
use crate::url_safety::{OutboundUrlOptions, validate_outbound_url};

pub const CUSTOM_PROVIDER_PREFIX: &str = "custom:";

/// The wire protocol a custom provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CustomProviderApiKind {
    /// The Responses API.
    Openai,
    /// `/chat/completions`, for gateways without the Responses API.
    OpenaiChat,
    Anthropic,
    /// Ollama's native `/api/chat` for decision calls, and its
    /// OpenAI-compatible `/v1` for chat.
    Ollama,
    /// The System One API (`/v1/systemone`), which answers typed questions
    /// instead of generating text. Decision calls only.
    Systemone,
}

impl CustomProviderApiKind {
    pub const ALL: [Self; 5] = [
        Self::Openai,
        Self::OpenaiChat,
        Self::Anthropic,
        Self::Ollama,
        Self::Systemone,
    ];

    /// The name saved in settings and sent over the API.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::OpenaiChat => "openai-chat",
            Self::Anthropic => "anthropic",
            Self::Ollama => "ollama",
            Self::Systemone => "systemone",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

/// A user-configured provider, as saved in the `customProviders` settings
/// section. Its credentials are in [`CustomProviderSecrets`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProvider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub api_kind: CustomProviderApiKind,
    #[serde(default)]
    pub models: Vec<ModelInfo>,
    #[serde(default)]
    pub header_names: Vec<String>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomProviderSecrets {
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl CustomProviderSecrets {
    /// The key and header values, to keep out of what the provider says.
    pub fn saved_values(&self) -> SavedValues {
        SavedValues::new(
            self.api_key
                .iter()
                .chain(self.headers.values())
                .map(String::as_str),
        )
    }
}

#[derive(Clone, Default)]
pub struct BuiltInSecrets {
    pub anthropic_api_key: Option<String>,
    pub gemini_api_key: Option<String>,
    pub cerebras_api_key: Option<String>,
}

const REDACTED: &str = "<redacted>";

/// Shows which credentials are set, never their values.
impl std::fmt::Debug for CustomProviderSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomProviderSecrets")
            .field("api_key", &self.api_key.as_ref().map(|_| REDACTED))
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl std::fmt::Debug for BuiltInSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let set = |key: &Option<String>| key.as_ref().map(|_| REDACTED);
        f.debug_struct("BuiltInSecrets")
            .field("anthropic_api_key", &set(&self.anthropic_api_key))
            .field("gemini_api_key", &set(&self.gemini_api_key))
            .field("cerebras_api_key", &set(&self.cerebras_api_key))
            .finish()
    }
}

/// Where the built-in providers are reached. Tests and the demo point these
/// at local fakes.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub anthropic: String,
    pub gemini: String,
    pub cerebras: String,
    /// `None` uses the region's public endpoint.
    pub bedrock: Option<String>,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            anthropic: anthropic::DEFAULT_BASE_URL.into(),
            gemini: gemini::DEFAULT_BASE_URL.into(),
            cerebras: CEREBRAS_BASE_URL.into(),
            bedrock: None,
        }
    }
}

/// Everything model resolution reads.
#[derive(Debug, Clone)]
pub struct ProviderContext {
    pub http: HttpClient,
    pub secrets: BuiltInSecrets,
    pub custom_providers: Vec<CustomProvider>,
    /// Keyed by custom provider id.
    pub custom_secrets: HashMap<String, CustomProviderSecrets>,
    /// The saved catalogue rows, from [`crate::catalog::list_provider_models`].
    pub model_rows: Vec<ProviderModelRow>,
    pub bedrock_region: String,
    pub bedrock_auth: Option<BedrockAuth>,
    pub endpoints: Endpoints,
}

impl ProviderContext {
    /// Nothing configured: no keys, no custom providers, no AWS credentials,
    /// and Bedrock in `us-east-1`. Reads nothing from the environment.
    pub fn new() -> Self {
        Self {
            http: default_http_client(),
            secrets: BuiltInSecrets::default(),
            custom_providers: Vec::new(),
            custom_secrets: HashMap::new(),
            model_rows: Vec::new(),
            bedrock_region: "us-east-1".into(),
            bedrock_auth: None,
            endpoints: Endpoints::default(),
        }
    }

    /// [`ProviderContext::new`] with Bedrock's region and credentials from
    /// the environment (`AWS_REGION`, see [`BedrockAuth::from_env`]).
    pub fn from_env() -> Self {
        Self {
            bedrock_region: std::env::var("AWS_REGION").unwrap_or_else(|_| "us-east-1".into()),
            bedrock_auth: BedrockAuth::from_env(),
            ..Self::new()
        }
    }
}

impl Default for ProviderContext {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInfo {
    pub id: String,
    pub label: String,
    /// What this provider serves, each entry tagged with what it can do.
    /// Callers narrow this by capability rather than offering it whole.
    pub models: Vec<ModelInfo>,
    pub available: bool,
    /// User-configured providers, which the UI renders distinctly.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub custom: bool,
}

fn built_in_providers(ctx: &ProviderContext) -> Vec<ProviderInfo> {
    let info = |id: &str, label: &str, available: bool| ProviderInfo {
        id: id.into(),
        label: label.into(),
        models: catalog_for_builtin(id, &ctx.model_rows),
        available,
        custom: false,
    };
    vec![
        info(
            "anthropic",
            "Anthropic",
            ctx.secrets.anthropic_api_key.is_some(),
        ),
        // Bedrock uses the AWS credential chain, which can't be cheaply
        // checked here; assume reachable and surface errors at call time.
        info("bedrock", "AWS Bedrock", true),
        info("gemini", "Gemini", ctx.secrets.gemini_api_key.is_some()),
        info(
            "cerebras",
            "Cerebras",
            ctx.secrets.cerebras_api_key.is_some(),
        ),
    ]
}

/// A custom provider's own model list is its default catalogue, which saved
/// catalogue rows take over as they do a built-in's. A System One model can
/// only answer decision questions, so whatever it was saved with, it is
/// tagged `decision`.
fn custom_provider_info(ctx: &ProviderContext, row: &CustomProvider) -> ProviderInfo {
    let id = format!("{CUSTOM_PROVIDER_PREFIX}{}", row.id);
    let models = catalog_for(&id, &ctx.model_rows, || own_models(row));
    ProviderInfo {
        id,
        label: row.name.clone(),
        // Usable once it has a model: the proxy may or may not need a key.
        available: !models.is_empty(),
        models,
        custom: true,
    }
}

fn own_models(row: &CustomProvider) -> Vec<ModelInfo> {
    if row.api_kind == CustomProviderApiKind::Systemone {
        row.models
            .iter()
            .map(|m| ModelInfo {
                id: m.id.clone(),
                capabilities: vec![ModelCapability::Decision],
                compact_at_tokens: None,
            })
            .collect()
    } else {
        row.models.clone()
    }
}

/// Lists providers and whether each is usable, built-ins first. Passing a
/// `capability` narrows every provider's models to the ones that serve it.
/// Providers are still returned when nothing of theirs matches, so the
/// caller can tell "no models for this" from "no such provider".
pub fn available_providers(
    ctx: &ProviderContext,
    capability: Option<ModelCapability>,
) -> Vec<ProviderInfo> {
    let mut providers = built_in_providers(ctx);
    providers.extend(
        ctx.custom_providers
            .iter()
            .map(|row| custom_provider_info(ctx, row)),
    );
    if let Some(capability) = capability {
        for provider in &mut providers {
            provider.models = with_capability(std::mem::take(&mut provider.models), capability);
        }
    }
    providers
}

/// The compaction threshold saved for one model, or `None` when the global
/// setting should apply.
pub fn model_compact_at_tokens(
    ctx: &ProviderContext,
    provider_id: &str,
    model_id: &str,
) -> Option<u64> {
    available_providers(ctx, None)
        .into_iter()
        .find(|p| p.id == provider_id)?
        .models
        .into_iter()
        .find(|m| m.id == model_id)?
        .compact_at_tokens
}

/// A default provider/model for callers with no user selection to draw on,
/// such as the Telegram bot.
pub fn default_provider_model(ctx: &ProviderContext) -> Option<ModelSelection> {
    pick_default_model(&available_providers(ctx, Some(ModelCapability::Chat)))
}

/// Chooses a default from an already-fetched provider list. Bedrock reports
/// `available` unconditionally, so it would otherwise win the default even
/// when the user only configured, say, Gemini; it is picked only when it is
/// the sole option.
pub fn pick_default_model(providers: &[ProviderInfo]) -> Option<ModelSelection> {
    let has_chat =
        |p: &&ProviderInfo| p.available && p.models.iter().any(|m| m.has(ModelCapability::Chat));
    let preferred = providers
        .iter()
        .filter(has_chat)
        .find(|p| p.id != "bedrock")
        .or_else(|| providers.iter().find(has_chat))?;
    Some(ModelSelection {
        provider: preferred.id.clone(),
        model: preferred
            .models
            .iter()
            .find(|m| m.has(ModelCapability::Chat))?
            .id
            .clone(),
        effort: None,
    })
}

/// An endpoint on an Ollama server. The provider's base URL is the server
/// root, since chat and decision calls reach different paths on it.
pub fn ollama_url(base_url: &str, path: &str) -> String {
    join_url(base_url, path)
}

/// Where to send a decision call that doesn't go through a [`LanguageModel`]:
/// Ollama's native `/api/chat`, the System One API, or Gemini's Decisions API.
#[derive(Clone, PartialEq)]
pub struct DirectTarget {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub model: String,
}

impl DirectTarget {
    /// The header values to keep out of an error. The key is among them only as
    /// `Bearer <key>`, which [`SavedValues::new`] also matches without its
    /// scheme. The JSON content type is ours.
    pub(crate) fn saved_values(&self) -> SavedValues {
        SavedValues::new(
            self.headers
                .iter()
                .filter(|(name, value)| {
                    !(name.eq_ignore_ascii_case("content-type") && value == "application/json")
                })
                .map(|(_, value)| value.as_str()),
        )
    }
}

/// The headers carry the provider's key, so only their names are shown.
impl std::fmt::Debug for DirectTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectTarget")
            .field("url", &crate::error::without_query(&self.url))
            .field(
                "headers",
                &self.headers.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            )
            .field("model", &self.model)
            .finish()
    }
}

fn custom_provider_headers(ctx: &ProviderContext, row: &CustomProvider) -> Vec<(String, String)> {
    let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
    let secrets = ctx.custom_secrets.get(&row.id);
    if let Some(secrets) = secrets {
        headers.extend(secrets.headers.iter().map(|(k, v)| (k.clone(), v.clone())));
        if let Some(key) = secrets.api_key.as_deref().filter(|k| !k.is_empty()) {
            headers.push(("Authorization".into(), format!("Bearer {key}")));
        }
    }
    headers
}

/// The values to keep out of what a provider says, none for a built-in one.
pub(crate) fn saved_values_for(ctx: &ProviderContext, provider_id: &str) -> SavedValues {
    provider_id
        .strip_prefix(CUSTOM_PROVIDER_PREFIX)
        .and_then(|id| ctx.custom_secrets.get(id))
        .map_or_else(|| SavedValues::new([]), CustomProviderSecrets::saved_values)
}

/// The saved provider behind a `custom:<id>` provider id.
pub fn find_custom_provider<'a>(
    ctx: &'a ProviderContext,
    provider_id: &str,
) -> Option<&'a CustomProvider> {
    let id = provider_id.strip_prefix(CUSTOM_PROVIDER_PREFIX)?;
    ctx.custom_providers.iter().find(|r| r.id == id)
}

/// Where to reach a model served by a System One provider, or `None` for any
/// other provider.
pub fn system_one_target_for(
    ctx: &ProviderContext,
    provider_id: &str,
    model_id: &str,
) -> Option<DirectTarget> {
    let row = find_custom_provider(ctx, provider_id)?;
    (row.api_kind == CustomProviderApiKind::Systemone).then(|| DirectTarget {
        url: join_url(&row.base_url, "/v1/systemone"),
        headers: custom_provider_headers(ctx, row),
        model: model_id.to_string(),
    })
}

/// Where to reach a Gemini Decision model, or `None` for any other model or
/// when no Gemini key is saved.
pub fn gemini_decisions_target_for(
    ctx: &ProviderContext,
    provider_id: &str,
    model_id: &str,
) -> Option<DirectTarget> {
    if provider_id != "gemini" || !is_gemini_decision_model(model_id) {
        return None;
    }
    let key = ctx.secrets.gemini_api_key.clone()?;
    Some(DirectTarget {
        url: join_url(&ctx.endpoints.gemini, "/decisions"),
        headers: vec![("x-goog-api-key".into(), key)],
        model: model_id.to_string(),
    })
}

/// A resolved model and, for an Ollama custom provider, its native chat
/// target, which can hold an answer to a JSON schema.
pub struct ResolvedModel {
    pub model: Arc<dyn LanguageModel>,
    pub ollama: Option<DirectTarget>,
}

/// Builds the model for a provider/model pair.
///
/// `effort` is baked into the returned model, so every call made with it
/// asks for that level. It applies only when the catalogue tags the model
/// `reasoning`: a saved selection can outlive a catalogue edit, and sending
/// effort to a model that doesn't take it can fail the call.
pub fn resolve_model(
    ctx: &ProviderContext,
    provider_id: &str,
    model_id: &str,
    effort: Option<ReasoningEffort>,
) -> Result<Arc<dyn LanguageModel>, LlmError> {
    resolve_model_with_ollama(ctx, provider_id, model_id, effort).map(|r| r.model)
}

/// [`resolve_model`], plus the Ollama chat target when an Ollama custom
/// provider serves the model.
pub fn resolve_model_with_ollama(
    ctx: &ProviderContext,
    provider_id: &str,
    model_id: &str,
    effort: Option<ReasoningEffort>,
) -> Result<ResolvedModel, LlmError> {
    let custom = find_custom_provider(ctx, provider_id);
    if let (Some(id), None) = (provider_id.strip_prefix(CUSTOM_PROVIDER_PREFIX), custom) {
        return Err(LlmError::Config(format!("unknown custom provider: {id}")));
    }
    let reasoning = || {
        let catalog = match custom {
            Some(row) => catalog_for(provider_id, &ctx.model_rows, || own_models(row)),
            None => catalog_for_builtin(provider_id, &ctx.model_rows),
        };
        catalog
            .iter()
            .any(|m| m.id == model_id && m.has(ModelCapability::Reasoning))
    };
    let effort = effort.filter(|_| reasoning());
    match custom {
        Some(row) => {
            let tagged_reasoning = row.api_kind == CustomProviderApiKind::Openai && reasoning();
            Ok(ResolvedModel {
                model: resolve_custom(ctx, row, model_id, effort, tagged_reasoning)?,
                ollama: (row.api_kind == CustomProviderApiKind::Ollama).then(|| DirectTarget {
                    url: ollama_url(&row.base_url, "/api/chat"),
                    headers: custom_provider_headers(ctx, row),
                    model: model_id.to_string(),
                }),
            })
        }
        None => Ok(ResolvedModel {
            model: resolve_built_in(ctx, provider_id, model_id, effort)?,
            ollama: None,
        }),
    }
}

/// `tagged_reasoning` asks a Responses model for its encrypted reasoning,
/// which `store: false` needs to replay it inline. OpenAI only returns it when
/// asked, and rejects the request on a model that doesn't reason, so it
/// follows the catalogue's `reasoning` tag.
fn resolve_custom(
    ctx: &ProviderContext,
    row: &CustomProvider,
    model_id: &str,
    effort: Option<ReasoningEffort>,
    tagged_reasoning: bool,
) -> Result<Arc<dyn LanguageModel>, LlmError> {
    // The settings routes validate the URL when it is saved; this re-checks
    // in case a row predates that. Local providers live on loopback.
    validate_outbound_url(
        &row.base_url,
        OutboundUrlOptions {
            allow_loopback: true,
        },
    )?;
    let secrets = ctx.custom_secrets.get(&row.id).cloned().unwrap_or_default();
    let config = |base_url: String| ClientConfig {
        http: ctx.http.clone(),
        base_url,
        api_key: secrets.api_key.clone().filter(|k| !k.is_empty()),
        headers: secrets.headers.clone().into_iter().collect(),
        model_id: model_id.to_string(),
        effort,
    };
    let model: Arc<dyn LanguageModel> = match row.api_kind {
        CustomProviderApiKind::Openai => Arc::new(OpenAiResponsesModel::new(
            config(row.base_url.clone()),
            ResponsesOptions {
                store: Some(false),
                include_encrypted_reasoning: tagged_reasoning,
            },
        )?),
        CustomProviderApiKind::OpenaiChat => {
            Arc::new(OpenAiChatModel::new(config(row.base_url.clone()))?)
        }
        CustomProviderApiKind::Anthropic => {
            Arc::new(AnthropicModel::new(config(row.base_url.clone()))?)
        }
        // A chat turn goes through the server's OpenAI-compatible `/v1`.
        CustomProviderApiKind::Ollama => Arc::new(OpenAiChatModel::new(config(ollama_url(
            &row.base_url,
            "/v1",
        )))?),
        CustomProviderApiKind::Systemone => {
            return Err(LlmError::Config(
                "a System One model answers decision questions only, not chat".into(),
            ));
        }
    };
    Ok(Arc::new(ScrubbedModel {
        model,
        saved: secrets.saved_values(),
    }))
}

fn resolve_built_in(
    ctx: &ProviderContext,
    provider_id: &str,
    model_id: &str,
    effort: Option<ReasoningEffort>,
) -> Result<Arc<dyn LanguageModel>, LlmError> {
    let config = |base_url: &str, api_key: &Option<String>, label: &str| {
        let Some(key) = api_key.clone() else {
            return Err(LlmError::Config(format!("{label} API key not configured")));
        };
        Ok(ClientConfig {
            http: ctx.http.clone(),
            base_url: base_url.to_string(),
            api_key: Some(key),
            headers: Vec::new(),
            model_id: model_id.to_string(),
            effort,
        })
    };
    Ok(match provider_id {
        "anthropic" => Arc::new(AnthropicModel::new(config(
            &ctx.endpoints.anthropic,
            &ctx.secrets.anthropic_api_key,
            "Anthropic",
        )?)?),
        "gemini" => {
            // Before the check below: with no key saved, a decision call lands here
            // too, and the missing key is its real problem.
            let config = config(&ctx.endpoints.gemini, &ctx.secrets.gemini_api_key, "Gemini")?;
            if is_gemini_decision_model(model_id) {
                return Err(LlmError::Config(
                    "a Gemini Decision model answers decision questions only, not chat".into(),
                ));
            }
            Arc::new(GeminiModel::new(config)?)
        }
        // Cerebras serves /chat/completions but not the Responses API.
        "cerebras" => Arc::new(OpenAiChatModel::new(config(
            &ctx.endpoints.cerebras,
            &ctx.secrets.cerebras_api_key,
            "Cerebras",
        )?)?),
        "bedrock" => Arc::new(BedrockModel::new(BedrockConfig {
            http: ctx.http.clone(),
            region: ctx.bedrock_region.clone(),
            endpoint: ctx.endpoints.bedrock.clone(),
            auth: ctx.bedrock_auth.clone(),
            model_id: model_id.to_string(),
            effort,
        })?),
        other => return Err(LlmError::Config(format!("unknown provider: {other}"))),
    })
}

/// Whether to ask this provider and model to return their reasoning
/// ([`crate::types::ModelRequest::show_reasoning`]). Only providers and
/// models whose parameter shape we know are asked: a provider that rejects
/// an unknown field fails the whole turn, and a model that streams reasoning
/// on its own is displayed either way.
pub fn wants_reasoning(ctx: &ProviderContext, provider_id: &str, model_id: &str) -> bool {
    match provider_id {
        "anthropic" | "bedrock" => supports_adaptive_thinking(model_id),
        "gemini" => true,
        // A custom provider is a proxy: the API it speaks decides what it
        // accepts, and the model behind it still has to take the field.
        _ => find_custom_provider(ctx, provider_id).is_some_and(|row| {
            row.api_kind == CustomProviderApiKind::Anthropic && supports_adaptive_thinking(model_id)
        }),
    }
}
