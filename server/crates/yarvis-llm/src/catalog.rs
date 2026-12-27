//! What every surface draws its model list from.
//!
//! A model is not interchangeable with every other model its provider serves:
//! a TTS model has no chat completion to give. Each entry therefore carries
//! what it can do, and pickers filter on that instead of offering one flat
//! list everywhere.
//!
//! The bundled lists are only defaults. Rows in the `providerModels` settings
//! section take over a provider's catalogue the moment the user saves one, so
//! a model released after this build is a settings edit rather than a release.
//! This module holds the pure logic; reading and writing the section is the
//! caller's, which keeps the crate free of storage.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};

/// What a model can be asked to do.
///
/// `Stt` covers any model that turns audio into text, whether a dedicated ASR
/// checkpoint or a multimodal chat model handed an audio part.
///
/// `Decision` marks a model that can answer a yes/no judgement as structured
/// output, such as whether a tool call is safe to run without asking.
///
/// `Reasoning` marks a chat model that takes an effort level. Tag only models
/// whose provider accepts the parameter: one that doesn't can fail the whole
/// call over the extra field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelCapability {
    Chat,
    Stt,
    Tts,
    Vision,
    Embed,
    Decision,
    Reasoning,
}

impl ModelCapability {
    pub const ALL: [ModelCapability; 7] = [
        Self::Chat,
        Self::Stt,
        Self::Tts,
        Self::Vision,
        Self::Embed,
        Self::Decision,
        Self::Reasoning,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Stt => "stt",
            Self::Tts => "tts",
            Self::Vision => "vision",
            Self::Embed => "embed",
            Self::Decision => "decision",
            Self::Reasoning => "reasoning",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == value)
    }
}

/// Reads a capability list, dropping tags this build doesn't recognize. A row
/// saved by a newer build can carry one, and a picker could never match it.
pub fn lenient_capabilities<'de, D>(deserializer: D) -> Result<Vec<ModelCapability>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Vec::<String>::deserialize(deserializer)?;
    Ok(raw
        .iter()
        .filter_map(|c| ModelCapability::parse(c))
        .collect())
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub id: String,
    #[serde(deserialize_with = "lenient_capabilities")]
    pub capabilities: Vec<ModelCapability>,
    /// Estimated history size, in tokens, past which a chat on this model has
    /// its older messages summarized. `None` means the global setting applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at_tokens: Option<u64>,
}

impl ModelInfo {
    pub fn has(&self, capability: ModelCapability) -> bool {
        self.capabilities.contains(&capability)
    }
}

/// One provider's entry in the `providerModels` settings section; the
/// provider id is the map key. Capabilities stay strings so a tag from a
/// newer build survives a save.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelEntry {
    pub model_id: String,
    pub capabilities: Vec<String>,
    pub enabled: bool,
    pub sort_order: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at_tokens: Option<u64>,
}

/// The `providerModels` settings section, keyed by provider id.
pub type ProviderModelsSection = BTreeMap<String, Vec<ProviderModelEntry>>;

/// One configured model, flattened out of the section.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelRow {
    pub provider_id: String,
    #[serde(flatten)]
    pub entry: ProviderModelEntry,
}

pub struct ProviderModelInput {
    pub provider_id: String,
    pub model_id: String,
    pub capabilities: Vec<String>,
    /// Defaults to true.
    pub enabled: Option<bool>,
    /// Defaults to 0.
    pub sort_order: Option<i64>,
    /// `None` keeps whatever is saved, so a client that only edits
    /// capabilities can't drop it. `Some(None)` clears it.
    pub compact_at_tokens: Option<Option<u64>>,
}

fn chat(id: &str, compact_at_tokens: u64, extra: &[ModelCapability]) -> ModelInfo {
    let mut capabilities = vec![ModelCapability::Chat];
    capabilities.extend_from_slice(extra);
    ModelInfo {
        id: id.to_string(),
        capabilities,
        compact_at_tokens: Some(compact_at_tokens),
    }
}

fn only(id: &str, capability: ModelCapability) -> ModelInfo {
    ModelInfo {
        id: id.to_string(),
        capabilities: vec![capability],
        compact_at_tokens: None,
    }
}

