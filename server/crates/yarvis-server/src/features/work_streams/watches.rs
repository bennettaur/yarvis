//! Watches: work streams that wait for something to happen ("tell me when
//! Alex merges his PRs") rather than work to push. Ported from
//! `sidecar/src/workStreams/watches.ts`.
//!
//! A heads-down pass is given the ones due a check, looks with its read tools,
//! and reports back with `report_watch`. A watch that is met tells the user
//! and closes; one that reaches its expiry closes and says so. The cadence is
//! the stream's own `wake_at`, so no scheduler beyond the heads-down loop is
//! involved.

use chrono::Duration;
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::service::{OPEN_STREAM_STATUSES, WatchFields, WorkStream, emit_watch_closed};
use super::types::WorkStreamNote;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::raise::{RaisableKind, RaiseAttention, raise_attention};
use crate::features::attention::service::AttentionCategory;
use crate::features::heads_down::routines::parse_every;

/// Passes can be minutes apart; a watch checked on every one would crowd out the work.
pub const MIN_WATCH_EVERY_MINUTES: i64 = 15;
pub const MAX_WATCH_EVERY_MINUTES: i64 = 7 * 24 * 60;
/// A watch nobody remembers setting shouldn't go off months later.
pub const MAX_WATCH_MINUTES: i64 = 30 * 24 * 60;
pub const DEFAULT_WATCH_EVERY: &str = "1h";
pub const DEFAULT_WATCH_EXPIRES_IN: &str = "7d";
/// Checks one pass takes on, most overdue first; the rest wait for the next pass.
pub const MAX_WATCHES_PER_PASS: i64 = 5;

/// Fixed headings for the bell items. The watch's title, written by a chat
/// turn, goes in the body so it can't pose as app text.
pub const WATCH_MET_TITLE: &str = "A watch went off";
pub const WATCH_EXPIRED_TITLE: &str = "A watch expired";

/// What the user wrote, before it is checked: durations like `30m`, `3h` or `2d`.
#[derive(Debug, Clone, Default)]
pub struct WatchRequest {
    pub condition: String,
    pub every: Option<String>,
    pub expires_in: Option<String>,
}

/// Turns a request into the stored fields, or says what is wrong with it.
pub fn watch_fields(request: &WatchRequest, now: Timestamp) -> Result<WatchFields, String> {
    let condition = request.condition.trim();
    if condition.is_empty() {
        return Err("a watch needs a condition".into());
    }
    let every = parse_every(request.every.as_deref().unwrap_or(DEFAULT_WATCH_EVERY))
        .filter(|m| (MIN_WATCH_EVERY_MINUTES..=MAX_WATCH_EVERY_MINUTES).contains(m))
        .ok_or("every must be a duration from 15m to 7d, such as 30m, 3h or 1d")?;
    let lifetime = parse_every(
        request
            .expires_in
            .as_deref()
            .unwrap_or(DEFAULT_WATCH_EXPIRES_IN),
    )
    .filter(|m| (every..=MAX_WATCH_MINUTES).contains(m))
    .ok_or(
        "expiresIn must be a duration such as 1d or 7d, no shorter than every and at most 30d",
    )?;
    Ok(WatchFields {
        condition: condition.to_string(),
        every_minutes: every as i32,
        expires_at: minutes_after(now, lifetime),
    })
}

fn minutes_after(at: Timestamp, minutes: i64) -> Timestamp {
    Timestamp(at.0 + Duration::minutes(minutes))
}

// A macro rather than a const, so queries can `concat!` it into a static string.
macro_rules! open_watch {
    () => {
        "kind = 'watch' AND status = ANY($1)"
    };
}

macro_rules! still_live {
    () => {
        concat!(
            "id = $2 AND ",
            open_watch!(),
            " AND paused_at IS NULL AND expires_at > $3"
        )
    };
}

/// Open, unpaused watches due a check at `now`, those waiting longest first. A
/// watch never checked has no `wake_at` and goes first.
pub async fn due_watches(db: &PgPool, now: Timestamp, limit: i64) -> sqlx::Result<Vec<WorkStream>> {
    sqlx::query_as(concat!(
        "SELECT * FROM work_streams
         WHERE ",
        open_watch!(),
        " AND paused_at IS NULL AND expires_at > $2
           AND (wake_at IS NULL OR wake_at <= $2)
         ORDER BY wake_at ASC NULLS FIRST, created_at ASC
         LIMIT $3"
    ))
    .bind(OPEN_STREAM_STATUSES.to_vec())
    .bind(now)
    .bind(limit)
    .fetch_all(db)
    .await
}

fn watch_dedupe_key(watch: &WorkStream) -> String {
    format!("watch:{}", watch.id)
}

