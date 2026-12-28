//! Which backends can carry the speech halves of the voice loop.
//!
//! The chat half reuses the LLM providers untouched; only speech needs a
//! registry of its own, and it mirrors the LLM one: built-ins keep a bare id,
//! user-configured proxies keep the `custom:<id>` namespace so the two lists
//! read the same way in the UI.

use serde::Serialize;
use serde_json::Value;
use yarvis_llm::catalog::{ModelCapability, ModelInfo, ProviderModelRow, catalog_for};
use yarvis_llm::registry::{CUSTOM_PROVIDER_PREFIX, CustomProviderSecrets};
use yarvis_llm::url_safety::is_loopback_url;

use super::profiles::ProfileSpeechError;
use super::speech::{GeminiSpeech, HuggingFaceSpeech, OpenAiCompatibleSpeech, SpeechClient};
use crate::AppState;
use crate::custom_providers::provider_secrets;
use crate::error::{ApiError, ApiResult};
use crate::features::custom_providers::{CustomProviderRow, list_custom_providers};
use crate::features::llm::{list_provider_models, secret_or_env};

const HUGGINGFACE_KEY: &str = "huggingface_api_key";
const GEMINI_KEY: &str = "gemini_api_key";

/// Which half of the voice loop a provider can serve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpeechCapability {
    Stt,
    Tts,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceProviderInfo {
    pub id: String,
    pub label: String,
    pub available: bool,
    /// What this backend can do. Hugging Face transcribes, but its serverless
    /// router refuses every TTS model, so offering it under "Text to speech"
    /// only leads somewhere that 400s.
    pub capabilities: Vec<SpeechCapability>,
    /// Model ids known to work, offered as suggestions. Any model the backend
    /// serves is accepted.
    pub stt_models: Vec<String>,
    pub tts_models: Vec<String>,
    /// True for user-configured providers, matching the LLM provider list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub custom: Option<bool>,
}

/// A custom provider can serve speech only if it speaks the OpenAI audio
/// API; the Anthropic wire protocol has no audio endpoints.
pub(crate) fn serves_speech(row: &CustomProviderRow) -> bool {
    row.api_kind == "openai" || row.api_kind == "openai-chat"
}

/// The speech client for a custom provider that [`serves_speech`]. A speech
/// server on loopback is the case it exists for; every other private range
/// stays refused.
pub(crate) fn custom_speech(
    row: &CustomProviderRow,
    secrets: CustomProviderSecrets,
) -> OpenAiCompatibleSpeech {
    OpenAiCompatibleSpeech::new(&row.base_url, secrets, true)
}

/// Model suggestions for one provider, from the catalogue the chat pickers
/// use. Capability tags separate the halves: a `-tts` model has no transcript
/// to give and a Whisper checkpoint has nothing to say.
fn speech_models(
    provider_id: &str,
    rows: &[ProviderModelRow],
    fallback: impl FnOnce() -> Vec<ModelInfo>,
) -> (Vec<String>, Vec<String>) {
    let catalog = catalog_for(provider_id, rows, fallback);
    let ids = |capability| {
        catalog
            .iter()
            .filter(|m| m.has(capability))
            .map(|m| m.id.clone())
            .collect()
    };
    (ids(ModelCapability::Stt), ids(ModelCapability::Tts))
}

fn built_in(
    id: &str,
    label: &str,
    available: bool,
    capabilities: Vec<SpeechCapability>,
    rows: &[ProviderModelRow],
) -> VoiceProviderInfo {
    let (stt_models, tts_models) =
        speech_models(id, rows, || yarvis_llm::catalog::default_models(id));
    VoiceProviderInfo {
        id: id.into(),
        label: label.into(),
        available,
        capabilities,
        stt_models,
        tts_models,
        custom: None,
    }
}

/// Where a built-in provider's key comes from when the secrets store has
/// none: the server's environment. Tests pass their own.
pub type EnvLookup = fn(&str) -> Option<String>;

pub fn process_env(var: &str) -> Option<String> {
    std::env::var(var).ok()
}

/// A built-in provider's key: from the secrets blob, else the environment.
fn built_in_key(root: &Value, provider_id: &str, env: EnvLookup) -> Option<String> {
    let (key, var) = match provider_id {
        "huggingface" => (HUGGINGFACE_KEY, "HUGGINGFACE_API_KEY"),
        "gemini" => (GEMINI_KEY, "GEMINI_API_KEY"),
        _ => return None,
    };
    secret_or_env(root, key, var, env)
}

fn secrets_failure(cause: String) -> ProfileSpeechError {
    ProfileSpeechError::Internal(format!("couldn't read the secrets store: {cause}"))
}

/// Lists speech providers and whether each is usable.
///
/// Availability comes from the secrets store. When it can't be read (a
/// locked 1Password, say) the built-ins are listed as unavailable rather
/// than failing the whole list, which the Voice page needs to render.
pub async fn available_voice_providers(state: &AppState) -> ApiResult<Vec<VoiceProviderInfo>> {
    available_voice_providers_with(state, process_env).await
}

