//! The active embeddings provider's structural config, in the
//! `embeddingsConfig` section of `settings.json`. There is only ever one.
//! Credential values live in the secrets blob, under `embeddingsProvider`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const SETTINGS_KEY: &str = "embeddingsConfig";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingsConfig {
    pub base_url: String,
    pub model: String,
    /// "openai": both a proxy and a local Ollama speak the OpenAI API.
    pub api_kind: String,
    /// The model's output dimension; must equal [`super::EMBED_DIM`].
    pub dimensions: i64,
    pub header_names: Vec<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The active config, or `None` when none is set.
pub async fn get_embeddings_config(
    settings: &SettingsStore,
) -> Result<Option<EmbeddingsConfig>, SectionError> {
    settings.read_section_async(SETTINGS_KEY).await
}

/// Replaces whatever config is stored, keys this build doesn't model
/// included, as the sidecar's parsed body did.
pub async fn upsert_embeddings_config(
    settings: &SettingsStore,
    input: EmbeddingsConfig,
) -> Result<EmbeddingsConfig, SectionError> {
    settings
        .with_section_async(SETTINGS_KEY, move |_: Option<EmbeddingsConfig>| {
            (SectionUpdate::Save(input.clone()), input)
        })
        .await
}

/// Removes the configured provider, reverting to Gemini or the hash
/// embedder. `false` when none was set.
pub async fn delete_embeddings_config(settings: &SettingsStore) -> Result<bool, SectionError> {
    settings
        .with_section_async(SETTINGS_KEY, |current: Option<Value>| {
            (SectionUpdate::Remove, current.is_some())
        })
        .await
}
