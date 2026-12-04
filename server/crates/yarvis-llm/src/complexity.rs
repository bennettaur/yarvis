//! Which model backs each complexity tier of internal LLM calls. The config
//! is one plain object under the `complexityModels` settings key; reading and
//! writing it is the caller's.

use serde::{Deserialize, Deserializer, Serialize};

use crate::effort::ReasoningEffort;
use crate::registry::{ProviderContext, default_provider_model};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComplexityTier {
    Low,
    Medium,
    Max,
}

/// A provider/model choice, as every model picker saves it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSelection {
    pub provider: String,
    pub model: String,
    /// Applies only when the model is tagged `reasoning`; `None` means the
    /// provider's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
}

/// Every tier unset is what every surface sees before anything is configured.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ComplexityModelConfig {
    #[serde(default)]
    pub low: Option<ModelSelection>,
    #[serde(default)]
    pub medium: Option<ModelSelection>,
    #[serde(default)]
    pub max: Option<ModelSelection>,
}

/// Tells a field left out of a JSON patch (`None`) from one set to `null`
/// (`Some(None)`).
pub(crate) fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// A partial save from the settings UI, which saves one tier at a time. A
/// tier set to `null` clears it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct ComplexityModelConfigPatch {
    #[serde(default, deserialize_with = "present")]
    pub low: Option<Option<ModelSelection>>,
    #[serde(default, deserialize_with = "present")]
    pub medium: Option<Option<ModelSelection>>,
    #[serde(default, deserialize_with = "present")]
    pub max: Option<Option<ModelSelection>>,
}

impl ComplexityModelConfig {
    pub fn apply(mut self, patch: ComplexityModelConfigPatch) -> Self {
        if let Some(low) = patch.low {
            self.low = low;
        }
        if let Some(medium) = patch.medium {
            self.medium = medium;
        }
        if let Some(max) = patch.max {
            self.max = max;
        }
        self
    }

    pub fn tier(&self, tier: ComplexityTier) -> Option<&ModelSelection> {
        match tier {
            ComplexityTier::Low => self.low.as_ref(),
            ComplexityTier::Medium => self.medium.as_ref(),
            ComplexityTier::Max => self.max.as_ref(),
        }
    }
}

/// The model for a tier, falling back to the default chat model when the
/// tier is unset: the same fallback a specialist with no model of its own
/// uses, so configuring nothing changes nothing.
pub fn resolve_complexity_model(
    ctx: &ProviderContext,
    config: &ComplexityModelConfig,
    tier: ComplexityTier,
) -> Option<ModelSelection> {
    config
        .tier(tier)
        .cloned()
        .or_else(|| default_provider_model(ctx))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selection(provider: &str, model: &str) -> ModelSelection {
        ModelSelection {
            provider: provider.into(),
            model: model.into(),
            effort: None,
        }
    }

    fn no_secrets() -> ProviderContext {
        ProviderContext::new()
    }

    #[test]
    fn answers_all_tiers_unset_before_anything_is_configured() {
        let config: ComplexityModelConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(config, ComplexityModelConfig::default());
    }

    #[test]
    fn saves_one_tier_and_leaves_the_others_unset() {
        let patch: ComplexityModelConfigPatch =
            serde_json::from_str(r#"{"low":{"provider":"cerebras","model":"llama-3.3-70b"}}"#)
                .unwrap();
        let saved = ComplexityModelConfig::default().apply(patch);
        assert_eq!(
            saved,
            ComplexityModelConfig {
                low: Some(selection("cerebras", "llama-3.3-70b")),
                ..ComplexityModelConfig::default()
            }
        );
    }

    #[test]
    fn keeps_a_single_merged_object_across_saves() {
        let config = ComplexityModelConfig::default()
            .apply(ComplexityModelConfigPatch {
                low: Some(Some(selection("cerebras", "llama-3.3-70b"))),
                ..Default::default()
            })
            .apply(ComplexityModelConfigPatch {
                medium: Some(Some(selection("anthropic", "claude-haiku-4-5"))),
                ..Default::default()
            });
        assert_eq!(config.low, Some(selection("cerebras", "llama-3.3-70b")));
        assert_eq!(
            config.medium,
            Some(selection("anthropic", "claude-haiku-4-5"))
        );
    }

    #[test]
    fn clears_a_tier_saved_as_null() {
        let config = ComplexityModelConfig {
            low: Some(selection("cerebras", "llama-3.3-70b")),
            ..Default::default()
        };
        let patch: ComplexityModelConfigPatch = serde_json::from_str(r#"{"low":null}"#).unwrap();
        assert_eq!(config.apply(patch).low, None);
    }

    #[test]
    fn returns_the_configured_tier_verbatim() {
        let config = ComplexityModelConfig {
            low: Some(selection("cerebras", "llama-3.3-70b")),
            ..Default::default()
        };
        assert_eq!(
            resolve_complexity_model(&no_secrets(), &config, ComplexityTier::Low),
            Some(selection("cerebras", "llama-3.3-70b"))
        );
    }

    #[test]
    fn falls_back_to_the_default_chat_model_when_the_tier_is_unset() {
        // Bedrock reports available unconditionally, so with no keys it is
        // the default; the point is that the tier falls back to *that*.
        let ctx = no_secrets();
        let resolved = resolve_complexity_model(
            &ctx,
            &ComplexityModelConfig::default(),
            ComplexityTier::Medium,
        );
        assert_eq!(resolved, default_provider_model(&ctx));
        assert_eq!(resolved.unwrap().provider, "bedrock");
    }
}
