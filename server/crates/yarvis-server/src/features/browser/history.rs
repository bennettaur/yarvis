//! The pages the user looked at in Chrome, for "what was I doing?".
//!
//! The extension decides what to record: it is off until the user turns it on
//! in a Chrome profile, and it leaves out incognito windows and excluded
//! sites before anything is sent. This side stores a title, an address and
//! times, never a page's content, and deletes them once they are older than
//! the retention limit.
//!
//! The data is more private than the activity log, so nothing reads it on its
//! own: only `search_browsing_history` does (`history_tools`), in a chat at
//! the app. Keep it out of the MCP endpoint, model calls in background jobs,
//! and logs.

use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use url::Url;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::bridge::BrowserProfile;
use super::routes::{BrowserToken, is_hidden, parse_profile};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::jobs::schedule::every_hours;
use crate::features::jobs::scheduler::{JobDefinition, JobLane, JobResult};
use crate::features::{json_body, read_body};
use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const SETTINGS_KEY: &str = "browserHistory";

const DEFAULT_RETENTION_DAYS: i64 = 30;
pub const MAX_RETENTION_DAYS: i64 = 365;

const MAX_BATCH_BYTES: usize = 1_000_000;
/// The extension sends at most this many at once.
const MAX_BATCH: usize = 100;
const MAX_TITLE_CHARS: usize = 300;
const MAX_URL_CHARS: usize = 2_000;
const MAX_VISIT_SECONDS: i64 = 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct HistoryConfig {
    retention_days: i64,
    /// When the user last deleted everything. A page that was already open
    /// then would otherwise come back with the extension's next update.
    #[serde(skip_serializing_if = "Option::is_none")]
    cleared_at: Option<Timestamp>,
}

impl Default for HistoryConfig {
    fn default() -> Self {
        Self {
            retention_days: DEFAULT_RETENTION_DAYS,
            cleared_at: None,
        }
    }
}

impl HistoryConfig {
    /// Only visits that started after this are stored, returned or kept.
    /// Counting `cleared_at` here covers a visit that was being stored while
    /// the user deleted everything.
    fn cutoff(&self) -> Timestamp {
        let days = self.retention_days.clamp(1, MAX_RETENTION_DAYS);
        let expired = Timestamp(Utc::now() - chrono::Duration::days(days));
        self.cleared_at.map_or(expired, |at| at.max(expired))
    }
}

/// The config for storing and deleting visits. Fails when settings.json can't
/// be read, since the defaults could delete visits the user chose to keep, or
/// bring back ones they deleted.
async fn strict_config(settings: &SettingsStore) -> Result<HistoryConfig, SectionError> {
    settings
        .with_section_async::<HistoryConfig, _, _>(SETTINGS_KEY, |stored| {
            (SectionUpdate::Keep, stored.unwrap_or_default())
        })
        .await
}

/// The config for showing visits. A section that doesn't fit is read as the
/// defaults and logged.
async fn config(settings: &SettingsStore) -> Result<HistoryConfig, SectionError> {
    match settings
        .read_section_async::<HistoryConfig>(SETTINGS_KEY)
        .await
    {
        Ok(stored) => Ok(stored.unwrap_or_default()),
        Err(SectionError::Mismatch { .. }) => {
            tracing::warn!("[browser-history] the saved config doesn't fit; using the defaults");
            Ok(HistoryConfig::default())
        }
        Err(e) => Err(e),
    }
}