/// The bundled defaults for a provider, or an empty list for one with none.
///
/// Each `compact_at_tokens` is a margin under the model's context window as
/// we understand it, not a figure read from the provider.
///
/// Gemini's chat models are tagged `stt` because the same endpoint transcribes
/// an audio part. Its `-tts` models are audio out only and deliberately not
/// tagged `chat`. Claude Haiku 4.5 is not tagged `reasoning`: it predates the
/// effort parameter.
pub fn default_models(provider_id: &str) -> Vec<ModelInfo> {
    use ModelCapability::{Decision, Reasoning, Stt, Tts, Vision};
    match provider_id {
        "anthropic" => vec![
            chat("claude-opus-4-7", 150_000, &[Vision, Reasoning]),
            chat("claude-sonnet-4-6", 150_000, &[Vision, Reasoning]),
            chat("claude-haiku-4-5", 150_000, &[Vision]),
        ],
        "bedrock" => vec![chat(
            "anthropic.claude-sonnet-4-6-v1:0",
            150_000,
            &[Vision, Reasoning],
        )],
        "gemini" => vec![
            chat("gemini-3.5-flash", 800_000, &[Vision, Stt, Reasoning]),
            chat("gemini-3-flash-preview", 800_000, &[Vision, Stt, Reasoning]),
            chat("gemini-3.1-flash-lite", 800_000, &[Vision, Stt, Reasoning]),
            chat("gemini-3.1-pro-preview", 800_000, &[Vision, Stt, Reasoning]),
            only("gemini-2.5-flash-preview-tts", Tts),
            only("gemini-2.5-pro-preview-tts", Tts),
            only("gemini-decision-2", Decision),
            only("gemini-decision-1", Decision),
        ],
        "cerebras" => vec![
            chat("zai-glm-4.6", 50_000, &[]),
            chat("qwen-3-coder-480b", 50_000, &[]),
            chat("gpt-oss-120b", 50_000, &[]),
            chat("llama-3.3-70b", 50_000, &[]),
        ],
        // Transcription only: the serverless router refuses the obvious TTS
        // candidates, so listing one would make a dead configuration look like
        // the default.
        "huggingface" => vec![
            only("openai/whisper-large-v3-turbo", Stt),
            only("openai/whisper-large-v3", Stt),
            only("distil-whisper/distil-large-v3", Stt),
        ],
        _ => Vec::new(),
    }
}

/// Every provider with bundled defaults.
pub const DEFAULT_PROVIDERS: [&str; 5] =
    ["anthropic", "bedrock", "gemini", "cerebras", "huggingface"];

fn row_to_info(row: &ProviderModelRow) -> ModelInfo {
    ModelInfo {
        id: row.entry.model_id.clone(),
        capabilities: row
            .entry
            .capabilities
            .iter()
            .filter_map(|c| ModelCapability::parse(c))
            .collect(),
        compact_at_tokens: row.entry.compact_at_tokens,
    }
}

/// The catalogue a provider should offer: its configured rows when it has
/// any, otherwise `fallback`.
///
/// Configured rows replace the defaults wholesale rather than merging with
/// them. Merging would make a bundled model impossible to remove, which is
/// what a user without access to it needs.
pub fn catalog_for(
    provider_id: &str,
    rows: &[ProviderModelRow],
    fallback: impl FnOnce() -> Vec<ModelInfo>,
) -> Vec<ModelInfo> {
    let mut mine = rows
        .iter()
        .filter(|r| r.provider_id == provider_id)
        .peekable();
    if mine.peek().is_none() {
        return fallback();
    }
    mine.filter(|r| r.entry.enabled).map(row_to_info).collect()
}

/// [`catalog_for`] with the bundled defaults as the fallback.
pub fn catalog_for_builtin(provider_id: &str, rows: &[ProviderModelRow]) -> Vec<ModelInfo> {
    catalog_for(provider_id, rows, || default_models(provider_id))
}

/// Narrows a catalogue to the models that can serve `capability`.
pub fn with_capability(models: Vec<ModelInfo>, capability: ModelCapability) -> Vec<ModelInfo> {
    models.into_iter().filter(|m| m.has(capability)).collect()
}

