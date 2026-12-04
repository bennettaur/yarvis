//! Alarms that take over the screen when they ring.
//!
//! The server owns the list and decides when an alarm is due ([`AlarmScheduler`]).
//! Ringing is the clients' job: [`fire_alarm`] puts an `alarm.fire` event on
//! the event log, and each client raises its takeover off it, since a
//! throttled background webview can't be trusted to time one.
//! [`release_alarm`] puts `alarm.release` there to stop it.

pub mod tools;

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use tokio::sync::broadcast;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::{is_web_link, json_body, parse_uuid};
use crate::AppState;
use crate::db_notify::{DbNotice, DbNotify};
use crate::error::{ApiError, ApiResult};
use crate::events::EventLog;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "alarm_status", rename_all = "snake_case")]
pub enum AlarmStatus {
    Scheduled,
    Fired,
    Acknowledged,
    Cancelled,
}

impl AlarmStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Fired => "fired",
            Self::Acknowledged => "acknowledged",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Who set an alarm: the user in the app, a chat turn, or a heads-down pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "kebab-case")]
#[sqlx(type_name = "alarm_source", rename_all = "kebab-case")]
pub enum AlarmSource {
    App,
    Chat,
    HeadsDown,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct AlarmRow {
    pub id: Uuid,
    pub label: String,
    pub fire_at: Timestamp,
    pub sound: bool,
    pub meet_link: Option<String>,
    pub status: AlarmStatus,
    pub source: AlarmSource,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// An alarm as the app sees it, with the fire time in epoch ms.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Alarm {
    pub id: Uuid,
    pub label: String,
    pub fire_at_ms: i64,
    pub sound: bool,
    pub meet_link: Option<String>,
    pub status: AlarmStatus,
    pub source: AlarmSource,
}

impl From<AlarmRow> for Alarm {
    fn from(row: AlarmRow) -> Self {
        Self {
            id: row.id,
            label: row.label,
            fire_at_ms: row.fire_at.0.timestamp_millis(),
            sound: row.sound,
            meet_link: row.meet_link,
            status: row.status,
            source: row.source,
        }
    }
}

/// An alarm as the clients' takeovers read it off `alarm.fire`
/// (`src-tauri/src/alarms.rs`, `apps/macos/.../AlarmBook.swift`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RingPayload {
    pub id: Uuid,
    pub label: String,
    pub fire_at_ms: i64,
    pub sound: bool,
    pub meet_link: Option<String>,
    pub status: AlarmStatus,
}

/// The longest label the takeover and notification show; past it, cut.
const MAX_RING_LABEL_CHARS: usize = 500;

impl AlarmRow {
    /// What the clients ring with. Fails for a Join link that isn't a web
    /// link: the takeover would open it, and no retry makes it ringable.
    pub fn to_ring_payload(&self) -> Result<RingPayload, String> {
        if let Some(link) = &self.meet_link
            && !is_web_link(link)
        {
            return Err("its meetLink isn't an http(s) link".into());
        }
        Ok(RingPayload {
            id: self.id,
            label: self.label.chars().take(MAX_RING_LABEL_CHARS).collect(),
            fire_at_ms: self.fire_at.0.timestamp_millis(),
            sound: self.sound,
            meet_link: self.meet_link.clone(),
            status: self.status,
        })
    }
}

