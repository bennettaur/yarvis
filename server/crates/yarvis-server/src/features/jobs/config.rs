//! Consent settings for the background jobs, in the `jobConfig` section of
//! `~/.yarvis/settings.json`. Defaults apply when nothing is stored.

use serde::{Deserialize, Serialize};

use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const SETTINGS_KEY: &str = "jobConfig";

/// Off, with nothing allowed, by default. The Claude Code session digest is
/// the one job that sends local data to an LLM provider, so the switch, the
/// directory list and the workspaces choice are each opt-in: with no choice
/// made it digests nothing rather than everything, which keeps "enabled" from
/// meaning all of `~/.claude`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobConfig {
    /// Whether the Claude Code transcript digest may run at all.
    pub cc_digest_enabled: bool,
    /// The project directories under `~/.claude/projects` it may read, as
    /// directory names. Empty means none.
    pub cc_digest_project_dirs: Vec<String>,
    /// Whether it may also read every Yarvis workspace's sessions, future
    /// workspaces included (see `digest_scope`).
    #[serde(default)]
    pub cc_digest_all_workspaces: bool,
}

/// A save of [`JobConfig`] from a client.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobConfigUpdate {
    pub cc_digest_enabled: bool,
    pub cc_digest_project_dirs: Vec<String>,
    /// `None` keeps the stored choice: the Mac app's Settings doesn't send it.
    pub cc_digest_all_workspaces: Option<bool>,
}

pub async fn get_job_config(settings: &SettingsStore) -> Result<JobConfig, SectionError> {
    Ok(settings
        .read_section_async::<JobConfig>(SETTINGS_KEY)
        .await?
        .unwrap_or_default())
}

pub async fn save_job_config(
    settings: &SettingsStore,
    update: JobConfigUpdate,
) -> Result<JobConfig, SectionError> {
    settings
        .with_section_async::<JobConfig, _, _>(SETTINGS_KEY, move |stored| {
            let config = JobConfig {
                cc_digest_enabled: update.cc_digest_enabled,
                cc_digest_project_dirs: update.cc_digest_project_dirs,
                cc_digest_all_workspaces: update
                    .cc_digest_all_workspaces
                    .unwrap_or_else(|| stored.is_some_and(|s| s.cc_digest_all_workspaces)),
            };
            (SectionUpdate::Save(config.clone()), config)
        })
        .await
}