/// Every configured row, in the order the pickers should show them.
pub fn list_provider_models(section: &ProviderModelsSection) -> Vec<ProviderModelRow> {
    let mut rows: Vec<ProviderModelRow> = section
        .iter()
        .flat_map(|(provider_id, entries)| {
            entries.iter().map(move |entry| ProviderModelRow {
                provider_id: provider_id.clone(),
                entry: entry.clone(),
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        a.provider_id
            .cmp(&b.provider_id)
            .then(a.entry.sort_order.cmp(&b.entry.sort_order))
            .then_with(|| a.entry.model_id.cmp(&b.entry.model_id))
    });
    rows
}

/// Upserts one model. Keyed on (provider, model) rather than a row id so the
/// settings UI can save a model without first looking up whether it exists.
pub fn save_provider_model(
    section: &mut ProviderModelsSection,
    input: ProviderModelInput,
) -> ProviderModelRow {
    let existing = section.entry(input.provider_id.clone()).or_default();
    let index = existing.iter().position(|e| e.model_id == input.model_id);
    let compact_at_tokens = match input.compact_at_tokens {
        Some(value) => value,
        None => index.and_then(|i| existing[i].compact_at_tokens),
    };
    let entry = ProviderModelEntry {
        model_id: input.model_id,
        capabilities: input.capabilities,
        enabled: input.enabled.unwrap_or(true),
        sort_order: input.sort_order.unwrap_or(0),
        compact_at_tokens,
    };
    match index {
        Some(i) => existing[i] = entry.clone(),
        None => existing.push(entry.clone()),
    }
    ProviderModelRow {
        provider_id: input.provider_id,
        entry,
    }
}

/// Removes one model, answering whether it was there.
pub fn delete_provider_model(
    section: &mut ProviderModelsSection,
    provider_id: &str,
    model_id: &str,
) -> bool {
    let Some(entries) = section.get_mut(provider_id) else {
        return false;
    };
    let before = entries.len();
    entries.retain(|e| e.model_id != model_id);
    entries.len() != before
}

/// Drops every entry for a provider, returning it to the bundled defaults.
/// Answers how many entries were removed.
pub fn reset_provider_models(section: &mut ProviderModelsSection, provider_id: &str) -> usize {
    section
        .get_mut(provider_id)
        .map(|entries| std::mem::take(entries).len())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bounds on a model's `compactAtTokens`.
    const MIN_COMPACT_AT_TOKENS: u64 = 10_000;
    const MAX_COMPACT_AT_TOKENS: u64 = 2_000_000;

    fn row(provider_id: &str, model_id: &str) -> ProviderModelRow {
        ProviderModelRow {
            provider_id: provider_id.into(),
            entry: ProviderModelEntry {
                model_id: model_id.into(),
                capabilities: vec!["chat".into()],
                enabled: true,
                sort_order: 0,
                compact_at_tokens: None,
            },
        }
    }

    fn info(id: &str, capabilities: &[ModelCapability]) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            capabilities: capabilities.to_vec(),
            compact_at_tokens: None,
        }
    }

    fn input(provider_id: &str, model_id: &str) -> ProviderModelInput {
        ProviderModelInput {
            provider_id: provider_id.into(),
            model_id: model_id.into(),
            capabilities: vec!["chat".into()],
            enabled: None,
            sort_order: None,
            compact_at_tokens: None,
        }
    }

    #[test]
    fn falls_back_to_the_bundled_defaults_when_a_provider_has_no_rows() {
        assert_eq!(catalog_for_builtin("gemini", &[]), default_models("gemini"));
    }

    #[test]
    fn replaces_the_defaults_rather_than_merging() {
        assert_eq!(
            catalog_for_builtin("gemini", &[row("gemini", "only-this")]),
            vec![info("only-this", &[ModelCapability::Chat])]
        );
    }

    #[test]
    fn carries_a_saved_compaction_threshold_and_omits_it_when_unset() {
        let mut a = row("gemini", "a");
        a.entry.compact_at_tokens = Some(90_000);
        let catalog = catalog_for_builtin("gemini", &[a, row("gemini", "b")]);
        assert_eq!(catalog[0].compact_at_tokens, Some(90_000));
        assert_eq!(catalog[1].compact_at_tokens, None);
    }

    #[test]
    fn ignores_rows_belonging_to_another_provider() {
        assert_eq!(
            catalog_for_builtin("gemini", &[row("anthropic", "x")]),
            default_models("gemini")
        );
    }

    #[test]
    fn leaves_out_disabled_rows() {
        let mut off = row("gemini", "off");
        off.entry.enabled = false;
        let ids: Vec<_> = catalog_for_builtin("gemini", &[row("gemini", "on"), off])
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, ["on"]);
    }

    #[test]
    fn drops_capability_tags_this_build_cannot_act_on() {
        let mut r = row("gemini", "m");
        r.entry.capabilities = vec!["chat".into(), "telepathy".into()];
        assert_eq!(
            catalog_for_builtin("gemini", &[r])[0].capabilities,
            [ModelCapability::Chat]
        );
        let parsed: ModelInfo =
            serde_json::from_str(r#"{"id":"m","capabilities":["chat","telepathy"]}"#).unwrap();
        assert_eq!(parsed.capabilities, [ModelCapability::Chat]);
    }

    #[test]
    fn uses_the_given_fallback_for_a_provider_with_no_bundled_defaults() {
        let fallback = vec![info("gpt-4o", &[ModelCapability::Chat])];
        assert_eq!(
            catalog_for("custom:abc", &[], || fallback.clone()),
            fallback
        );
    }

    #[test]
    fn with_capability_keeps_only_the_models_that_serve_it() {
        let models = vec![
            info("flash", &[ModelCapability::Chat, ModelCapability::Stt]),
            info("flash-tts", &[ModelCapability::Tts]),
        ];
        let ids = |c| -> Vec<String> {
            with_capability(models.clone(), c)
                .into_iter()
                .map(|m| m.id)
                .collect()
        };
        assert_eq!(ids(ModelCapability::Chat), ["flash"]);
        assert_eq!(ids(ModelCapability::Tts), ["flash-tts"]);
        assert_eq!(ids(ModelCapability::Stt), ["flash"]);
    }

    #[test]
    fn every_bundled_chat_model_has_a_threshold_within_range() {
        let chat_models: Vec<ModelInfo> = DEFAULT_PROVIDERS
            .iter()
            .flat_map(|p| default_models(p))
            .filter(|m| m.has(ModelCapability::Chat))
            .collect();
        assert!(!chat_models.is_empty());
        for model in chat_models {
            let threshold = model.compact_at_tokens.unwrap();
            assert!((MIN_COMPACT_AT_TOKENS..=MAX_COMPACT_AT_TOKENS).contains(&threshold));
        }
    }

    #[test]
    fn never_tags_a_text_to_speech_model_as_chat() {
        for model in DEFAULT_PROVIDERS.iter().flat_map(|p| default_models(p)) {
            assert!(!(model.has(ModelCapability::Tts) && model.has(ModelCapability::Chat)));
        }
    }

    #[test]
    fn lists_no_models_initially() {
        assert!(list_provider_models(&ProviderModelsSection::new()).is_empty());
    }

    #[test]
    fn saves_a_model_with_the_given_fields() {
        let mut section = ProviderModelsSection::new();
        let saved = save_provider_model(
            &mut section,
            ProviderModelInput {
                capabilities: vec!["chat".into(), "vision".into()],
                enabled: Some(false),
                sort_order: Some(5),
                ..input("gemini", "gemini-3.5-flash")
            },
        );
        assert_eq!(
            serde_json::to_value(&saved).unwrap(),
            serde_json::json!({
                "providerId": "gemini",
                "modelId": "gemini-3.5-flash",
                "capabilities": ["chat", "vision"],
                "enabled": false,
                "sortOrder": 5,
            })
        );
        assert_eq!(list_provider_models(&section), [saved]);
    }

    #[test]
    fn stores_a_compaction_threshold_and_clears_it_when_saved_as_null() {
        let mut section = ProviderModelsSection::new();
        let saved = save_provider_model(
            &mut section,
            ProviderModelInput {
                compact_at_tokens: Some(Some(120_000)),
                ..input("anthropic", "m")
            },
        );
        assert_eq!(saved.entry.compact_at_tokens, Some(120_000));
        let cleared = save_provider_model(
            &mut section,
            ProviderModelInput {
                compact_at_tokens: Some(None),
                ..input("anthropic", "m")
            },
        );
        assert_eq!(cleared.entry.compact_at_tokens, None);
        assert_eq!(
            list_provider_models(&section)[0].entry.compact_at_tokens,
            None
        );
    }

    #[test]
    fn keeps_a_saved_threshold_when_a_later_save_leaves_it_out() {
        let mut section = ProviderModelsSection::new();
        save_provider_model(
            &mut section,
            ProviderModelInput {
                compact_at_tokens: Some(Some(120_000)),
                ..input("anthropic", "m")
            },
        );
        let resaved = save_provider_model(
            &mut section,
            ProviderModelInput {
                capabilities: vec!["chat".into(), "vision".into()],
                ..input("anthropic", "m")
            },
        );
        assert_eq!(resaved.entry.compact_at_tokens, Some(120_000));
    }

    #[test]
    fn defaults_enabled_to_true_and_sort_order_to_zero() {
        let saved = save_provider_model(
            &mut ProviderModelsSection::new(),
            input("gemini", "gemini-3.5-flash"),
        );
        assert!(saved.entry.enabled);
        assert_eq!(saved.entry.sort_order, 0);
    }

    #[test]
    fn replaces_the_existing_entry_in_place() {
        let mut section = ProviderModelsSection::new();
        save_provider_model(
            &mut section,
            ProviderModelInput {
                sort_order: Some(1),
                ..input("gemini", "m")
            },
        );
        save_provider_model(
            &mut section,
            ProviderModelInput {
                capabilities: vec!["chat".into(), "vision".into()],
                sort_order: Some(2),
                ..input("gemini", "m")
            },
        );
        let rows = list_provider_models(&section);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].entry.capabilities, ["chat", "vision"]);
        assert_eq!(rows[0].entry.sort_order, 2);
    }

    #[test]
    fn orders_by_provider_then_sort_order_then_model() {
        let mut section = ProviderModelsSection::new();
        for (provider, model, order) in [
            ("gemini", "b", 1),
            ("anthropic", "z", 0),
            ("gemini", "a", 1),
            ("gemini", "c", 0),
        ] {
            save_provider_model(
                &mut section,
                ProviderModelInput {
                    sort_order: Some(order),
                    ..input(provider, model)
                },
            );
        }
        let order: Vec<_> = list_provider_models(&section)
            .into_iter()
            .map(|r| (r.provider_id, r.entry.model_id))
            .collect();
        let expected: Vec<(String, String)> = [
            ("anthropic", "z"),
            ("gemini", "c"),
            ("gemini", "a"),
            ("gemini", "b"),
        ]
        .iter()
        .map(|(p, m)| (p.to_string(), m.to_string()))
        .collect();
        assert_eq!(order, expected);
    }

    #[test]
    fn deletes_only_the_matching_entry() {
        let mut section = ProviderModelsSection::new();
        save_provider_model(&mut section, input("gemini", "keep"));
        save_provider_model(&mut section, input("gemini", "drop"));
        assert!(delete_provider_model(&mut section, "gemini", "drop"));
        let ids: Vec<_> = list_provider_models(&section)
            .into_iter()
            .map(|r| r.entry.model_id)
            .collect();
        assert_eq!(ids, ["keep"]);
        assert!(!delete_provider_model(&mut section, "gemini", "nope"));
    }

    #[test]
    fn reset_clears_a_provider_and_reports_how_many_were_removed() {
        let mut section = ProviderModelsSection::new();
        save_provider_model(&mut section, input("gemini", "a"));
        save_provider_model(&mut section, input("gemini", "b"));
        save_provider_model(&mut section, input("anthropic", "c"));
        assert_eq!(reset_provider_models(&mut section, "gemini"), 2);
        let ids: Vec<_> = list_provider_models(&section)
            .into_iter()
            .map(|r| r.entry.model_id)
            .collect();
        assert_eq!(ids, ["c"]);
        assert_eq!(reset_provider_models(&mut section, "nobody"), 0);
    }

    #[test]
    fn reads_the_section_as_the_sidecar_writes_it() {
        let section: ProviderModelsSection = serde_json::from_str(
            r#"{"gemini":[{"modelId":"m","capabilities":["chat"],"enabled":true,"sortOrder":0,"compactAtTokens":5000}]}"#,
        )
        .unwrap();
        assert_eq!(
            list_provider_models(&section)[0].entry.compact_at_tokens,
            Some(5000)
        );
    }
}
