//! Reminders about work the user started and left: a review they opened and
//! never commented on or signed off, a prepared review they never opened, a
//! heads-down question nobody answered. What counts as left comes from
//! `find_dangling_work`, which marks the items that can stall with when they
//! started waiting; this only decides when to remind.
//!
//! A reminder goes out once an item has waited its category's threshold, and
//! only in working hours. The next waits three times as long as the gap
//! before it, and there are at most three. Dismissing a reminder stops them
//! for that item; "not doing this" to the assistant records a dismissal,
//! which drops the item from the dangling work altogether.
//! Ported from `sidecar/src/digest/stalled.ts`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Local, Utc};
use futures_util::FutureExt;
use serde_json::Value;
use sqlx::PgPool;

use super::service::{DanglingKind, DanglingWork, FindDanglingOptions, find_dangling_work};
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, raised_session_key, resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::heads_down::config::{get_heads_down_config, is_within_working_hours};
use crate::features::jobs::schedule::JobSchedule;
use crate::features::jobs::scheduler::{JobDefinition, JobResult};
use crate::settings::SettingsStore;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StalledWorkConfig {
    pub enabled: bool,
    /// Hours an item waits before its first reminder, by attention category.
    pub review_hours: f64,
    pub build_hours: f64,
    pub slack_hours: f64,
    pub general_hours: f64,
}

impl Default for StalledWorkConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            review_hours: 24.0,
            build_hours: 48.0,
            slack_hours: 8.0,
            general_hours: 24.0,
        }
    }
}

impl StalledWorkConfig {
    fn threshold(&self, category: AttentionCategory) -> Duration {
        let hours = match category {
            AttentionCategory::Review => self.review_hours,
            AttentionCategory::Build => self.build_hours,
            AttentionCategory::Slack => self.slack_hours,
            AttentionCategory::General => self.general_hours,
        };
        Duration::milliseconds((hours * 3_600_000.0) as i64)
    }
}

const SETTINGS_KEY: &str = "stalledWork";

/// A hand-edited threshold below an hour would remind about work the user is
/// still doing.
const MIN_THRESHOLD_HOURS: f64 = 1.0;
const MAX_THRESHOLD_HOURS: f64 = 24.0 * 30.0;

/// The section is hand-edited, so each value is checked on its own and a bad
/// one falls back to its default.
pub async fn get_stalled_work_config(settings: &SettingsStore) -> StalledWorkConfig {
    let stored = settings
        .read_section_async::<Value>(SETTINGS_KEY)
        .await
        .unwrap_or_default()
        .unwrap_or_default();
    let mut config = StalledWorkConfig::default();
    let hours = |key: &str, slot: &mut f64| {
        if let Some(raw) = stored["thresholdHours"][key].as_f64() {
            *slot = raw.clamp(MIN_THRESHOLD_HOURS, MAX_THRESHOLD_HOURS);
        }
    };
    hours("review", &mut config.review_hours);
    hours("build", &mut config.build_hours);
    hours("slack", &mut config.slack_hours);
    hours("general", &mut config.general_hours);
    if let Some(enabled) = stored["enabled"].as_bool() {
        config.enabled = enabled;
    }
    config
}

/// How much longer each reminder waits than the gap before it.
const BACKOFF_FACTOR: i32 = 3;
const MAX_REMINDERS: i32 = 3;

fn stalled_attention_key(item_key: &str) -> String {
    format!("stalled:{item_key}")
}

/// Whether items of this kind come from GitHub, and vanish when it can't be
/// read.
fn from_provider(kind: &str) -> bool {
    [
        DanglingKind::ReviewInProgress,
        DanglingKind::ReviewRequested,
        DanglingKind::MyPr,
    ]
    .iter()
    .any(|k| k.as_str() == kind)
}

fn title(kind: DanglingKind) -> &'static str {
    match kind {
        // A requested review stalls only once the user has opened it.
        DanglingKind::ReviewInProgress | DanglingKind::ReviewRequested => {
            "A review you started is unfinished"
        }
        DanglingKind::ReviewReady => "A prepared review is waiting on you",
        DanglingKind::Question => "Heads down is still waiting on you",
        _ => "Work waiting on you",
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct StalledResult {
    pub reminded: Vec<String>,
    /// Items the user stopped reminders for by dismissing one.
    pub stopped: Vec<String>,
    /// Rows dropped because their item is no longer dangling.
    pub cleared: usize,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct Reminder {
    item_key: String,
    kind: String,
    waiting_since: DateTime<Utc>,
    count: i32,
    last_reminded_at: Option<DateTime<Utc>>,
    stopped_at: Option<DateTime<Utc>>,
}

async fn save_row(db: &PgPool, row: &Reminder) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO stall_reminders
           (item_key, kind, waiting_since, count, last_reminded_at, stopped_at)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (item_key) DO UPDATE SET
           kind = EXCLUDED.kind, waiting_since = EXCLUDED.waiting_since, count = EXCLUDED.count,
           last_reminded_at = EXCLUDED.last_reminded_at, stopped_at = EXCLUDED.stopped_at",
    )
    .bind(&row.item_key)
    .bind(&row.kind)
    .bind(row.waiting_since)
    .bind(row.count)
    .bind(row.last_reminded_at)
    .bind(row.stopped_at)
    .execute(db)
    .await?;
    Ok(())
}