/// Rings an alarm on every client. They raise their takeover straight off
/// the `alarm.fire` event, so the alarm must already be marked fired.
pub async fn fire_alarm(events: &EventLog, alarm: &RingPayload) -> Result<(), String> {
    let data = serde_json::to_value(alarm).map_err(|e| e.to_string())?;
    events
        .append(None, "alarm.fire", data)
        .await
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Tells every client to stop ringing an alarm and hand the window back. A
/// no-op on a client where it isn't ringing.
pub async fn release_alarm(events: &EventLog, id: Uuid) -> Result<(), String> {
    events
        .append(None, "alarm.release", serde_json::json!({ "id": id }))
        .await
        .map(drop)
        .map_err(|e| e.to_string())
}

/// The [`crate::db_notify`] channel changes to the `alarms` table arrive on.
/// Every write to the table, from this server, the sidecar's chat tools or another
/// instance, reaches the stream and the scheduler that way, and only that way.
pub const CHANNEL: &str = "yarvis_alarms";

/// What the alarm stream sends. The app re-reads the list on `changed`.
const CHANGED_DATA: &str = r#"{"type":"changed"}"#;
const PING_DATA: &str = r#"{"type":"ping"}"#;

/// A meeting alarm's label and lead time. `src/lib/calendarAlarms.ts` uses the
/// same ones, so the calendar shows an alarm an agent set as already set.
const MEETING_LABEL_PREFIX: &str = "Meeting: ";
const MEETING_LEAD: chrono::TimeDelta = chrono::TimeDelta::minutes(1);
/// How far apart two fire times can be and still be the same meeting's alarm.
const MEETING_FIRE_TOLERANCE_MS: i64 = 90_000;

/// The list is a history too; past this many, only the newest show.
const MAX_LISTED: i64 = 500;

/// Every alarm, newest [`MAX_LISTED`], in creation order.
pub async fn list_alarms(db: &PgPool) -> sqlx::Result<Vec<AlarmRow>> {
    sqlx::query_as(
        "SELECT * FROM (SELECT * FROM alarms ORDER BY created_at DESC LIMIT $1) newest
         ORDER BY created_at ASC",
    )
    .bind(MAX_LISTED)
    .fetch_all(db)
    .await
}

/// Alarms still to ring or ringing now, soonest first.
pub async fn list_pending_alarms(db: &PgPool) -> sqlx::Result<Vec<AlarmRow>> {
    sqlx::query_as(
        "SELECT * FROM alarms WHERE status IN ('scheduled', 'fired') ORDER BY fire_at ASC",
    )
    .fetch_all(db)
    .await
}

pub async fn get_alarm(db: &PgPool, id: Uuid) -> sqlx::Result<Option<AlarmRow>> {
    sqlx::query_as("SELECT * FROM alarms WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

pub struct NewAlarm {
    pub label: String,
    pub fire_at: Timestamp,
    /// Rings with sound when `None`.
    pub sound: Option<bool>,
    pub meet_link: Option<String>,
    pub source: AlarmSource,
}

pub async fn create_alarm(db: &PgPool, input: NewAlarm) -> sqlx::Result<AlarmRow> {
    sqlx::query_as(
        "INSERT INTO alarms (label, fire_at, sound, meet_link, source)
         VALUES ($1, $2, $3, $4, $5) RETURNING *",
    )
    .bind(input.label)
    .bind(input.fire_at)
    .bind(input.sound.unwrap_or(true))
    .bind(input.meet_link)
    .bind(input.source)
    .fetch_one(db)
    .await
}

pub fn meeting_alarm_label(title: &str) -> String {
    format!("{MEETING_LABEL_PREFIX}{title}")
}

/// When a meeting starting at `start` should ring.
pub fn meeting_fire_at(start: Timestamp) -> Timestamp {
    Timestamp(start.0 - MEETING_LEAD)
}

/// An alarm already made for this meeting, matched the way the calendar
/// matches it. Any status counts, so an alarm the user cancelled or
/// acknowledged isn't set again behind their back.
pub async fn find_meeting_alarm(
    db: &PgPool,
    label: &str,
    fire_at: Timestamp,
) -> sqlx::Result<Option<AlarmRow>> {
    sqlx::query_as(
        "SELECT * FROM alarms WHERE label = $1
           AND abs(extract(epoch FROM fire_at - $2)) * 1000 < $3
         LIMIT 1",
    )
    .bind(label)
    .bind(fire_at)
    .bind(MEETING_FIRE_TOLERANCE_MS as f64)
    .fetch_optional(db)
    .await
}

/// Why an alarm's status couldn't change: there is no such alarm, or it is
/// past that step.
#[derive(Debug, PartialEq, Eq)]
pub enum AlarmChangeError {
    NotFound,
    Conflict(AlarmStatus),
}

/// Moves an alarm from one of `from` to `to` (and `fire_at`, for a snooze).
/// The status check is part of the update, so a click on a stale overlay
/// can't bring back an alarm the user already dealt with.
async fn change_alarm_status(
    db: &PgPool,
    events: &EventLog,
    id: Uuid,
    from: &[AlarmStatus],
    to: AlarmStatus,
    fire_at: Option<Timestamp>,
) -> sqlx::Result<Result<AlarmRow, AlarmChangeError>> {
    let row: Option<AlarmRow> = sqlx::query_as(
        "UPDATE alarms SET status = $1, fire_at = coalesce($2, fire_at), updated_at = now()
         WHERE id = $3 AND status = ANY($4) RETURNING *",
    )
    .bind(to)
    .bind(fire_at)
    .bind(id)
    .bind(from)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else {
        return Ok(Err(match get_alarm(db, id).await? {
            Some(current) => AlarmChangeError::Conflict(current.status),
            None => AlarmChangeError::NotFound,
        }));
    };
    // Released whatever the status was: the scheduler may have fired it between
    // the user's click and this update, and releasing an alarm that isn't
    // ringing does nothing. The webview releases it too, so a failure here
    // leaves it to the webview.
    if let Err(e) = release_alarm(events, id).await {
        tracing::error!("[alarms] releasing on the clients failed: {e}");
    }
    Ok(Ok(row))
}

pub async fn acknowledge_alarm(
    db: &PgPool,
    events: &EventLog,
    id: Uuid,
) -> sqlx::Result<Result<AlarmRow, AlarmChangeError>> {
    change_alarm_status(
        db,
        events,
        id,
        &[AlarmStatus::Fired],
        AlarmStatus::Acknowledged,
        None,
    )
    .await
}

pub async fn cancel_alarm(
    db: &PgPool,
    events: &EventLog,
    id: Uuid,
) -> sqlx::Result<Result<AlarmRow, AlarmChangeError>> {
    change_alarm_status(
        db,
        events,
        id,
        &[AlarmStatus::Scheduled, AlarmStatus::Fired],
        AlarmStatus::Cancelled,
        None,
    )
    .await
}

pub async fn snooze_alarm(
    db: &PgPool,
    events: &EventLog,
    id: Uuid,
    minutes: u32,
) -> sqlx::Result<Result<AlarmRow, AlarmChangeError>> {
    let fire_at = Timestamp(chrono::Utc::now() + chrono::TimeDelta::minutes(minutes.into()));
    change_alarm_status(
        db,
        events,
        id,
        &[AlarmStatus::Fired],
        AlarmStatus::Scheduled,
        Some(fire_at),
    )
    .await
}

/// Marks every scheduled alarm due by `now` as fired and returns them. One
/// update, so two instances sharing a database can't both ring the same alarm.
pub async fn claim_due_alarms(db: &PgPool, now: Timestamp) -> sqlx::Result<Vec<AlarmRow>> {
    sqlx::query_as(
        "UPDATE alarms SET status = 'fired', updated_at = $1
         WHERE status = 'scheduled' AND fire_at <= $1 RETURNING *",
    )
    .bind(now)
    .fetch_all(db)
    .await
}

/// Puts a fired alarm the clients couldn't be told about back on the schedule,
/// so the next check tries again. Only while it is still fired: the user may
/// have dealt with it in the meantime.
pub async fn unclaim_alarm(db: &PgPool, id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE alarms SET status = 'scheduled', updated_at = now()
         WHERE id = $1 AND status = 'fired'",
    )
    .bind(id)
    .execute(db)
    .await
    .map(drop)
}

/// When the next scheduled alarm is due, or `None` when none is.
pub async fn next_due_at(db: &PgPool) -> sqlx::Result<Option<Timestamp>> {
    let (at,): (Option<Timestamp>,) =
        sqlx::query_as("SELECT min(fire_at) FROM alarms WHERE status = 'scheduled'")
            .fetch_one(db)
            .await?;
    Ok(at)
}

/// The longest the scheduler sleeps between checks: a timer set for the next
/// alarm can come back late after the machine sleeps. Changes from any
/// process arrive as notices, so they don't need this.
pub const MAX_WAIT: Duration = Duration::from_secs(30);

/// How soon it tries again to ring an alarm it couldn't, e.g. while the event
/// log's database is down.
pub const FIRE_RETRY: Duration = Duration::from_secs(5);

/// Hands a fired alarm to the clients.
pub type FireFn = Arc<dyn Fn(RingPayload) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// Rings alarms when they come due. It sleeps until the next alarm is due,
/// [`MAX_WAIT`] at most, or until the table changes.
///
/// Runs only on the instance with background workers: a second one sharing
/// the database would only race it for each alarm.
#[derive(Clone)]
pub struct AlarmScheduler {
    db: yarvis_db::Db,
    notify: DbNotify,
    fire: FireFn,
}

impl AlarmScheduler {
    pub fn new(db: yarvis_db::Db, notify: DbNotify, fire: FireFn) -> Self {
        Self { db, notify, fire }
    }

    /// Rings through the server's own event log.
    pub fn for_state(state: &AppState) -> Self {
        let events = state.events.clone();
        let fire: FireFn = Arc::new(move |alarm| {
            let events = events.clone();
            Box::pin(async move { fire_alarm(&events, &alarm).await })
        });
        Self::new(state.db.clone(), state.db_notify.clone(), fire)
    }

    /// Runs one check and returns how long to wait before the next.
    pub async fn tick(&self) -> Duration {
        self.check_once().await.wait
    }

    async fn check_once(&self) -> Checked {
        match self.check().await {
            Ok(checked) => checked,
            Err(e) => {
                tracing::error!("[alarms] scheduler check failed: {e}");
                Checked {
                    wait: MAX_WAIT,
                    retrying: false,
                }
            }
        }
    }

    async fn check(&self) -> Result<Checked, String> {
        let db = self.db.pool().map_err(|e| e.to_string())?;
        let due = claim_due_alarms(db, Timestamp::now())
            .await
            .map_err(|e| e.to_string())?;
        let mut failed = 0;
        for row in &due {
            let alarm = match row.to_ring_payload() {
                Ok(alarm) => alarm,
                Err(e) => {
                    // Left fired: a retry would fail the same way forever. The
                    // user can still dismiss it from the list.
                    tracing::error!("[alarms] alarm {} can't ring: {e}", row.id);
                    continue;
                }
            };
            match (self.fire)(alarm).await {
                Ok(()) => {}
                Err(e) => {
                    failed += 1;
                    tracing::error!("[alarms] ringing on the clients failed: {e}");
                    // A failed unclaim leaves this one fired without ringing,
                    // but mustn't stop the rest from ringing.
                    if let Err(e) = unclaim_alarm(db, row.id).await {
                        tracing::error!("[alarms] couldn't put alarm {} back: {e}", row.id);
                    }
                }
            }
        }
        let mut wait = MAX_WAIT;
        if let Some(next) = next_due_at(db).await.map_err(|e| e.to_string())? {
            let ms = (next.0 - chrono::Utc::now()).num_milliseconds().max(0);
            wait = wait.min(Duration::from_millis(ms as u64));
        }
        let retrying = failed > 0;
        if retrying {
            wait = wait.max(FIRE_RETRY);
        }
        Ok(Checked { wait, retrying })
    }

    /// Checks forever, sleeping between checks. Subscribed before the first
    /// check, so a change made during one is queued for the next.
    pub async fn run(self) {
        let mut changes = self.notify.subscribe(CHANNEL);
        loop {
            let checked = self.check_once().await;
            if checked.retrying {
                // Putting an alarm back is itself a change, so listening now
                // would retry at once, over and over. Notices that arrive
                // during this sleep are dropped, so an alarm created now
                // rings up to FIRE_RETRY late; the next check still reads it.
                tokio::time::sleep(checked.wait).await;
                changes = changes.resubscribe();
                continue;
            }
            tokio::select! {
                () = tokio::time::sleep(checked.wait) => {}
                // Its own claim comes back here too, which costs one empty check.
                changed = next_change(&mut changes) => {
                    if changed.is_none() {
                        // Can't happen while `self.notify` holds the sender;
                        // fall back to the timer rather than spin.
                        tokio::time::sleep(checked.wait).await;
                    }
                }
            }
        }
    }
}

/// Waits for the next notice, which always means re-read: a change, a resync,
/// or notices lost to a full queue. A burst already queued counts as one.
/// `None` once the channel is closed. Cancel-safe.
async fn next_change(rx: &mut broadcast::Receiver<DbNotice>) -> Option<()> {
    if let Err(broadcast::error::RecvError::Closed) = rx.recv().await {
        return None;
    }
    // Anything queued behind it is covered by the same re-read.
    while let Ok(_) | Err(broadcast::error::TryRecvError::Lagged(_)) = rx.try_recv() {}
    Some(())
}

/// One check's outcome: how long to wait, and whether that wait is a retry
/// after a failed ring.
struct Checked {
    wait: Duration,
    retrying: bool,
}

/// Starts the scheduler on its own task. The caller decides whether this
/// instance runs background work.
pub fn start_scheduler(state: &AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(AlarmScheduler::for_state(state).run())
}

/// The alarm list, under `/api/alarms`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route).post(create_route))
        .route("/stream", get(stream_route))
        .route("/{id}/acknowledge", post(acknowledge_route))
        .route("/{id}/cancel", post(cancel_route))
        .route("/{id}/snooze", post(snooze_route))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Json<Vec<Alarm>>> {
    let rows = list_alarms(state.db.pool()?).await?;
    Ok(Json(rows.into_iter().map(Alarm::from).collect()))
}

/// zod's limits from the sidecar's schemas, in code points.
const MAX_LABEL_LEN: usize = 300;
const MAX_MEET_LINK_LEN: usize = 2000;
const MAX_SNOOZE_MINUTES: f64 = 24.0 * 60.0;

/// The largest integer a JavaScript number holds exactly, which zod's
/// `.int()` required.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    label: String,
    /// A number, not an integer type: JSON's `5.0` is an integer to zod.
    fire_at_ms: f64,
    sound: Option<bool>,
    meet_link: Option<String>,
}

fn is_whole(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER
}

async fn create_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Alarm>)> {
    let body: CreateBody = json_body(&body)?;
    let label = body.label.trim();
    if label.is_empty() {
        return Err(ApiError::bad_request("label can't be empty"));
    }
    if label.chars().count() > MAX_LABEL_LEN {
        return Err(ApiError::bad_request(format!(
            "label is longer than {MAX_LABEL_LEN} characters"
        )));
    }
    if !is_whole(body.fire_at_ms) || body.fire_at_ms <= 0.0 {
        return Err(ApiError::bad_request("fireAtMs must be a positive integer"));
    }
    let fire_at = chrono::DateTime::from_timestamp_millis(body.fire_at_ms as i64)
        .map(Timestamp)
        .ok_or_else(|| ApiError::bad_request("fireAtMs is out of range"))?;
    if let Some(link) = &body.meet_link {
        check_meet_link(link)?;
    }
    let row = create_alarm(
        state.db.pool()?,
        NewAlarm {
            label: label.to_string(),
            fire_at,
            sound: body.sound,
            meet_link: body.meet_link,
            source: AlarmSource::App,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(Alarm::from(row))))
}