async fn change_config(
    settings: &SettingsStore,
    change: impl FnOnce(&mut HistoryConfig) + Send + 'static,
) -> Result<(), SectionError> {
    settings
        .with_section_async::<Value, _, _>(SETTINGS_KEY, move |stored| {
            let mut config: HistoryConfig = stored
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            change(&mut config);
            (SectionUpdate::Save(json!(config)), ())
        })
        .await
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Visit {
    pub profile_name: String,
    pub title: String,
    pub url: String,
    pub started_at: Timestamp,
    pub seconds: i32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SentVisit {
    id: Uuid,
    url: String,
    title: String,
    started_at: Timestamp,
    seconds: i64,
}

/// The address with its query string, fragment and any sign-in details
/// removed, since those carry tokens. The extension already does this. `None`
/// for anything but a web page.
fn clean_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    let url = String::from(url);
    (url.len() <= MAX_URL_CHARS).then_some(url)
}

fn clean_title(raw: &str) -> String {
    let visible: String = raw.chars().filter(|c| !is_hidden(*c)).collect();
    visible.trim().chars().take(MAX_TITLE_CHARS).collect()
}

/// Stores the visits that are usable and recent enough, and returns how many.
/// A visit sent again (it was still in front) updates its row.
async fn save_visits(
    db: &PgPool,
    config: &HistoryConfig,
    profile: &BrowserProfile,
    visits: Vec<SentVisit>,
) -> sqlx::Result<usize> {
    let now = Utc::now();
    let cutoff = config.cutoff().0;
    let mut saved = 0;
    let mut tx = db.begin().await?;
    for visit in visits {
        let started_at = visit.started_at.0;
        if started_at <= cutoff || started_at > now {
            continue;
        }
        let Some(url) = clean_url(&visit.url) else {
            continue;
        };
        sqlx::query(
            "INSERT INTO browser_visits
                 (id, profile_id, profile_name, title, url, started_at, seconds)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (id) DO UPDATE
             SET title = EXCLUDED.title,
                 seconds = greatest(browser_visits.seconds, EXCLUDED.seconds)",
        )
        .bind(visit.id)
        .bind(&profile.id)
        .bind(&profile.name)
        .bind(clean_title(&visit.title))
        .bind(url)
        .bind(visit.started_at)
        .bind(visit.seconds.clamp(0, MAX_VISIT_SECONDS) as i32)
        .execute(&mut *tx)
        .await?;
        saved += 1;
    }
    tx.commit().await?;
    Ok(saved)
}

/// What to look for. Times bound when a page was in front.
pub struct VisitSearch<'a> {
    pub text: Option<&'a str>,
    pub since: DateTime<Utc>,
    pub until: DateTime<Utc>,
    pub limit: i64,
}

/// Matching visits, newest first. Ones past the retention limit are left out
/// even before they are deleted.
pub async fn search_visits(
    state: &AppState,
    search: VisitSearch<'_>,
) -> Result<Vec<Visit>, ApiError> {
    let cutoff = config(&state.settings).await?.cutoff();
    let rows = sqlx::query_as(
        "SELECT profile_name, title, url, started_at, seconds FROM browser_visits
         WHERE started_at > $1
           AND started_at <= $2
           AND started_at >= $6
           AND started_at + make_interval(secs => seconds) >= $3
           AND ($4::text IS NULL
                OR strpos(lower(concat_ws(' ', title, url, profile_name)), lower($4)) > 0)
         ORDER BY started_at DESC
         LIMIT $5",
    )
    .bind(cutoff)
    .bind(Timestamp(search.until))
    .bind(Timestamp(search.since))
    .bind(search.text)
    .bind(search.limit)
    // No visit is longer than this, and the index can use it.
    .bind(Timestamp(
        search.since - chrono::Duration::seconds(MAX_VISIT_SECONDS),
    ))
    .fetch_all(state.db.pool()?)
    .await?;
    Ok(rows)
}

/// Deletes visits past the retention limit and returns how many.
pub async fn prune(state: &AppState) -> Result<u64, ApiError> {
    let cutoff = strict_config(&state.settings).await?.cutoff();
    let done = sqlx::query("DELETE FROM browser_visits WHERE started_at <= $1")
        .bind(cutoff)
        .execute(state.db.pool()?)
        .await?;
    Ok(done.rows_affected())
}

/// Hourly, so visits still expire once the user has turned recording off and
/// nothing new arrives.
pub fn jobs() -> Vec<JobDefinition> {
    vec![JobDefinition {
        name: "browsing-history-expiry".into(),
        description: "Every hour, delete recorded browsing history older than the limit you set."
            .into(),
        schedule: every_hours(1),
        lease: None,
        lane: JobLane::Independent,
        run: Arc::new(|ctx| {
            Box::pin(async move {
                let deleted = prune(&ctx.state).await.map_err(|e| format!("{e:?}"))?;
                Ok(JobResult {
                    detail: Some(format!("deleted {deleted} visits")),
                    skipped: deleted == 0,
                    ..JobResult::default()
                })
            })
        }),
    }]
}

