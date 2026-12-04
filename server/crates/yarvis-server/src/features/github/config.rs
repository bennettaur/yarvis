//! The PR dashboard's settings, in the `githubPrConfig` section of
//! `settings.json`. Ported from `sidecar/src/github/config.ts`.

pub use yarvis_forge::github::config::{
    DEFAULT_REVIEW_QUERY, DEFAULT_REVIEWING_LOOKBACK_DAYS, GithubPrConfig, SETTINGS_KEY,
};

use crate::settings::{SectionError, SectionUpdate, SettingsStore};

/// The saved config, or the defaults when nothing is saved. A section that
/// doesn't fit is read as the defaults, as the sidecar's cast did, and logged.
pub async fn get_github_pr_config(
    settings: &SettingsStore,
) -> Result<GithubPrConfig, SectionError> {
    match settings
        .read_section_async::<GithubPrConfig>(SETTINGS_KEY)
        .await
    {
        Ok(stored) => Ok(stored.unwrap_or_default()),
        Err(SectionError::Mismatch { .. }) => {
            tracing::warn!(
                "[github] the saved PR dashboard config doesn't fit; using the defaults"
            );
            Ok(GithubPrConfig::default())
        }
        Err(e) => Err(e),
    }
}

/// Replaces the saved config and returns it. Read as any JSON, so a saved
/// section this build can't parse is still replaced, as the sidecar did.
pub async fn save_github_pr_config(
    settings: &SettingsStore,
    input: GithubPrConfig,
) -> Result<GithubPrConfig, SectionError> {
    let next = serde_json::to_value(&input).map_err(|error| SectionError::Encode {
        key: SETTINGS_KEY.into(),
        error,
    })?;
    settings
        .with_section_async::<serde_json::Value, _, _>(SETTINGS_KEY, move |_| {
            (SectionUpdate::Save(next), ())
        })
        .await?;
    Ok(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, SettingsStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path().join("settings.json"));
        (dir, store)
    }

    #[tokio::test]
    async fn returns_the_built_in_defaults_when_nothing_is_saved() {
        let (_dir, settings) = store();
        assert_eq!(
            get_github_pr_config(&settings).await.unwrap(),
            GithubPrConfig::default()
        );
    }

    #[tokio::test]
    async fn saves_and_reads_back_the_config() {
        let (_dir, settings) = store();
        let saved = save_github_pr_config(
            &settings,
            GithubPrConfig {
                review_query: "is:open is:pr review-requested:@me -is:draft org:acme".into(),
                reviewing_lookback_days: 7,
            },
        )
        .await
        .unwrap();
        assert!(saved.review_query.contains("org:acme"));
        assert_eq!(saved.reviewing_lookback_days, 7);
        assert_eq!(get_github_pr_config(&settings).await.unwrap(), saved);
    }

    #[tokio::test]
    async fn keeps_a_single_stored_config_across_saves_overwrites_in_place() {
        let (_dir, settings) = store();
        for (query, days) in [("is:pr a", 10), ("is:pr b", 20)] {
            save_github_pr_config(
                &settings,
                GithubPrConfig {
                    review_query: query.into(),
                    reviewing_lookback_days: days,
                },
            )
            .await
            .unwrap();
        }
        assert_eq!(
            get_github_pr_config(&settings).await.unwrap(),
            GithubPrConfig {
                review_query: "is:pr b".into(),
                reviewing_lookback_days: 20,
            }
        );
    }
}