/// Whether the user dismissed the latest reminder raised for this item.
async fn reminder_dismissed(db: &PgPool, item_key: &str) -> sqlx::Result<bool> {
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status::text FROM attention_items WHERE session_key = $1
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(raised_session_key(
        AttentionSource::System,
        &stalled_attention_key(item_key),
    ))
    .fetch_optional(db)
    .await?;
    Ok(status.as_deref() == Some("dismissed"))
}

async fn resolve_reminder(db: &PgPool, item_key: &str) -> sqlx::Result<()> {
    resolve_raised_attention(
        db,
        &stalled_attention_key(item_key),
        AttentionSource::System,
    )
    .await?;
    Ok(())
}

/// One round of reminders. `find_work` reads the dangling work after the
/// dismissed reminders are noted.
pub async fn run_stalled_work_reminders(
    db: &PgPool,
    config: &StalledWorkConfig,
    now: DateTime<Utc>,
    find_work: impl Future<Output = Result<DanglingWork, String>>,
) -> Result<StalledResult, String> {
    let db_error = |e: sqlx::Error| e.to_string();
    let mut result = StalledResult::default();
    let mut rows: HashMap<String, Reminder> =
        sqlx::query_as::<_, Reminder>("SELECT * FROM stall_reminders")
            .fetch_all(db)
            .await
            .map_err(db_error)?
            .into_iter()
            .map(|r| (r.item_key.clone(), r))
            .collect();

    for row in rows.values_mut() {
        if row.stopped_at.is_none()
            && row.count > 0
            && reminder_dismissed(db, &row.item_key)
                .await
                .map_err(db_error)?
        {
            row.stopped_at = Some(now);
            save_row(db, row).await.map_err(db_error)?;
            result.stopped.push(row.item_key.clone());
        }
    }

    let work = find_work.await?;
    // A row goes only with its item: one still dangling but no longer counted
    // as waiting (its last look fell out of the lookback) keeps its count and
    // stop.
    let present: HashSet<&str> = work.items.iter().map(|i| i.key.as_str()).collect();
    let provider_down = work.unavailable.iter().any(|s| s.starts_with("github"));

    for row in rows.values() {
        if present.contains(row.item_key.as_str()) || (provider_down && from_provider(&row.kind)) {
            continue;
        }
        sqlx::query("DELETE FROM stall_reminders WHERE item_key = $1")
            .bind(&row.item_key)
            .execute(db)
            .await
            .map_err(db_error)?;
        resolve_reminder(db, &row.item_key)
            .await
            .map_err(db_error)?;
        result.cleared += 1;
    }

    for item in &work.items {
        let Some(waiting_since) = item.waiting_since else {
            continue;
        };
        let mut row = rows.get(&item.key).cloned();
        if row.as_ref().is_some_and(|r| r.stopped_at.is_some()) {
            continue;
        }
        // Postgres keeps microseconds, so a finer time would always read as later.
        let came_back = row
            .as_ref()
            .is_some_and(|r| waiting_since.timestamp_micros() > r.waiting_since.timestamp_micros());
        if came_back && let Some(row) = &mut row {
            // The earlier reminder is moot, and the count starts over.
            resolve_reminder(db, &item.key).await.map_err(db_error)?;
            row.kind = item.kind.as_str().into();
            row.waiting_since = waiting_since;
            row.count = 0;
            row.last_reminded_at = None;
        }
        let count = row.as_ref().map_or(0, |r| r.count);
        if count >= MAX_REMINDERS {
            continue;
        }
        let category = item.category.unwrap_or(AttentionCategory::General);
        let threshold = config.threshold(category);
        let due_at = match row.as_ref().and_then(|r| r.last_reminded_at) {
            Some(last) if count > 0 => last + threshold * BACKOFF_FACTOR.pow(count.unsigned_abs()),
            _ => waiting_since + threshold,
        };
        if now < due_at {
            if came_back && let Some(row) = &row {
                save_row(db, row).await.map_err(db_error)?;
            }
            continue;
        }
        let reminder = RaiseAttention {
            body: Some(format!(
                "{}\n{} Waiting for {}.",
                item.title,
                as_sentence(&item.reason),
                duration(now - waiting_since)
            )),
            dedupe_key: Some(stalled_attention_key(&item.key)),
            nav_target: item.nav_target.clone(),
            ..RaiseAttention::new(category, RaisableKind::Action, title(item.kind))
        };
        raise_attention(db, reminder).await.map_err(db_error)?;
        let saved = Reminder {
            item_key: item.key.clone(),
            kind: item.kind.as_str().into(),
            waiting_since,
            count: count + 1,
            last_reminded_at: Some(now),
            stopped_at: None,
        };
        save_row(db, &saved).await.map_err(db_error)?;
        result.reminded.push(item.key.clone());
    }
    Ok(result)
}

