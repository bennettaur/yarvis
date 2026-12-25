//! The one-time copy of the old Postgres config tables into sections of
//! `settings.json`, and other one-time edits to that file, run at startup.
//! The section store itself is [`crate::settings::SettingsStore`].

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use crate::features::pr::models::{REREVIEW_SETTINGS_KEY, VERIFICATION_SETTINGS_KEY};
use crate::features::review_workspaces::mutation_config;
use crate::settings::SettingsStore;

const MIGRATED_FLAG: &str = "structuralSettingsMigrated";

/// Copies the small, rarely-changing Postgres config tables
/// (`custom_providers` + `provider_models`, `mcp_servers`, `voice_config`,
/// `embeddings_config`, `wip_config`, `github_pr_config`, `job_config`) into
/// sections of `~/.yarvis/settings.json`, so the modules that own them read
/// and write them without a database.
///
/// Gated by `structuralSettingsMigrated` in the settings file, like
/// `keychainSettingsMigrated`: it runs once, so a config edit made after
/// migration (which from then on only touches the settings file) is never
/// overwritten by a stale Postgres snapshot on a later restart. A failure
/// leaves the flag unset, so the next start tries again.
///
/// Every section and the flag land in one atomic save. A section that is
/// already in the file is never replaced, even when the flag is missing (a
/// hand edit, a restored backup): the file is the newer copy, and replacing
/// it could bring back MCP servers or providers the user deleted.
///
/// The Postgres tables are left in place, untouched and unused after this
/// runs, so the migration can be verified against real data before a
/// follow-up drops them. A table with no rows writes no section.
pub async fn migrate_structural_config(
    pool: &PgPool,
    settings: &SettingsStore,
) -> Result<(), String> {
    let flag = settings
        .read_section_async::<Value>(MIGRATED_FLAG)
        .await
        .map_err(|e| e.to_string())?;
    if flag.as_ref().is_some_and(is_truthy) {
        return Ok(());
    }

    let (providers, models, servers, voice, embeddings, wip, pr, job) = tokio::try_join!(
        sqlx::query_as::<_, CustomProvider>(
            "SELECT id, name, base_url, api_kind, models, header_names, created_at, updated_at
             FROM custom_providers"
        )
        .fetch_all(pool),
        sqlx::query_as::<_, ProviderModel>(
            "SELECT provider_id, model_id, capabilities, enabled, sort_order FROM provider_models"
        )
        .fetch_all(pool),
        sqlx::query_as::<_, McpServer>(
            "SELECT id, name, transport, url, command, args, header_names, oauth, oauth_scope,
                    enabled, created_at, updated_at
             FROM mcp_servers"
        )
        .fetch_all(pool),
        sqlx::query_as::<_, VoiceConfig>(
            "SELECT stt_provider, stt_model, stt_language, tts_provider, tts_model, tts_voice,
                    tts_ref_audio, tts_extras, speak_replies
             FROM voice_config ORDER BY updated_at DESC LIMIT 1"
        )
        .fetch_optional(pool),
        sqlx::query_as::<_, EmbeddingsConfig>(
            "SELECT base_url, model, api_kind, dimensions, header_names
             FROM embeddings_config ORDER BY updated_at DESC LIMIT 1"
        )
        .fetch_optional(pool),
        sqlx::query_as::<_, WipConfig>(
            "SELECT sources, issue_labels FROM wip_config ORDER BY updated_at DESC LIMIT 1"
        )
        .fetch_optional(pool),
        sqlx::query_as::<_, GithubPrConfig>(
            "SELECT review_query, reviewing_lookback_days
             FROM github_pr_config ORDER BY updated_at DESC LIMIT 1"
        )
        .fetch_optional(pool),
        sqlx::query_as::<_, JobConfig>(
            "SELECT cc_digest_enabled, cc_digest_project_dirs
             FROM job_config ORDER BY updated_at DESC LIMIT 1"
        )
        .fetch_optional(pool),
    )
    .map_err(|e| e.to_string())?;

    let mut sections: Vec<(&str, Value)> = Vec::new();
    if !providers.is_empty() {
        sections.push(("customProviders", keyed_by_id(providers, |p| p.id)?));
    }
    if !models.is_empty() {
        let mut by_provider: BTreeMap<String, Vec<ProviderModel>> = BTreeMap::new();
        for model in models {
            by_provider
                .entry(model.provider_id.clone())
                .or_default()
                .push(model);
        }
        sections.push(("providerModels", to_json(&by_provider)?));
    }
    if !servers.is_empty() {
        sections.push(("mcpServers", keyed_by_id(servers, |s| s.id)?));
    }
    if let Some(voice) = voice {
        sections.push(("voiceConfig", to_json(&voice)?));
    }
    if let Some(embeddings) = embeddings {
        sections.push(("embeddingsConfig", to_json(&embeddings)?));
    }
    if let Some(wip) = wip {
        sections.push(("wipConfig", to_json(&wip)?));
    }
    if let Some(pr) = pr {
        sections.push(("githubPrConfig", to_json(&pr)?));
    }
    if let Some(job) = job {
        sections.push(("jobConfig", to_json(&job)?));
    }

    let settings = settings.clone();
    tokio::task::spawn_blocking(move || {
        settings.with_document(|document| {
            for (key, value) in sections {
                if document.get(key).is_none_or(Value::is_null) {
                    document.insert(key.to_string(), value);
                }
            }
            document.insert(MIGRATED_FLAG.to_string(), Value::Bool(true));
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

/// The startup step: runs [`migrate_structural_config`] and logs a failure
/// rather than stopping the server. The flag stays unset, so the next start
/// tries again, and the modules meanwhile read their sections as absent.
pub async fn migrate_structural_config_at_startup(db: &yarvis_db::Db, settings: &SettingsStore) {
    let Ok(pool) = db.pool() else {
        tracing::info!("[settings] no database; skipping the structural config migration");
        return;
    };
    if let Err(e) = migrate_structural_config(pool, settings).await {
        tracing::error!("[settings] structural config migration failed: {e}");
    }
}

const BUDGETS_CLEARED_FLAG: &str = "defaultBudgetsCleared";

/// What each budget was when the user set none, before budgets were optional.
const OLD_DEFAULT_BUDGETS: [(&str, &str, f64); 4] = [
    (VERIFICATION_SETTINGS_KEY, "maxBudgetUsd", 2.0),
    (REREVIEW_SETTINGS_KEY, "maxBudgetUsd", 1.0),
    (mutation_config::SETTINGS_KEY, "planningBudgetUsd", 1.0),
    (mutation_config::SETTINGS_KEY, "explanationBudgetUsd", 0.5),
];

/// Drops a saved budget that equals its old default: saving any other field
/// of its section wrote the default too, so it isn't known to be the user's
/// choice. Runs once, so the same amount set later is kept.
pub async fn clear_default_budgets(settings: &SettingsStore) -> Result<(), String> {
    let flag = settings
        .read_section_async::<Value>(BUDGETS_CLEARED_FLAG)
        .await
        .map_err(|e| e.to_string())?;
    if flag.as_ref().is_some_and(is_truthy) {
        return Ok(());
    }
    let settings = settings.clone();
    tokio::task::spawn_blocking(move || {
        settings.with_document(|document| {
            for (section, field, old_default) in OLD_DEFAULT_BUDGETS {
                if let Some(Value::Object(section)) = document.get_mut(section)
                    && section.get(field).and_then(Value::as_f64) == Some(old_default)
                {
                    section.remove(field);
                }
            }
            document.insert(BUDGETS_CLEARED_FLAG.to_string(), Value::Bool(true));
        })
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

/// JavaScript truthiness, which is how the flag is read.
fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

fn to_json(value: &impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

fn keyed_by_id<T: Serialize>(rows: Vec<T>, id: impl Fn(&T) -> Uuid) -> Result<Value, String> {
    rows.into_iter()
        .map(|row| Ok((id(&row).to_string(), to_json(&row)?)))
        .collect::<Result<Map<_, _>, String>>()
        .map(Value::Object)
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct CustomProvider {
    id: Uuid,
    name: String,
    base_url: String,
    api_kind: String,
    models: Value,
    header_names: Value,
    created_at: Timestamp,
    updated_at: Timestamp,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderModel {
    #[serde(skip)]
    provider_id: String,
    model_id: String,
    capabilities: Value,
    enabled: bool,
    sort_order: i32,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct McpServer {
    id: Uuid,
    name: String,
    transport: String,
    url: Option<String>,
    command: Option<String>,
    args: Value,
    header_names: Value,
    oauth: bool,
    oauth_scope: Option<String>,
    enabled: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct VoiceConfig {
    stt_provider: String,
    stt_model: String,
    stt_language: String,
    tts_provider: String,
    tts_model: String,
    tts_voice: String,
    tts_ref_audio: String,
    tts_extras: Value,
    speak_replies: bool,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct EmbeddingsConfig {
    base_url: String,
    model: String,
    api_kind: String,
    dimensions: i32,
    header_names: Value,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct WipConfig {
    sources: Value,
    issue_labels: Value,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct GithubPrConfig {
    review_query: String,
    reviewing_lookback_days: i32,
}

#[derive(sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
struct JobConfig {
    cc_digest_enabled: bool,
    cc_digest_project_dirs: Value,
}