/// Opened by the Join button, so only a web link.
fn check_meet_link(link: &str) -> ApiResult<()> {
    if link.chars().count() > MAX_MEET_LINK_LEN {
        return Err(ApiError::bad_request(format!(
            "meetLink is longer than {MAX_MEET_LINK_LEN} characters"
        )));
    }
    if url::Url::parse(link).is_err() {
        return Err(ApiError::bad_request("meetLink must be a URL"));
    }
    if !is_web_link(link) {
        return Err(ApiError::bad_request("meetLink must be an http(s) link"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct SnoozeBody {
    minutes: f64,
}

fn not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "no alarm with that id")
}

/// A malformed id names no alarm, so it is a 404 rather than a 400.
fn alarm_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(not_found)
}

fn respond(result: Result<AlarmRow, AlarmChangeError>) -> ApiResult<Json<Alarm>> {
    match result {
        Ok(row) => Ok(Json(Alarm::from(row))),
        Err(AlarmChangeError::NotFound) => Err(not_found()),
        Err(AlarmChangeError::Conflict(status)) => Err(ApiError::conflict(format!(
            "the alarm is already {}",
            status.as_str()
        ))),
    }
}

async fn acknowledge_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Alarm>> {
    let id = alarm_id(&id)?;
    respond(acknowledge_alarm(state.db.pool()?, &state.events, id).await?)
}

async fn cancel_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Alarm>> {
    let id = alarm_id(&id)?;
    respond(cancel_alarm(state.db.pool()?, &state.events, id).await?)
}

async fn snooze_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Alarm>> {
    // The body is checked before the id, so a bad body on an unknown alarm
    // stays the 400 clients already see, not a 404.
    let body: SnoozeBody = json_body(&body)?;
    if !is_whole(body.minutes) || !(1.0..=MAX_SNOOZE_MINUTES).contains(&body.minutes) {
        return Err(ApiError::bad_request(
            "minutes must be a whole number from 1 to 1440",
        ));
    }
    let id = alarm_id(&id)?;
    let minutes = body.minutes as u32;
    respond(snooze_alarm(state.db.pool()?, &state.events, id, minutes).await?)
}

/// How long the stream stays quiet before it sends a ping, so proxies and the
/// page can tell a live connection from a dead one.
const HEARTBEAT: Duration = Duration::from_secs(25);

/// How long a new stream waits for the database listener to be ready.
const LISTEN_WAIT: Duration = Duration::from_secs(5);

/// Live updates. Forward only: a page that reconnects re-reads the list.
async fn stream_route(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let changes = state.db_notify.subscribe(CHANNEL);
    // Start only once LISTEN is active, so a change made after the page has
    // connected is never missed. Past the limit, stream anyway.
    if state.db.is_ready() {
        let _ = tokio::time::timeout(LISTEN_WAIT, state.db_notify.listening()).await;
    }
    let stream = futures_util::stream::unfold(changes, |mut changes| async move {
        let data = match tokio::time::timeout(HEARTBEAT, next_change(&mut changes)).await {
            Ok(Some(())) => CHANGED_DATA,
            Ok(None) => return None,
            Err(_) => PING_DATA,
        };
        Some((Ok(Event::default().data(data)), changes))
    });
    Sse::new(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(label: &str, meet_link: Option<&str>) -> AlarmRow {
        AlarmRow {
            id: Uuid::nil(),
            label: label.into(),
            fire_at: Timestamp::now(),
            sound: true,
            meet_link: meet_link.map(str::to_string),
            status: AlarmStatus::Fired,
            source: AlarmSource::Chat,
            created_at: Timestamp::now(),
            updated_at: Timestamp::now(),
        }
    }

    #[test]
    fn rings_with_the_join_link() {
        let alarm = row("Meeting: Standup", Some("https://meet.google.com/abc"))
            .to_ring_payload()
            .unwrap();
        let json = serde_json::to_value(&alarm).unwrap();
        assert_eq!(json["meetLink"], "https://meet.google.com/abc");
        assert_eq!(json["status"], "fired");
        assert_eq!(json["label"], "Meeting: Standup");
    }

    #[test]
    fn refuses_a_join_link_that_isnt_a_web_link() {
        assert!(
            row("x", Some("file:///etc/passwd"))
                .to_ring_payload()
                .is_err()
        );
    }

    #[test]
    fn cuts_a_long_label() {
        let alarm = row(&"é".repeat(2_000), None).to_ring_payload().unwrap();
        assert_eq!(alarm.label.chars().count(), MAX_RING_LABEL_CHARS);
    }

    #[test]
    fn stream_payloads_are_the_json_the_app_reads() {
        for (data, kind) in [(CHANGED_DATA, "changed"), (PING_DATA, "ping")] {
            let value: serde_json::Value = serde_json::from_str(data).unwrap();
            assert_eq!(value["type"], kind);
        }
    }
}
