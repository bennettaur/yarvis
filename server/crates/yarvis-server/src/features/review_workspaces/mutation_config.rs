//! How a mutation-testing pass is sized: the Claude Code model and budget of
//! its planning run and of its explanation run, how many mutants it makes, and
//! the longest any one test command may run. Kept under the `mutationTesting`
//! key in `~/.yarvis/settings.json`, like the PR review models, and read at the
//! start of every pass so a change applies to the next.

use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::features::pr::models::budget_or_zero;
use crate::settings::{SectionError, SectionUpdate, SettingsStore};

/// `MUTATION_LIMITS` in `src/lib/pr/mutationTestingConfig.ts` mirrors these limits.
const MAX_MUTANTS_LIMIT: i64 = 30;
const MIN_PLANNING_BUDGET_USD: f64 = 0.1;
const MIN_EXPLANATION_BUDGET_USD: f64 = 0.05;
const MIN_TEST_TIMEOUT_SECONDS: i64 = 30;
const MAX_TEST_TIMEOUT_SECONDS: i64 = 3_600;

pub(crate) const SETTINGS_KEY: &str = "mutationTesting";

/// A Claude Code `--model` value: an alias (`sonnet`, `opus`, `haiku`) or a
/// full model id. It becomes one argv entry, so nothing that could pass for a
/// flag or carry a control character.
static MODEL_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:\[\]-]{0,99}$").expect("valid pattern"));

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationTestingConfig {
    /// `None` runs Claude Code's own default model.
    pub planning_model: Option<String>,
    #[serde(serialize_with = "budget_or_zero")]
    pub planning_budget_usd: Option<f64>,
    pub explanation_model: Option<String>,
    #[serde(serialize_with = "budget_or_zero")]
    pub explanation_budget_usd: Option<f64>,
    pub max_mutants: u32,
    /// A mutant's tests get three times the baseline's time, up to this.
    pub test_timeout_cap_seconds: u64,
}

/// Sonnet rather than Claude Code's default, which may be a pricier model than
/// reading a diff and writing up a few survivors needs. A budget the user sets
/// is shown before a pass starts, not a cap: a run that goes over it still
/// finishes.
impl Default for MutationTestingConfig {
    fn default() -> Self {
        Self {
            planning_model: Some("sonnet".into()),
            planning_budget_usd: None,
            explanation_model: Some("sonnet".into()),
            explanation_budget_usd: None,
            max_mutants: 12,
            test_timeout_cap_seconds: 300,
        }
    }
}

const FIELDS: [&str; 6] = [
    "planningModel",
    "planningBudgetUsd",
    "explanationModel",
    "explanationBudgetUsd",
    "maxMutants",
    "testTimeoutCapSeconds",
];

fn model(value: &Value) -> Result<Option<String>, String> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) => {
            let trimmed = s.trim();
            if MODEL_NAME.is_match(trimmed) {
                Ok(Some(trimmed.to_string()))
            } else {
                Err("not a model name".into())
            }
        }
        _ => Err("expected a string or null".into()),
    }
}

/// A budget, or `None` for 0, which is how a response says there is none.
fn budget_at_least(value: &Value, min: f64) -> Result<Option<f64>, String> {
    match value.as_f64() {
        Some(0.0) => Ok(None),
        Some(n) if n >= min => Ok(Some(n)),
        Some(_) => Err(format!("must be at least {min}")),
        None => Err("expected a number".into()),
    }
}

fn integer_in(value: &Value, min: i64, max: i64) -> Result<i64, String> {
    let n = value.as_f64().ok_or("expected a number")?;
    if n.fract() != 0.0 {
        return Err("expected an integer".into());
    }
    if n < min as f64 || n > max as f64 {
        return Err(format!("must be between {min} and {max}"));
    }
    Ok(n as i64)
}

