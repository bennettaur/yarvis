//! Which model backs each PR review feature, and how the verification report
//! and the "What's changed" summary run. Each is one plain object in
//! `~/.yarvis/settings.json`: `prModels`, `prVerification` and `prRereview`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};
use yarvis_llm::complexity::ModelSelection;
use yarvis_llm::registry::{ProviderContext, default_provider_model};

use crate::harness;
use crate::settings::{SectionError, SectionUpdate, SettingsStore};

/// `guide` writes the guided review (the tour); `ask` answers line questions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrModelFeature {
    Guide,
    Ask,
}

/// Unset features fall back to the default chat model.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PrModelConfig {
    #[serde(default)]
    pub guide: Option<ModelSelection>,
    #[serde(default)]
    pub ask: Option<ModelSelection>,
}

impl PrModelConfig {
    fn get(&self, feature: PrModelFeature) -> Option<&ModelSelection> {
        match feature {
            PrModelFeature::Guide => self.guide.as_ref(),
            PrModelFeature::Ask => self.ask.as_ref(),
        }
    }
}

/// A save from the settings UI, which saves one feature at a time. `Some(None)`
/// clears a feature back to the default chat model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PrModelConfigPatch {
    pub guide: Option<Option<ModelSelection>>,
    pub ask: Option<Option<ModelSelection>>,
}

const SETTINGS_KEY: &str = "prModels";

pub async fn get_pr_model_config(settings: &SettingsStore) -> Result<PrModelConfig, SectionError> {
    Ok(settings
        .read_section_async::<PrModelConfig>(SETTINGS_KEY)
        .await?
        .unwrap_or_default())
}

pub async fn save_pr_model_config(
    settings: &SettingsStore,
    input: PrModelConfigPatch,
) -> Result<PrModelConfig, SectionError> {
    settings
        .with_section_async(SETTINGS_KEY, move |current: Option<PrModelConfig>| {
            let mut next = current.unwrap_or_default();
            if let Some(guide) = input.guide {
                next.guide = guide;
            }
            if let Some(ask) = input.ask {
                next.ask = ask;
            }
            (SectionUpdate::Save(next.clone()), next)
        })
        .await
}

/// The provider/model for a feature, or the default chat model when it is unset.
pub async fn resolve_pr_model(
    settings: &SettingsStore,
    ctx: &ProviderContext,
    feature: PrModelFeature,
) -> Result<Option<ModelSelection>, SectionError> {
    let stored = get_pr_model_config(settings).await?;
    Ok(stored
        .get(feature)
        .cloned()
        .or_else(|| default_provider_model(ctx)))
}

/// The Claude Code model aliases a verification run takes. On an OpenCode or
/// Pi harness each one is a tier that `harness_models` maps to that CLI's own
/// model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VerificationModel {
    Sonnet,
    Opus,
    Haiku,
}

impl VerificationModel {
    pub const ALL: [Self; 3] = [Self::Sonnet, Self::Opus, Self::Haiku];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sonnet => "sonnet",
            Self::Opus => "opus",
            Self::Haiku => "haiku",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == value)
    }
}

/// Claude Code's `--effort` levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClaudeEffort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ClaudeEffort {
    pub const ALL: [Self; 5] = [Self::Low, Self::Medium, Self::High, Self::Xhigh, Self::Max];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == value)
    }
}

/// A model and effort for a run; either left out means "whatever applies otherwise".
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunChoice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<VerificationModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ClaudeEffort>,
}

impl RunChoice {
    fn is_empty(&self) -> bool {
        self.model.is_none() && self.effort.is_none()
    }
}

/// `VERIFICATION_BUDGET_MIN_USD` in `src/lib/pr/models.ts` mirrors this.
pub const VERIFICATION_BUDGET_MIN_USD: f64 = 0.25;

pub fn valid_budget(budget: f64) -> bool {
    budget.is_finite() && budget >= VERIFICATION_BUDGET_MIN_USD
}

/// Writes no budget as 0, in responses and in settings.json. Mac builds that
/// decode a budget as a required number fail on a null or a missing field, and
/// 0 is below every budget's minimum, so it can't be one the user set.
pub fn budget_or_zero<S: Serializer>(budget: &Option<f64>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_f64(budget.unwrap_or(0.0))
}

