//! The keep-awake settings, in the `keepAwake` section of `settings.json`.
//! Per machine, like the rest of that file, since it is that machine that
//! stays awake.

use serde::{Deserialize, Serialize};

use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const SETTINGS_KEY: &str = "keepAwake";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct KeepAwakeConfig {
    /// Keep the display on as well as the system.
    pub keep_display_on: bool,
    /// Stay awake while heads-down mode runs, whatever the switch says.
    pub during_heads_down: bool,
}

/// The saved config over the defaults. A section that doesn't fit is read as
/// the defaults and logged.
pub async fn get_keep_awake_config(
    settings: &SettingsStore,
) -> Result<KeepAwakeConfig, SectionError> {
    match settings
        .read_section_async::<KeepAwakeConfig>(SETTINGS_KEY)
        .await
    {
        Ok(stored) => Ok(stored.unwrap_or_default()),
        Err(SectionError::Mismatch { .. }) => {
            tracing::warn!("[keep-awake] the saved config doesn't fit; using the defaults");
            Ok(KeepAwakeConfig::default())
        }
        Err(e) => Err(e),
    }
}

/// [`get_keep_awake_config`], with the defaults when the settings file can't
/// be read, so a broken file never keeps a machine awake.
pub async fn keep_awake_config_or_default(settings: &SettingsStore) -> KeepAwakeConfig {
    get_keep_awake_config(settings).await.unwrap_or_default()
}

/// Replaces the whole section and returns what was saved.
pub async fn save_keep_awake_config(
    settings: &SettingsStore,
    input: KeepAwakeConfig,
) -> Result<KeepAwakeConfig, SectionError> {
    let next = serde_json::to_value(input).map_err(|error| SectionError::Encode {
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
    async fn everything_is_off_until_saved() {
        let (_dir, settings) = store();
        assert_eq!(
            get_keep_awake_config(&settings).await.unwrap(),
            KeepAwakeConfig::default()
        );
    }

    #[tokio::test]
    async fn saves_and_reads_back_the_config() {
        let (_dir, settings) = store();
        let input = KeepAwakeConfig {
            keep_display_on: true,
            during_heads_down: true,
        };
        save_keep_awake_config(&settings, input).await.unwrap();
        assert_eq!(get_keep_awake_config(&settings).await.unwrap(), input);
    }

    #[tokio::test]
    async fn a_hand_edit_that_doesnt_fit_reads_as_the_defaults() {
        let (_dir, settings) = store();
        settings
            .with_section_async::<serde_json::Value, _, _>(SETTINGS_KEY, |_| {
                (SectionUpdate::Save(json!({ "keepDisplayOn": "yes" })), ())
            })
            .await
            .unwrap();
        assert_eq!(
            get_keep_awake_config(&settings).await.unwrap(),
            KeepAwakeConfig::default()
        );
    }
}
