//! The storage half of `sidecar/src/llm/`: reading the `providerModels`
//! settings section, and gathering what model resolution needs. The catalogue
//! and resolution logic is in `yarvis-llm`, which reads no storage.
//!
//! A section that doesn't fit `ProviderModelsSection` is an error the caller
//! turns into a 500. Nothing here writes the section, and `with_section`
//! would refuse to save over it.

pub mod routes;

use serde_json::Value;
use yarvis_llm::catalog::{ProviderModelRow, ProviderModelsSection};
use yarvis_llm::registry::{BuiltInSecrets, Endpoints, ProviderContext};

use super::custom_providers::{list_custom_providers, llm_provider};
use crate::custom_providers::provider_secrets;
use crate::error::ApiError;
use crate::secret_blob::{SecretBlob, secret_from_root};
use crate::settings::{SectionError, SettingsStore};

const PROVIDER_MODELS_KEY: &str = "providerModels";

/// Every configured catalogue row, in the order the pickers show them. A
/// missing section is no rows: nothing saved yet, or the startup copy from
/// Postgres hasn't landed.
pub async fn list_provider_models(
    settings: &SettingsStore,
) -> Result<Vec<ProviderModelRow>, SectionError> {
    let section = settings
        .read_section_async::<ProviderModelsSection>(PROVIDER_MODELS_KEY)
        .await?
        .unwrap_or_default();
    Ok(yarvis_llm::catalog::list_provider_models(&section))
}

/// Everything `resolve_model` reads, as saved right now: the built-in
/// providers' keys, the custom providers and their credentials, the saved
/// catalogue, and Bedrock's region and credentials from the environment.
/// Reads the secrets store once. Built-in keys and the Anthropic base URL
/// fall back to the server's environment, as the sidecar's did.
pub async fn provider_context(
    secrets: &SecretBlob,
    settings: &SettingsStore,
) -> Result<ProviderContext, ProviderContextError> {
    provider_context_with(secrets, settings, |var| std::env::var(var).ok()).await
}

/// [`provider_context`] with `env` in place of the process environment for
/// the built-in providers' keys and `ANTHROPIC_BASE_URL`, so a test doesn't
/// depend on the shell it runs in. Bedrock still reads the real environment.
pub async fn provider_context_with(
    secrets: &SecretBlob,
    settings: &SettingsStore,
    env: impl Fn(&str) -> Option<String>,
) -> Result<ProviderContext, ProviderContextError> {
    let (root, rows, model_rows) = tokio::join!(
        secrets.read_root_async(),
        list_custom_providers(settings),
        list_provider_models(settings),
    );
    let root = root.map_err(ProviderContextError::Secrets)?;
    // A row of a kind this build doesn't know can't be resolved, so it is left
    // out and fails as an unknown provider.
    let custom_providers: Vec<_> = rows?
        .iter()
        .filter_map(|row| llm_provider(row).ok())
        .collect();
    let key = |name: &str, var: &str| secret_or_env(&root, name, var, &env);
    Ok(ProviderContext {
        secrets: BuiltInSecrets {
            anthropic_api_key: key("anthropic_api_key", "ANTHROPIC_API_KEY"),
            gemini_api_key: key("gemini_api_key", "GEMINI_API_KEY"),
            cerebras_api_key: key("cerebras_api_key", "CEREBRAS_API_KEY"),
        },
        custom_secrets: custom_providers
            .iter()
            .map(|p| (p.id.clone(), provider_secrets(&root, &p.id)))
            .collect(),
        custom_providers,
        model_rows: model_rows?,
        endpoints: Endpoints {
            anthropic: anthropic_base_url(&env),
            ..Endpoints::default()
        },
        ..ProviderContext::from_env()
    })
}

/// `ANTHROPIC_BASE_URL`, read the way the sidecar's `@ai-sdk/anthropic` read
/// it: one trailing slash dropped, and the bare API origin given its `/v1`.
/// A blank value counts as unset; the SDK refused it at resolve time.
fn anthropic_base_url(env: impl Fn(&str) -> Option<String>) -> String {
    const API_ORIGIN: &str = "https://api.anthropic.com";
    let Some(raw) = env("ANTHROPIC_BASE_URL").filter(|v| !v.trim().is_empty()) else {
        return Endpoints::default().anthropic;
    };
    let url = raw.strip_suffix('/').unwrap_or(&raw);
    if url == API_ORIGIN {
        format!("{API_ORIGIN}/v1")
    } else {
        url.to_string()
    }
}

/// The non-empty value saved under `key` in the secrets blob, else the
/// non-empty environment variable `var`. The sidecar inherited the server's
/// environment and the supervisor set the blob's values over it, so a key
/// set only in the environment still worked.
pub fn secret_or_env(
    root: &Value,
    key: &str,
    var: &str,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    secret_from_root(root, key).or_else(|| env(var).filter(|value| !value.is_empty()))
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderContextError {
    /// The secrets store's own message, for the log.
    #[error("couldn't read the secrets store: {0}")]
    Secrets(String),
    #[error(transparent)]
    Settings(#[from] SectionError),
}

/// Both are 500s. The secrets store's message goes to the log only, and a
/// section error keeps the section's contents out of the body and the log.
impl From<ProviderContextError> for ApiError {
    fn from(error: ProviderContextError) -> Self {
        match error {
            ProviderContextError::Secrets(_) => ApiError::internal(error),
            ProviderContextError::Settings(e) => e.into(),
        }
    }
}