/// Checks one field and sets it on `config`.
fn apply_field(config: &mut MutationTestingConfig, key: &str, value: &Value) -> Result<(), String> {
    match key {
        "planningModel" => config.planning_model = model(value)?,
        "planningBudgetUsd" => {
            config.planning_budget_usd = budget_at_least(value, MIN_PLANNING_BUDGET_USD)?
        }
        "explanationModel" => config.explanation_model = model(value)?,
        "explanationBudgetUsd" => {
            config.explanation_budget_usd = budget_at_least(value, MIN_EXPLANATION_BUDGET_USD)?
        }
        "maxMutants" => config.max_mutants = integer_in(value, 1, MAX_MUTANTS_LIMIT)? as u32,
        "testTimeoutCapSeconds" => {
            config.test_timeout_cap_seconds =
                integer_in(value, MIN_TEST_TIMEOUT_SECONDS, MAX_TEST_TIMEOUT_SECONDS)? as u64
        }
        _ => return Err("unknown setting".into()),
    }
    Ok(())
}

/// Each stored field that is valid, over the defaults. The file is
/// hand-editable, and a bad value in one field shouldn't reset the others.
fn parse_stored_config(stored: Option<&Value>) -> MutationTestingConfig {
    let mut out = MutationTestingConfig::default();
    let Some(Value::Object(record)) = stored else {
        return out;
    };
    for key in FIELDS {
        if let Some(value) = record.get(key) {
            let mut next = out.clone();
            if apply_field(&mut next, key, value).is_ok() {
                out = next;
            }
        }
    }
    out
}

/// A PATCH body: known fields only, each valid. The error names the field.
pub fn parse_patch(body: &Value) -> Result<Map<String, Value>, String> {
    let Value::Object(fields) = body else {
        return Err("expected an object".into());
    };
    let mut probe = MutationTestingConfig::default();
    for (key, value) in fields {
        if !FIELDS.contains(&key.as_str()) {
            return Err(format!("unrecognized key: {key}"));
        }
        apply_field(&mut probe, key, value).map_err(|e| format!("{key}: {e}"))?;
    }
    Ok(fields.clone())
}

pub async fn get_mutation_testing_config(
    settings: &SettingsStore,
) -> Result<MutationTestingConfig, SectionError> {
    let stored = settings.read_section_async::<Value>(SETTINGS_KEY).await?;
    Ok(parse_stored_config(stored.as_ref()))
}

/// Merges fields [`parse_patch`] accepted onto the stored config and writes
/// the result back.
pub async fn save_mutation_testing_config(
    settings: &SettingsStore,
    patch: Map<String, Value>,
) -> Result<MutationTestingConfig, SectionError> {
    settings
        .with_section_async(SETTINGS_KEY, move |current: Option<Value>| {
            let mut next = parse_stored_config(current.as_ref());
            for (key, value) in &patch {
                // Checked by `parse_patch` already.
                let _ = apply_field(&mut next, key, value);
            }
            let stored = serde_json::to_value(&next).unwrap_or(Value::Null);
            (SectionUpdate::Save(stored), next)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_the_valid_fields_of_a_hand_edited_file_and_defaults_the_rest() {
        let stored = json!({ "planningModel": "-x", "planningBudgetUsd": 3, "maxMutants": "lots" });
        assert_eq!(
            parse_stored_config(Some(&stored)),
            MutationTestingConfig {
                planning_budget_usd: Some(3.0),
                ..MutationTestingConfig::default()
            }
        );
        assert_eq!(
            parse_stored_config(Some(&json!("junk"))),
            MutationTestingConfig::default()
        );
    }

    #[test]
    fn serializes_with_the_sidecars_keys() {
        assert_eq!(
            serde_json::to_value(MutationTestingConfig::default()).unwrap(),
            json!({
                "planningModel": "sonnet",
                "planningBudgetUsd": 0.0,
                "explanationModel": "sonnet",
                "explanationBudgetUsd": 0.0,
                "maxMutants": 12,
                "testTimeoutCapSeconds": 300,
            })
        );
    }
}
