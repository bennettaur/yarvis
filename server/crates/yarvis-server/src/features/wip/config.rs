//! Which sources the work-in-progress roll-up reads, and the issue labels
//! that drive its labeled-issues source. Kept in the `wipConfig` section of
//! `settings.json`. Ported from `sidecar/src/wip/config.ts`.

use serde::{Deserialize, Serialize};

use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const SETTINGS_KEY: &str = "wipConfig";

/// A source missing from the stored section, such as one added since it was
/// saved, is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WipSources {
    pub my_prs: bool,
    pub starred_prs: bool,
    pub reviews: bool,
    pub issues: bool,
    pub tasks: bool,
    pub workspaces: bool,
}

impl Default for WipSources {
    fn default() -> Self {
        Self {
            my_prs: true,
            starred_prs: true,
            reviews: true,
            issues: true,
            tasks: true,
            workspaces: true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WipConfig {
    pub sources: WipSources,
    pub issue_labels: Vec<String>,
}

/// The saved config over the defaults. A section that doesn't fit is read as
/// the defaults and logged.
pub async fn get_wip_config(settings: &SettingsStore) -> Result<WipConfig, SectionError> {
    match settings.read_section_async::<WipConfig>(SETTINGS_KEY).await {
        Ok(stored) => Ok(stored.unwrap_or_default()),
        Err(SectionError::Mismatch { .. }) => {
            tracing::warn!("[wip] the saved config doesn't fit; using the defaults");
            Ok(WipConfig::default())
        }
        Err(e) => Err(e),
    }
}

/// Replaces the whole section and returns what was saved. Read as any JSON,
/// so a section this build can't parse is still replaced.
pub async fn save_wip_config(
    settings: &SettingsStore,
    input: WipConfig,
) -> Result<WipConfig, SectionError> {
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
    use serde_json::json;

    use super::*;

    fn store() -> (tempfile::TempDir, SettingsStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::new(dir.path().join("settings.json"));
        (dir, store)
    }

    #[tokio::test]
    async fn returns_all_on_defaults_when_nothing_is_saved() {
        let (_dir, settings) = store();
        assert_eq!(
            get_wip_config(&settings).await.unwrap(),
            WipConfig::default()
        );
    }

    #[tokio::test]
    async fn saves_and_reads_back_the_config() {
        let (_dir, settings) = store();
        let input = WipConfig {
            sources: WipSources {
                my_prs: false,
                tasks: false,
                ..WipSources::default()
            },
            issue_labels: vec!["in-progress".into(), "doing".into()],
        };
        let saved = save_wip_config(&settings, input.clone()).await.unwrap();
        assert_eq!(saved, input);
        assert_eq!(get_wip_config(&settings).await.unwrap(), saved);
    }

    #[tokio::test]
    async fn keeps_a_single_row_across_saves_updates_in_place() {
        let (_dir, settings) = store();
        for label in ["a", "b"] {
            let input = WipConfig {
                issue_labels: vec![label.into()],
                ..WipConfig::default()
            };
            save_wip_config(&settings, input).await.unwrap();
        }
        let section: serde_json::Value = settings.read_section(SETTINGS_KEY).unwrap().unwrap();
        assert_eq!(
            section,
            json!({
                "sources": {
                    "myPrs": true, "starredPrs": true, "reviews": true,
                    "issues": true, "tasks": true, "workspaces": true
                },
                "issueLabels": ["b"]
            })
        );
    }

    #[tokio::test]
    async fn backfills_a_missing_source_key_from_defaults() {
        let (_dir, settings) = store();
        settings
            .with_section_async::<serde_json::Value, _, _>(SETTINGS_KEY, |_| {
                let partial = json!({ "sources": { "myPrs": false }, "issueLabels": [] });
                (SectionUpdate::Save(partial), ())
            })
            .await
            .unwrap();
        let config = get_wip_config(&settings).await.unwrap();
        assert!(!config.sources.my_prs);
        assert!(config.sources.workspaces);
    }
}