#[derive(Deserialize)]
struct RecordBody {
    profile: BrowserProfile,
    visits: Vec<Value>,
}

/// `POST /browser/history`, called by the extension's host with the browser
/// token. A visit that doesn't parse is skipped, because the extension would
/// otherwise send the same batch forever.
pub(super) async fn record_route(
    _: BrowserToken,
    State(state): State<AppState>,
    body: Body,
) -> ApiResult<Json<Value>> {
    let body = read_body(body, MAX_BATCH_BYTES, "too many visits at once").await?;
    let body: RecordBody = json_body(&body)?;
    let profile = parse_profile(Some(&body.profile.id), Some(&body.profile.name))
        .ok_or_else(|| ApiError::bad_request("profile id and name required"))?;
    let visits = body
        .visits
        .into_iter()
        .take(MAX_BATCH)
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect();
    let config = strict_config(&state.settings).await?;
    let saved = save_visits(state.db.pool()?, &config, &profile, visits).await?;
    Ok(Json(json!({ "saved": saved })))
}

/// `/api/sidecar/api/browser-history`, for Settings. It says how much is
/// stored, not what.
pub fn settings_router() -> Router<AppState> {
    Router::new().route(
        "/",
        get(status_route).put(save_route).delete(delete_all_route),
    )
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HistoryStatus {
    retention_days: i64,
    count: i64,
    oldest_at: Option<Timestamp>,
}

async fn status(state: &AppState) -> ApiResult<Json<HistoryStatus>> {
    let config = config(&state.settings).await?;
    let (count, oldest_at) = sqlx::query_as(
        "SELECT count(*), min(started_at) FROM browser_visits WHERE started_at > $1",
    )
    .bind(config.cutoff())
    .fetch_one(state.db.pool()?)
    .await?;
    Ok(Json(HistoryStatus {
        retention_days: config.retention_days.clamp(1, MAX_RETENTION_DAYS),
        count,
        oldest_at,
    }))
}

async fn status_route(State(state): State<AppState>) -> ApiResult<Json<HistoryStatus>> {
    status(&state).await
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveBody {
    retention_days: i64,
}

/// A shorter limit deletes what is now too old right away.
async fn save_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<HistoryStatus>> {
    let days = json_body::<SaveBody>(&body)?.retention_days;
    if !(1..=MAX_RETENTION_DAYS).contains(&days) {
        return Err(ApiError::bad_request(format!(
            "retentionDays must be from 1 to {MAX_RETENTION_DAYS}"
        )));
    }
    change_config(&state.settings, move |config| config.retention_days = days).await?;
    prune(&state).await?;
    status(&state).await
}

async fn delete_all_route(State(state): State<AppState>) -> ApiResult<Json<HistoryStatus>> {
    // Saved first, so a visit arriving during the delete is refused. The
    // delete runs even when settings.json can't be written.
    let now = Timestamp::now();
    let marked = change_config(&state.settings, move |config| config.cleared_at = Some(now)).await;
    sqlx::query("DELETE FROM browser_visits")
        .execute(state.db.pool()?)
        .await?;
    marked?;
    status(&state).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_the_origin_and_path_of_an_address() {
        assert_eq!(
            clean_url("https://me:pw@example.com:8443/a/b?token=1#frag").as_deref(),
            Some("https://example.com:8443/a/b")
        );
    }

    #[test]
    fn refuses_anything_but_a_web_page() {
        for url in ["file:///etc/passwd", "chrome://settings", "nonsense"] {
            assert_eq!(clean_url(url), None, "{url}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_CHARS));
        assert_eq!(clean_url(&long), None);
    }

    #[test]
    fn strips_hidden_characters_from_a_title_and_caps_it() {
        assert_eq!(clean_title(" In\u{200B}box\n"), "Inbox");
        assert_eq!(clean_title(&"x".repeat(1000)).len(), MAX_TITLE_CHARS);
    }

    #[test]
    fn a_hand_edited_retention_stays_inside_the_limits() {
        let cutoff = |retention_days| {
            HistoryConfig {
                retention_days,
                cleared_at: None,
            }
            .cutoff()
            .0
        };
        assert!(cutoff(-5) < Utc::now());
        assert!(cutoff(i64::MAX) > Utc::now() - chrono::Duration::days(MAX_RETENTION_DAYS + 1));
    }
}
