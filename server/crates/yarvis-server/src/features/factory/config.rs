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
    /// How long a build may run without linking a PR before it fails. A
    /// session that stopped, crashed or sits at a prompt would otherwise hold
    /// its slot, and the queue behind it, for good.
    pub build_timeout_minutes: u32,
}

/// The most builds the factory runs at once. Each is a workspace and an agent
/// session, so a typo like 100 shouldn't start that many.
pub const MAX_IN_FLIGHT: u32 = 8;

impl FactoryConfig {
    /// Refuses values the engine can't honour, with a message for the user.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_IN_FLIGHT).contains(&self.max_in_flight) {
            return Err(format!("maxInFlight must be between 1 and {MAX_IN_FLIGHT}"));
        }
        if self.build_timeout_minutes < 5 {
            return Err("buildTimeoutMinutes must be at least 5".into());
        }
        Ok(())
    }
}

impl Default for FactoryConfig {
    fn default() -> Self {
        Self {
            max_in_flight: 1,
            paused: false,
            build_timeout_minutes: 120,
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

/// Replaces the saved config with `input`, which the caller has validated.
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
