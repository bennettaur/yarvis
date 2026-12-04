//! Consent settings for the background jobs, in the `jobConfig` section of
//! `~/.yarvis/settings.json`. Defaults apply when nothing is stored.
//! Ported from `sidecar/src/jobs/config.ts`.

use serde::{Deserialize, Serialize};

use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const SETTINGS_KEY: &str = "jobConfig";

/// Off, with nothing allowed, by default. The Claude Code session digest is
/// the one job that sends local data to an LLM provider, so both the switch
/// and the directory list are opt-in: an empty list digests nothing rather
/// than everything, which keeps "enabled" from meaning all of `~/.claude`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobConfig {
    /// Whether the Claude Code transcript digest may run at all.
    pub cc_digest_enabled: bool,
    /// The project directories under `~/.claude/projects` it may read, as
    /// directory names. Empty means none.
    pub cc_digest_project_dirs: Vec<String>,
}

pub async fn get_job_config(settings: &SettingsStore) -> Result<JobConfig, SectionError> {
    Ok(settings
        .read_section_async::<JobConfig>(SETTINGS_KEY)
        .await?
        .unwrap_or_default())
}

pub async fn save_job_config(
    settings: &SettingsStore,
    config: JobConfig,
) -> Result<JobConfig, SectionError> {
    settings
        .with_section_async::<JobConfig, _, _>(SETTINGS_KEY, move |_| {
            (SectionUpdate::Save(config.clone()), config)
        })
        .await
}