/// Nothing is over a budget the user hasn't set.
pub fn over_budget(estimated_cost_usd: f64, budget: Option<f64>) -> bool {
    budget.is_some_and(|b| estimated_cost_usd > b)
}

/// An OpenCode or Pi model, `provider/model`. The effort rides on the model:
/// OpenCode takes a `#variant`, Pi a `:thinking` level (`provider/model:high`).
/// `HARNESS_MODEL_PATTERN` in `src/lib/pr/models.ts` mirrors it.
static HARNESS_MODEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]*/[^\s#]+(#[A-Za-z0-9_.-]+)?$").unwrap()
});

pub fn valid_harness_model(model: &str) -> bool {
    model.encode_utf16().count() <= 200 && HARNESS_MODEL.is_match(model)
}

/// Whether `model` is written the way a harness of `kind` takes it: Pi has no
/// `#variant`, so a `#` would be read as part of the model's id.
/// `modelFitsHarness` in `src/lib/pr/models.ts` mirrors it.
pub fn model_fits_harness(kind: &str, model: &str) -> bool {
    kind != "pi" || !model.contains('#')
}

/// The model one OpenCode or Pi harness runs for each tier, keyed by tier.
pub type HarnessModels = BTreeMap<VerificationModel, String>;

/// The budget is a warning threshold, not a cap: a run estimated over it asks
/// the user first. It keeps the name `maxBudgetUsd` because that is the
/// stored settings key.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationRunConfig {
    #[serde(serialize_with = "budget_or_zero")]
    pub max_budget_usd: Option<f64>,
    /// Overrides by section name. The route checks the names; one stored by
    /// hand that names no section is never read.
    pub sections: BTreeMap<String, RunChoice>,
    /// The agent harness the checks run with, by id; `None` is the built-in
    /// agent. The settings route checks it is a Claude Code, OpenCode or Pi
    /// harness on save, and the core checks again at run time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    pub harness_models: BTreeMap<String, HarnessModels>,
    pub second_opinion: SecondOpinionConfig,
    /// Start a report for a PR a coding session links from its workspace, when
    /// the commit has none yet.
    pub start_on_link: bool,
}

/// The check that challenges the others' findings. Its model and effort are
/// its section's override, like any check's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SecondOpinionConfig {
    /// On unless the user switched it off.
    pub enabled: bool,
    /// The harness it runs with, by id; `None` uses the checks' own.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
}

impl Default for SecondOpinionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            harness: None,
        }
    }
}

pub(crate) const VERIFICATION_SETTINGS_KEY: &str = "prVerification";

/// These sections are read leniently as JSON, so they are written back as JSON too.
fn as_section(config: &impl Serialize) -> Value {
    serde_json::to_value(config).expect("a plain config always serializes")
}

fn object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

/// Each stored override's fields that still validate, with empty overrides dropped.
fn sections_from(stored: Option<&Value>) -> BTreeMap<String, RunChoice> {
    let Some(stored) = object(stored) else {
        return BTreeMap::new();
    };
    stored
        .iter()
        .filter_map(|(section, value)| {
            let field = |name: &str| value.get(name).and_then(Value::as_str);
            let choice = RunChoice {
                model: field("model").and_then(VerificationModel::parse),
                effort: field("effort").and_then(ClaudeEffort::parse),
            };
            (!choice.is_empty()).then(|| (section.clone(), choice))
        })
        .collect()
}

/// Each stored harness's tiers that still validate, with empty entries dropped.
fn harness_models_from(stored: Option<&Value>) -> BTreeMap<String, HarnessModels> {
    let Some(stored) = object(stored) else {
        return BTreeMap::new();
    };
    stored
        .iter()
        .filter(|(id, _)| harness::is_valid_id(id))
        .filter_map(|(id, value)| {
            let tiers: HarnessModels = VerificationModel::ALL
                .into_iter()
                .filter_map(|tier| {
                    let model = value.get(tier.as_str())?.as_str()?;
                    valid_harness_model(model).then(|| (tier, model.to_string()))
                })
                .collect();
            (!tiers.is_empty()).then(|| (id.clone(), tiers))
        })
        .collect()
}

/// Whether the user switched the second opinion on or off, or `None` when they never did.
fn second_opinion_switch(stored: Option<&Value>) -> Option<bool> {
    stored?.get("secondOpinion")?.get("enabled")?.as_bool()
}

