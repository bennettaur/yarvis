//! The PR dashboard's settings. Reading and saving them goes through the
//! server's settings store, under [`SETTINGS_KEY`]; this holds the shape and
//! the defaults.

use serde::{Deserialize, Serialize};

/// The `settings.json` key the config is stored under.
pub const SETTINGS_KEY: &str = "githubPrConfig";

/// GitHub only surfaces review requests addressed to the viewer directly or via
/// one of their teams under `review-requested:@me`, which is the closest thing to
/// "needs my review" the search API offers. Users who want a narrower or wider
/// net override this.
pub const DEFAULT_REVIEW_QUERY: &str = "is:open is:pr review-requested:@me";

/// A month of history: long enough to pick up a review left open over a holiday,
/// short enough that the list doesn't turn into an archive.
pub const DEFAULT_REVIEWING_LOOKBACK_DAYS: i64 = 30;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubPrConfig {
    /// GitHub search driving the "Needs review" list.
    pub review_query: String,
    /// How far back the "Reviewing" list looks for PRs the user has touched.
    pub reviewing_lookback_days: i64,
}

impl Default for GithubPrConfig {
    fn default() -> Self {
        Self {
            review_query: DEFAULT_REVIEW_QUERY.into(),
            reviewing_lookback_days: DEFAULT_REVIEWING_LOOKBACK_DAYS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn returns_the_built_in_defaults_when_nothing_is_saved() {
        assert_eq!(
            serde_json::to_value(GithubPrConfig::default()).unwrap(),
            serde_json::json!({ "reviewQuery": DEFAULT_REVIEW_QUERY, "reviewingLookbackDays": 30 })
        );
    }

    #[test]
    fn reads_back_a_saved_config() {
        let saved = GithubPrConfig {
            review_query: "is:open is:pr review-requested:@me -is:draft org:acme".into(),
            reviewing_lookback_days: 7,
        };
        let stored = serde_json::to_value(&saved).unwrap();
        assert_eq!(
            serde_json::from_value::<GithubPrConfig>(stored).unwrap(),
            saved
        );
    }
}