fn watch_alert(
    watch: &WorkStream,
    title: &str,
    body: String,
    nav: AttentionNavTarget,
) -> RaiseAttention {
    RaiseAttention {
        body: Some(body),
        nav_target: Some(nav),
        dedupe_key: Some(watch_dedupe_key(watch)),
        ..RaiseAttention::new(
            watch.category.unwrap_or(AttentionCategory::General),
            RaisableKind::Message,
            title,
        )
    }
}

/// Closes every open watch past its expiry, paused ones included, and tells
/// the user about each. Claimed in one update, so two passes can't both report
/// one.
pub async fn expire_watches(db: &PgPool, now: Timestamp) -> sqlx::Result<Vec<WorkStream>> {
    let expired: Vec<WorkStream> = sqlx::query_as(concat!(
        "UPDATE work_streams SET status = 'dropped', closed_at = $2, updated_at = $2
         WHERE ",
        open_watch!(),
        " AND expires_at <= $2 RETURNING *"
    ))
    .bind(OPEN_STREAM_STATUSES.to_vec())
    .bind(now)
    .fetch_all(db)
    .await?;
    for watch in &expired {
        emit_watch_closed(db, watch).await;
        let body = format!(
            "{}\nNothing seen before it expired, so it stopped watching for: {}",
            watch.title,
            watch.watch_condition.as_deref().unwrap_or_default()
        );
        raise_attention(
            db,
            watch_alert(
                watch,
                WATCH_EXPIRED_TITLE,
                body,
                AttentionNavTarget::HeadsDown,
            ),
        )
        .await?;
    }
    Ok(expired)
}

/// Pushes the next check of the watches a pass was given back by their
/// cadence when the pass starts. A report overwrites it; a watch the pass
/// couldn't check waits its cadence instead of taking a slot on every pass.
pub async fn mark_watches_offered(db: &PgPool, ids: &[Uuid], now: Timestamp) -> sqlx::Result<()> {
    if ids.is_empty() {
        return Ok(());
    }
    sqlx::query(concat!(
        "UPDATE work_streams
         SET wake_at = $2::timestamptz + watch_every_minutes * interval '1 minute'
         WHERE id = ANY($3) AND ",
        open_watch!(),
        ""
    ))
    .bind(OPEN_STREAM_STATUSES.to_vec())
    .bind(now)
    .bind(ids)
    .execute(db)
    .await?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct WatchCheck {
    pub met: bool,
    /// What the check found, in the pass's words.
    pub finding: String,
    /// Where clicking the bell item goes when the watch is met; the Heads down
    /// page otherwise.
    pub nav_target: Option<AttentionNavTarget>,
}

/// Records one check of a watch. Met: tells the user and closes it as done.
/// Not met: keeps what was found and moves the next check on by its cadence.
/// The finding goes in `waiting_on`, which the stream's card already shows,
/// rather than the notes, which would grow by one on every check. `None`, with
/// nothing written or raised, when the watch is gone, closed, expired, or
/// paused by the user since it was read.
pub async fn record_watch_check(
    db: &PgPool,
    watch: &WorkStream,
    check: WatchCheck,
    now: Timestamp,
) -> sqlx::Result<Option<WorkStream>> {
    let finding = check.finding.trim().to_string();
    // Checked in the update itself, so a watch the user drops mid-pass can't come back as "went off".
    if !check.met {
        let every = watch
            .watch_every_minutes
            .map(i64::from)
            .unwrap_or(MIN_WATCH_EVERY_MINUTES);
        return sqlx::query_as(concat!(
            "UPDATE work_streams SET waiting_on = $4, wake_at = $5, updated_at = $3
             WHERE ",
            still_live!(),
            " RETURNING *"
        ))
        .bind(OPEN_STREAM_STATUSES.to_vec())
        .bind(watch.id)
        .bind(now)
        .bind((!finding.is_empty()).then_some(&finding))
        .bind(minutes_after(now, every))
        .fetch_optional(db)
        .await;
    }
    let mut notes = watch.notes.clone();
    notes.push(WorkStreamNote {
        at: now.to_js_string(),
        text: format!("Condition met: {finding}"),
    });
    let closed: Option<WorkStream> = sqlx::query_as(concat!(
        "UPDATE work_streams SET status = 'done', waiting_on = NULL, notes = $4,
            closed_at = $3, updated_at = $3
         WHERE ",
        still_live!(),
        " RETURNING *"
    ))
    .bind(OPEN_STREAM_STATUSES.to_vec())
    .bind(watch.id)
    .bind(now)
    .bind(Json(notes))
    .fetch_optional(db)
    .await?;
    let Some(closed) = closed else {
        return Ok(None);
    };
    emit_watch_closed(db, &closed).await;
    raise_attention(
        db,
        watch_alert(
            watch,
            WATCH_MET_TITLE,
            format!("{}\n{finding}", watch.title),
            check.nav_target.unwrap_or(AttentionNavTarget::HeadsDown),
        ),
    )
    .await?;
    Ok(Some(closed))
}