fn as_sentence(text: &str) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let capitalized: String = first.to_uppercase().chain(chars).collect();
    if capitalized.ends_with(['.', '!', '?']) {
        capitalized
    } else {
        format!("{capitalized}.")
    }
}

/// A wait in the largest whole unit: "3 days", "5 hours".
fn duration(wait: Duration) -> String {
    match wait.num_hours() {
        hours if hours >= 48 => format!("{} days", hours / 24),
        hours if hours >= 24 => "1 day".into(),
        hours if hours >= 2 => format!("{hours} hours"),
        1 => "1 hour".into(),
        _ => match wait.num_minutes().max(1) {
            1 => "1 minute".into(),
            minutes => format!("{minutes} minutes"),
        },
    }
}

pub fn stalled_work_job() -> JobDefinition {
    JobDefinition {
        name: "stalled-work".into(),
        description: "Every 30 minutes in working hours, remind you about reviews you started and left, prepared reviews you haven't opened, and heads-down questions waiting on you.".into(),
        schedule: JobSchedule::Interval(StdDuration::from_secs(30 * 60)),
        run: Arc::new(|ctx| {
            async move {
                let skipped = |detail: &str| JobResult {
                    skipped: true,
                    detail: Some(detail.into()),
                    ..JobResult::default()
                };
                let stalled = get_stalled_work_config(&ctx.state.settings).await;
                if !stalled.enabled {
                    return Ok(skipped("turned off"));
                }
                let heads_down = get_heads_down_config(&ctx.state.settings)
                    .await
                    .map_err(|e| e.to_string())?;
                let local_now = ctx.now.with_timezone(&Local);
                if !is_within_working_hours(&local_now, heads_down.working_hours.as_ref()) {
                    return Ok(skipped("outside working hours"));
                }
                let db = ctx.state.db.pool().map_err(|e| e.to_string())?;
                let options = FindDanglingOptions::default();
                let result = run_stalled_work_reminders(
                    db,
                    &stalled,
                    ctx.now,
                    find_dangling_work(&ctx.state, &options),
                )
                .await?;
                Ok(JobResult {
                    skipped: result.reminded.is_empty()
                        && result.stopped.is_empty()
                        && result.cleared == 0,
                    detail: Some(format!(
                        "reminded {}, stopped {}, cleared {}",
                        result.reminded.len(),
                        result.stopped.len(),
                        result.cleared
                    )),
                    ..JobResult::default()
                })
            }
            .boxed()
        }),
        lease: None,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::settings::SectionUpdate;

    #[tokio::test]
    async fn clamps_hand_edited_thresholds_and_ignores_values_that_arent_numbers() {
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsStore::new(dir.path().join("settings.json"));
        settings
            .with_section_async::<Value, _, _>(SETTINGS_KEY, |_| {
                let edited = json!({
                    "enabled": "yes",
                    "thresholdHours": { "review": 0.1, "build": 100_000, "slack": "8", "general": 12 }
                });
                (SectionUpdate::Save(edited), ())
            })
            .await
            .unwrap();
        assert_eq!(
            get_stalled_work_config(&settings).await,
            StalledWorkConfig {
                enabled: true,
                review_hours: 1.0,
                build_hours: 720.0,
                slack_hours: 8.0,
                general_hours: 12.0,
            }
        );
    }

    #[test]
    fn names_the_largest_whole_unit() {
        assert_eq!(duration(Duration::minutes(30)), "30 minutes");
        assert_eq!(duration(Duration::hours(1)), "1 hour");
        assert_eq!(duration(Duration::hours(5)), "5 hours");
        assert_eq!(duration(Duration::hours(30)), "1 day");
        assert_eq!(duration(Duration::hours(80)), "3 days");
    }
}
