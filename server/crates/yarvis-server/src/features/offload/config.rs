//! How many offloaded tasks run at once, how long one may take, which model
//! the Yarvis agent uses for them, and which harness runs coding tasks. Kept in the `offload` section of
//! `settings.json`.

use serde::{Deserialize, Serialize};
use yarvis_llm::complexity::ComplexityTier;

use crate::AppState;
use crate::settings::{SectionError, SectionUpdate};

const SETTINGS_KEY: &str = "offload";

// Both limits are mirrored by hand in `src/lib/offload.ts`.

/// A local model slows down for everyone past a few requests at once, and
/// each task is a whole agent run.
pub const MAX_CONCURRENT_LIMIT: u32 = 8;
/// Two hours: a task still running past that is stuck, not slow.
pub const MAX_TIMEOUT_MINUTES: u32 = 120;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OffloadConfig {
    /// Tasks running at once across every instance sharing the database.
    pub max_concurrent: u32,
    /// How long one task may run before it fails. A local model can stall
    /// without erroring, and a stalled task holds its slot.
    pub timeout_minutes: u32,
    /// The complexity tier whose model the Yarvis agent runs on.
    pub yarvis_tier: ComplexityTier,
    /// The agent harness, by id, that runs `harness` tasks. `None` is the
    /// built-in Claude Code agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
}

impl Default for OffloadConfig {
    fn default() -> Self {
        Self {
            // One, because the usual backend is a single local model.
            max_concurrent: 1,
            timeout_minutes: 15,
            yarvis_tier: ComplexityTier::Max,
            harness: None,
        }
    }
}

impl OffloadConfig {
    /// Refuses values the queue can't honour, with a message for the user.
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=MAX_CONCURRENT_LIMIT).contains(&self.max_concurrent) {
            return Err(format!(
                "maxConcurrent must be between 1 and {MAX_CONCURRENT_LIMIT}"
            ));
        }
        if !(1..=MAX_TIMEOUT_MINUTES).contains(&self.timeout_minutes) {
            return Err(format!(
                "timeoutMinutes must be between 1 and {MAX_TIMEOUT_MINUTES}"
            ));
        }
        if let Some(id) = &self.harness
            && !crate::harness::is_valid_id(id)
        {
            return Err("harness must be a harness id from Settings".into());
        }
        Ok(())
    }
}

/// The saved config over the defaults. A section that doesn't fit, or holds
/// values out of range from a hand edit, is read as the defaults and logged.
pub async fn get_offload_config(state: &AppState) -> Result<OffloadConfig, String> {
    match state
        .settings
        .read_section_async::<OffloadConfig>(SETTINGS_KEY)
        .await
    {
        Ok(Some(stored)) => match stored.validate() {
            Ok(()) => Ok(stored),
            Err(e) => {
                tracing::warn!(
                    "[offload] the saved config is out of range ({e}); using the defaults"
                );
                Ok(OffloadConfig::default())
            }
        },
        Ok(None) => Ok(OffloadConfig::default()),
        Err(SectionError::Mismatch { .. }) => {
            tracing::warn!("[offload] the saved config doesn't fit; using the defaults");
            Ok(OffloadConfig::default())
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Replaces the saved config with `input`, which the caller has validated.
pub async fn save_offload_config(
    state: &AppState,
    input: OffloadConfig,
) -> Result<OffloadConfig, SectionError> {
    let next = serde_json::to_value(&input).map_err(|error| SectionError::Encode {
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
