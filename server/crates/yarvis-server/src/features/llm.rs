//! The storage half of model resolution: reading the `providerModels`
//! settings section, and gathering what resolution needs. The catalogue
//! and resolution logic is in `yarvis-llm`, which reads no storage.
//!
//! A section that doesn't fit its type is an error the caller turns into a
//! 500, and `with_section` refuses to save over one.

pub mod routes;

use serde_json::Value;
use yarvis_llm::catalog::{
    ModelInfo, ProviderModelInput, ProviderModelRow, ProviderModelsSection, delete_provider_model,
    reset_provider_models, save_provider_model,
};
use yarvis_llm::complexity::{ComplexityModelConfig, ComplexityModelConfigPatch};
use yarvis_llm::decision::{DecisionModelConfig, DecisionModelConfigPatch};
use yarvis_llm::registry::{BuiltInSecrets, Endpoints, ProviderContext};

use super::custom_providers::{list_custom_providers, llm_provider};
use crate::custom_providers::provider_secrets;
use crate::error::ApiError;
use crate::secret_blob::{SecretBlob, secret_from_root};
use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const PROVIDER_MODELS_KEY: &str = "providerModels";
const DECISION_MODEL_KEY: &str = "decisionModel";
const COMPLEXITY_MODELS_KEY: &str = "complexityModels";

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
/// fall back to the server's environment.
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

/// `ANTHROPIC_BASE_URL`, read the way `@ai-sdk/anthropic` reads it: one
/// trailing slash dropped, and the bare API origin given its `/v1`. A blank
/// value counts as unset; the SDK refused it at resolve time.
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
/// non-empty environment variable `var`, so a key set only in the environment
/// still works.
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

/// The decision model and the features that use it, with a missing field at
/// its default.
pub async fn get_decision_model_config(
    settings: &SettingsStore,
) -> Result<DecisionModelConfig, SectionError> {
    Ok(settings
        .read_section_async::<DecisionModelConfig>(DECISION_MODEL_KEY)
        .await?
        .unwrap_or_default())
}

/// Applies `patch` to the stored config and saves the result.
pub async fn save_decision_model_config(
    settings: &SettingsStore,
    patch: DecisionModelConfigPatch,
) -> Result<DecisionModelConfig, SectionError> {
    settings
        .with_section_async::<DecisionModelConfig, _, _>(DECISION_MODEL_KEY, move |current| {
            let next = current.unwrap_or_default().apply(patch);
            (SectionUpdate::Save(next.clone()), next)
        })
        .await
}

/// Upserts one catalogue model and answers the row as saved.
pub async fn save_catalog_model(
    settings: &SettingsStore,
    input: ProviderModelInput,
) -> Result<ProviderModelRow, SectionError> {
    settings
        .with_section_async::<ProviderModelsSection, _, _>(PROVIDER_MODELS_KEY, move |current| {
            let mut section = current.unwrap_or_default();
            let row = save_provider_model(&mut section, input);
            (SectionUpdate::Save(section), row)
        })
        .await
}

/// Adds `models` to the provider's catalogue rows, if it has any. Saved rows
/// replace a custom provider's own list, so a model added to the provider
/// later would otherwise be neither listed nor offered.
pub async fn extend_saved_catalog(
    settings: &SettingsStore,
    provider_id: String,
    models: Vec<ModelInfo>,
) -> Result<(), SectionError> {
    // Leaves a rename or a URL edit independent of the catalogue section.
    if models.is_empty() {
        return Ok(());
    }
    settings
        .with_section_async::<ProviderModelsSection, _, _>(PROVIDER_MODELS_KEY, move |current| {
            let mut section = current.unwrap_or_default();
            let rows = section.get(&provider_id).map_or(&[][..], Vec::as_slice);
            if rows.is_empty() {
                return (SectionUpdate::Keep, ());
            }
            let first_order = rows.iter().map(|r| r.sort_order).max().unwrap_or(0) + 1;
            let missing: Vec<ModelInfo> = models
                .into_iter()
                .filter(|m| rows.iter().all(|r| r.model_id != m.id))
                .collect();
            if missing.is_empty() {
                return (SectionUpdate::Keep, ());
            }
            for (model, sort_order) in missing.into_iter().zip(first_order..) {
                save_provider_model(
                    &mut section,
                    ProviderModelInput {
                        provider_id: provider_id.clone(),
                        model_id: model.id,
                        capabilities: model
                            .capabilities
                            .iter()
                            .map(|c| c.as_str().to_string())
                            .collect(),
                        enabled: None,
                        sort_order: Some(sort_order),
                        compact_at_tokens: None,
                    },
                );
            }
            (SectionUpdate::Save(section), ())
        })
        .await
}

/// Removes one catalogue model, answering whether it was there.
pub async fn delete_catalog_model(
    settings: &SettingsStore,
    provider_id: String,
    model_id: String,
) -> Result<bool, SectionError> {
    settings
        .with_section_async::<ProviderModelsSection, _, _>(PROVIDER_MODELS_KEY, move |current| {
            let mut section = current.unwrap_or_default();
            if delete_provider_model(&mut section, &provider_id, &model_id) {
                (SectionUpdate::Save(section), true)
            } else {
                (SectionUpdate::Keep, false)
            }
        })
        .await
}

/// Clears a provider's catalogue rows, returning it to its defaults. Answers
/// how many rows were removed.
pub async fn reset_catalog_provider(
    settings: &SettingsStore,
    provider_id: String,
) -> Result<usize, SectionError> {
    settings
        .with_section_async::<ProviderModelsSection, _, _>(PROVIDER_MODELS_KEY, move |current| {
            let mut section = current.unwrap_or_default();
            match reset_provider_models(&mut section, &provider_id) {
                0 => (SectionUpdate::Keep, 0),
                removed => (SectionUpdate::Save(section), removed),
            }
        })
        .await
}

/// Which model backs each complexity tier, with an unsaved tier unset.
pub async fn get_complexity_model_config(
    settings: &SettingsStore,
) -> Result<ComplexityModelConfig, SectionError> {
    Ok(settings
        .read_section_async::<ComplexityModelConfig>(COMPLEXITY_MODELS_KEY)
        .await?
        .unwrap_or_default())
}

/// Applies `patch` to the stored tiers and saves the result.
pub async fn save_complexity_model_config(
    settings: &SettingsStore,
    patch: ComplexityModelConfigPatch,
) -> Result<ComplexityModelConfig, SectionError> {
    settings
        .with_section_async::<ComplexityModelConfig, _, _>(COMPLEXITY_MODELS_KEY, move |current| {
            let next = current.unwrap_or_default().apply(patch);
            (SectionUpdate::Save(next.clone()), next)
        })
        .await
}