/// The stored settings over the defaults. A field that no longer validates (a
/// hand edit, an alias since dropped) falls back to its default rather than
/// failing every run. A `model` stored before sections had their own is ignored.
fn verification_config_from(stored: Option<&Value>) -> VerificationRunConfig {
    let field = |name: &str| stored.and_then(|s| s.get(name));
    let harness_id = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .filter(|id| harness::is_valid_id(id))
            .map(str::to_string)
    };
    let second_opinion = field("secondOpinion");
    VerificationRunConfig {
        max_budget_usd: field("maxBudgetUsd")
            .and_then(Value::as_f64)
            .filter(|b| valid_budget(*b)),
        sections: sections_from(field("sections")),
        harness: harness_id(field("harness")),
        harness_models: harness_models_from(field("harnessModels")),
        second_opinion: SecondOpinionConfig {
            enabled: second_opinion_switch(stored)
                .unwrap_or(SecondOpinionConfig::default().enabled),
            harness: harness_id(second_opinion.and_then(|s| s.get("harness"))),
        },
        start_on_link: field("startOnLink")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    }
}

pub async fn get_verification_run_config(
    settings: &SettingsStore,
) -> Result<VerificationRunConfig, SectionError> {
    let stored = settings
        .read_section_async::<Value>(VERIFICATION_SETTINGS_KEY)
        .await?;
    Ok(verification_config_from(stored.as_ref()))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VerificationRunConfigPatch {
    /// `Some(None)` goes back to no budget.
    pub max_budget_usd: Option<Option<f64>>,
    /// Replaces each named section's override; an empty one puts the section
    /// back on its default.
    pub sections: Option<BTreeMap<String, RunChoice>>,
    /// `Some(None)` goes back to the built-in agent.
    pub harness: Option<Option<String>>,
    /// Replaces each named harness's tiers; `None` (or no tiers) clears them.
    pub harness_models: Option<BTreeMap<String, Option<HarnessModels>>>,
    pub second_opinion_enabled: Option<bool>,
    /// `Some(None)` goes back to the checks' harness.
    pub second_opinion_harness: Option<Option<String>>,
    pub start_on_link: Option<bool>,
}

/// Merges the given fields onto the stored settings and writes them back.
pub async fn save_verification_run_config(
    settings: &SettingsStore,
    input: VerificationRunConfigPatch,
) -> Result<VerificationRunConfig, SectionError> {
    settings
        .with_section_async(VERIFICATION_SETTINGS_KEY, move |current: Option<Value>| {
            let mut next = verification_config_from(current.as_ref());
            if let Some(budget) = input.max_budget_usd {
                next.max_budget_usd = budget;
            }
            for (section, choice) in input.sections.into_iter().flatten() {
                if choice.is_empty() {
                    next.sections.remove(&section);
                } else {
                    next.sections.insert(section, choice);
                }
            }
            if let Some(harness) = input.harness {
                next.harness = harness;
            }
            for (id, tiers) in input.harness_models.into_iter().flatten() {
                match tiers.filter(|t| !t.is_empty()) {
                    Some(tiers) => next.harness_models.insert(id, tiers),
                    None => next.harness_models.remove(&id),
                };
            }
            if let Some(enabled) = input.second_opinion_enabled {
                next.second_opinion.enabled = enabled;
            }
            if let Some(harness) = input.second_opinion_harness {
                next.second_opinion.harness = harness;
            }
            if let Some(start) = input.start_on_link {
                next.start_on_link = start;
            }
            let mut section = as_section(&next);
            // Saving another setting mustn't store the default as the user's own choice.
            if input
                .second_opinion_enabled
                .or(second_opinion_switch(current.as_ref()))
                .is_none()
                && let Some(second) = section["secondOpinion"].as_object_mut()
            {
                second.remove("enabled");
            }
            (SectionUpdate::Save(section), next)
        })
        .await
}

/// The "What's changed" re-review summary also runs on Claude Code, with its
/// own budget since it reads far less than a verification report.
/// `auto_start` runs it when the "Since last review" tab opens on a range it
/// hasn't summarised, instead of waiting for the button.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RereviewRunConfig {
    pub model: VerificationModel,
    #[serde(serialize_with = "budget_or_zero")]
    pub max_budget_usd: Option<f64>,
    pub auto_start: bool,
}

