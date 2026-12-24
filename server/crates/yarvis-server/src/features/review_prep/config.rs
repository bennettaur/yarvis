//! Review prep's settings, at the `reviewPrep` key in `~/.yarvis/settings.json`.

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::settings::{SectionError, SectionUpdate, SettingsStore};

pub const SETTINGS_KEY: &str = "reviewPrep";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewPrepConfig {
    /// How many PRs review prep verifies at once. Each PR's checks are a dozen
    /// Claude Code runs, so this stays small; the rest wait their turn.
    pub max_concurrent_verifications: usize,
    /// How many PRs may be prepared or being prepared at once, so the user gets
    /// a steady stream of reviews rather than a pile. Further PRs wait in a
    /// backlog. A stack is started whole even past this.
    pub max_ready: usize,
}

pub const DEFAULT_REVIEW_PREP_CONFIG: ReviewPrepConfig = ReviewPrepConfig {
    max_concurrent_verifications: 2,
    max_ready: 5,
};

/// Hand-edited values outside these ranges are clamped rather than refused.
const MAX_CONCURRENT: usize = 5;
pub const MAX_READY: usize = 50;

fn clamped(raw: Option<&Value>, fallback: usize, max: usize) -> usize {
    let value = raw
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map_or(fallback as f64, f64::round);
    value.clamp(1.0, max as f64) as usize
}

/// The config from the stored section, which may be missing or hand-edited.
pub fn review_prep_config_from(stored: Option<&Value>) -> ReviewPrepConfig {
    let field = |name: &str| stored.and_then(|s| s.get(name));
    ReviewPrepConfig {
        max_concurrent_verifications: clamped(
            field("maxConcurrentVerifications"),
            DEFAULT_REVIEW_PREP_CONFIG.max_concurrent_verifications,
            MAX_CONCURRENT,
        ),
        max_ready: clamped(
            field("maxReady"),
            DEFAULT_REVIEW_PREP_CONFIG.max_ready,
            MAX_READY,
        ),
    }
}

/// The stored `reviewPrep` section; `None` when it is missing or unreadable,
/// which means the defaults.
pub async fn read_review_prep_section(settings: &SettingsStore) -> Option<Value> {
    settings
        .read_section_async::<Value>(SETTINGS_KEY)
        .await
        .ok()
        .flatten()
}

pub async fn get_review_prep_config(settings: &SettingsStore) -> ReviewPrepConfig {
    review_prep_config_from(read_review_prep_section(settings).await.as_ref())
}

/// Saves how many PRs may be ready at once and leaves the rest of the section
/// as it is, since it holds values only a hand edit sets. The caller checks
/// the range.
pub async fn save_max_ready(
    settings: &SettingsStore,
    max_ready: usize,
) -> Result<ReviewPrepConfig, SectionError> {
    settings
        .with_section_async::<Value, _, _>(SETTINGS_KEY, move |stored| {
            let mut section = match stored {
                Some(Value::Object(section)) => section,
                _ => Map::new(),
            };
            section.insert("maxReady".into(), json!(max_ready));
            let section = Value::Object(section);
            let config = review_prep_config_from(Some(&section));
            (SectionUpdate::Save(section), config)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config(stored: Value) -> ReviewPrepConfig {
        review_prep_config_from(Some(&stored))
    }

    #[test]
    fn defaults_to_two_verifications_at_once_and_five_prs_ready() {
        assert_eq!(
            review_prep_config_from(None),
            ReviewPrepConfig {
                max_concurrent_verifications: 2,
                max_ready: 5
            }
        );
    }

    #[test]
    fn rounds_and_clamps_hand_edited_values_rather_than_refusing_them() {
        assert_eq!(
            config(json!({ "maxConcurrentVerifications": 9, "maxReady": 7.6 })),
            ReviewPrepConfig {
                max_concurrent_verifications: 5,
                max_ready: 8
            }
        );
        assert_eq!(
            config(json!({ "maxConcurrentVerifications": 0, "maxReady": 500 })),
            ReviewPrepConfig {
                max_concurrent_verifications: 1,
                max_ready: 50
            }
        );
    }

    #[test]
    fn falls_back_to_the_default_for_a_value_that_isnt_a_number() {
        assert_eq!(config(json!({ "maxReady": "lots" })).max_ready, 5);
    }
}