/// [`available_voice_providers`] with `env` in place of the process environment.
pub async fn available_voice_providers_with(
    state: &AppState,
    env: EnvLookup,
) -> ApiResult<Vec<VoiceProviderInfo>> {
    let (model_rows, custom_rows, secrets) = tokio::join!(
        list_provider_models(&state.settings),
        list_custom_providers(&state.settings),
        state.secrets.read_root_async(),
    );
    let (model_rows, custom_rows) = (model_rows?, custom_rows?);
    let secrets = secrets.unwrap_or_else(|e| {
        tracing::warn!("[voice] couldn't read the secrets store: {e}");
        Value::Null
    });
    let has = |id| built_in_key(&secrets, id, env).is_some();

    let mut providers = vec![
        // Transcription only: the serverless router refuses every TTS model
        // with "Model not supported by provider hf-inference".
        built_in(
            "huggingface",
            "Hugging Face",
            has("huggingface"),
            vec![SpeechCapability::Stt],
            &model_rows,
        ),
        // Both halves are `generateContent` calls; see `GeminiSpeech`.
        built_in(
            "gemini",
            "Gemini",
            has("gemini"),
            vec![SpeechCapability::Stt, SpeechCapability::Tts],
            &model_rows,
        ),
    ];
    providers.extend(custom_rows.iter().filter(|r| serves_speech(r)).map(|row| {
        let id = format!("{CUSTOM_PROVIDER_PREFIX}{}", row.id);
        // Suggests the models tagged `stt` or `tts`, from saved catalogue
        // entries or else the provider's own model list.
        let (stt_models, tts_models) = speech_models(&id, &model_rows, || row.models.clone());
        VoiceProviderInfo {
            id,
            label: row.name.clone(),
            available: true,
            // An OpenAI-audio server may serve either endpoint or both; which
            // one is only discoverable by asking it, so both are offered.
            capabilities: vec![SpeechCapability::Stt, SpeechCapability::Tts],
            stt_models,
            tts_models,
            custom: Some(true),
        }
    }));
    Ok(providers)
}

/// A speech client and where its server runs.
pub struct ResolvedSpeech {
    pub client: SpeechClient,
    /// True for a custom provider whose base URL is on this machine. Only such
    /// a server may be sent a clip as a path on disk.
    pub loopback: bool,
}

/// The client that talks to a speech provider. A provider that can't be used
/// as named is a 400 naming why; a store that can't be read is a 500.
pub async fn resolve_speech_client(state: &AppState, provider_id: &str) -> ApiResult<SpeechClient> {
    match resolve_speech(state, provider_id).await {
        Ok(speech) => Ok(speech.client),
        Err(ProfileSpeechError::Api(e)) => Err(e),
        Err(ProfileSpeechError::Internal(cause)) => Err(ApiError::internal(cause)),
        Err(ProfileSpeechError::Speech(e)) => Err(ApiError::bad_request(e.to_string())),
    }
}

/// [`resolve_speech_client`], plus whether the provider runs on loopback. Both
/// come from one read of the custom provider's row, so the client and the
/// loopback decision can't disagree. A secrets store that can't be read is an
/// `Internal` error carrying its cause.
pub async fn resolve_speech(
    state: &AppState,
    provider_id: &str,
) -> Result<ResolvedSpeech, ProfileSpeechError> {
    resolve_speech_with(state, provider_id, process_env).await
}

/// [`resolve_speech`] with `env` in place of the process environment.
pub async fn resolve_speech_with(
    state: &AppState,
    provider_id: &str,
    env: EnvLookup,
) -> Result<ResolvedSpeech, ProfileSpeechError> {
    if let Some(id) = provider_id.strip_prefix(CUSTOM_PROVIDER_PREFIX) {
        let (rows, root) = tokio::join!(
            list_custom_providers(&state.settings),
            state.secrets.read_root_async(),
        );
        let Some(row) = rows
            .map_err(ApiError::from)?
            .into_iter()
            .find(|r| r.id == id)
        else {
            return Err(ApiError::bad_request(format!("unknown custom provider: {id}")).into());
        };
        if !serves_speech(&row) {
            return Err(ApiError::bad_request(format!(
                "custom provider {} does not speak the OpenAI audio API",
                row.name
            ))
            .into());
        }
        let secrets = provider_secrets(&root.map_err(secrets_failure)?, &row.id);
        return Ok(ResolvedSpeech {
            loopback: is_loopback_url(&row.base_url),
            client: SpeechClient::OpenAi(custom_speech(&row, secrets)),
        });
    }

    let label = match provider_id {
        "huggingface" => "Hugging Face",
        "gemini" => "Gemini",
        other => {
            return Err(ApiError::bad_request(format!("unknown voice provider: {other}")).into());
        }
    };
    let root = state
        .secrets
        .read_root_async()
        .await
        .map_err(secrets_failure)?;
    let Some(api_key) = built_in_key(&root, provider_id, env) else {
        return Err(ApiError::bad_request(format!("{label} API key not configured")).into());
    };
    let client = if provider_id == "huggingface" {
        SpeechClient::HuggingFace(HuggingFaceSpeech::new(api_key))
    } else {
        SpeechClient::Gemini(GeminiSpeech::new(api_key))
    };
    Ok(ResolvedSpeech {
        client,
        loopback: false,
    })
}