pub const DEFAULT_REREVIEW_RUN_CONFIG: RereviewRunConfig = RereviewRunConfig {
    model: VerificationModel::Sonnet,
    max_budget_usd: None,
    auto_start: false,
};

pub(crate) const REREVIEW_SETTINGS_KEY: &str = "prRereview";

fn rereview_config_from(stored: Option<&Value>) -> RereviewRunConfig {
    let field = |name: &str| stored.and_then(|s| s.get(name));
    let d = DEFAULT_REREVIEW_RUN_CONFIG;
    RereviewRunConfig {
        model: field("model")
            .and_then(Value::as_str)
            .and_then(VerificationModel::parse)
            .unwrap_or(d.model),
        max_budget_usd: field("maxBudgetUsd")
            .and_then(Value::as_f64)
            .filter(|b| valid_budget(*b)),
        auto_start: field("autoStart")
            .and_then(Value::as_bool)
            .unwrap_or(d.auto_start),
    }
}

pub async fn get_rereview_run_config(
    settings: &SettingsStore,
) -> Result<RereviewRunConfig, SectionError> {
    let stored = settings
        .read_section_async::<Value>(REREVIEW_SETTINGS_KEY)
        .await?;
    Ok(rereview_config_from(stored.as_ref()))
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RereviewRunConfigPatch {
    pub model: Option<VerificationModel>,
    /// `Some(None)` goes back to no budget.
    pub max_budget_usd: Option<Option<f64>>,
    pub auto_start: Option<bool>,
}

/// Merges the given fields onto the stored settings and writes them back.
pub async fn save_rereview_run_config(
    settings: &SettingsStore,
    input: RereviewRunConfigPatch,
) -> Result<RereviewRunConfig, SectionError> {
    settings
        .with_section_async(REREVIEW_SETTINGS_KEY, move |current: Option<Value>| {
            let before = rereview_config_from(current.as_ref());
            let next = RereviewRunConfig {
                model: input.model.unwrap_or(before.model),
                max_budget_usd: input.max_budget_usd.unwrap_or(before.max_budget_usd),
                auto_start: input.auto_start.unwrap_or(before.auto_start),
            };
            (SectionUpdate::Save(as_section(&next)), next)
        })
        .await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn reads_hand_edited_verification_settings_leniently() {
        let config = verification_config_from(Some(&json!({
            "model": "opus",
            "maxBudgetUsd": 3,
            "sections": {
                "risk": { "model": "gpt-4" },
                "comments": { "effort": "high" },
                "malice": { "model": "opus", "effort": "extreme" },
            },
            "harness": "Bad Id!",
            "harnessModels": { "oc": { "opus": "a/b", "ultra": "c/d" }, "Bad Id!": { "opus": "a/b" } },
        })));
        assert_eq!(config.max_budget_usd, Some(3.0));
        let no_budget = verification_config_from(Some(&json!({ "maxBudgetUsd": 0 })));
        assert_eq!(no_budget.max_budget_usd, None);
        assert_eq!(
            serde_json::to_value(&config.sections).unwrap(),
            json!({ "comments": { "effort": "high" }, "malice": { "model": "opus" } })
        );
        assert_eq!(config.harness, None);
        assert_eq!(
            serde_json::to_value(&config.harness_models).unwrap(),
            json!({ "oc": { "opus": "a/b" } })
        );
        assert_eq!(
            verification_config_from(Some(&json!({ "sections": "x" }))).sections,
            BTreeMap::new()
        );
    }

    #[test]
    fn a_harness_model_is_provider_slash_model_with_an_optional_variant() {
        for good in [
            "anthropic/claude-opus-5-5#high",
            "opencode/big-pickle",
            "openrouter/x/y",
            "anthropic/x:high",
        ] {
            assert!(valid_harness_model(good), "{good}");
        }
        for bad in ["sonnet", "--model=x/y", "a/b c", "a/b#c d", ""] {
            assert!(!valid_harness_model(bad), "{bad}");
        }
        assert!(!model_fits_harness("pi", "anthropic/x#high"));
        assert!(model_fits_harness("opencode", "anthropic/x#high"));
    }
}
