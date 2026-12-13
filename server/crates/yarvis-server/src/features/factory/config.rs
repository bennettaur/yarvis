//! How much the factory runs at once. Kept in the `factory` section of
//! `settings.json`.

use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::settings::{SectionError, SectionUpdate};

const SETTINGS_KEY: &str = "factory";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FactoryConfig {
    /// Builds running at once. A local model or a single subscription is
    /// slow, so the default is one.
    pub max_in_flight: u32,
    /// Stops new builds starting. Running ones carry on.
    pub paused: bool,
}

impl Default for FactoryConfig {
    fn default() -> Self {
        Self {
            max_in_flight: 1,
            paused: false,
        }
    }
}

/// The saved config over the defaults. A section that doesn't fit is read as
/// the defaults and logged.
pub async fn get_factory_config(state: &AppState) -> Result<FactoryConfig, String> {
    match state
        .settings
        .read_section_async::<FactoryConfig>(SETTINGS_KEY)
        .await
    {
        Ok(stored) => Ok(stored.unwrap_or_default()),
        Err(SectionError::Mismatch { .. }) => {
            tracing::warn!("[factory] the saved config doesn't fit; using the defaults");
            Ok(FactoryConfig::default())
        }
        Err(e) => Err(e.to_string()),
    }
}

pub async fn save_factory_config(
    state: &AppState,
    input: FactoryConfig,
) -> Result<FactoryConfig, SectionError> {
    let next = serde_json::to_value(input).map_err(|error| SectionError::Encode {
        key: SETTINGS_KEY.into(),
        error,
    })?;
    state
        .settings
        .with_section_async::<serde_json::Value, _, _>(SETTINGS_KEY, move |_| {
            (SectionUpdate::Save(next), ())
        })
        .await?;
    Ok(input)
}
