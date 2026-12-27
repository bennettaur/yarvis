//! Making reports, reading them back, and how often they are made.

use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::github::GithubClient;

use super::missed::add_comments;
use super::numbers::{ReportNumbers, gather_numbers};
use super::own_prs::linked_prs;
use super::period::{Period, ReportDays, ReportSchedule, last_finished_period, period_up_to};
use super::suggestions::{
    ReportSuggestions, get_suggestions, settle_suggestions, start_suggestions,
};
use crate::AppState;
use crate::features::agent_runs::service::RunDeps;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::jobs::github_review_sync::sync_reviews_since;
use crate::features::review_workspaces::rereview::run::RereviewDeps;
use crate::settings::{SectionError, SectionUpdate};

const SETTINGS_KEY: &str = "verificationReports";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportSettings {
    #[serde(default)]
    pub schedule: ReportSchedule,
}

pub async fn get_settings(state: &AppState) -> Result<ReportSettings, String> {
    let stored = state
        .settings
        .read_section_async(SETTINGS_KEY)
        .await
        .map_err(|e| e.to_string())?;
    Ok(stored.unwrap_or_default())
}

pub async fn save_settings(
    state: &AppState,
    input: ReportSettings,
) -> Result<ReportSettings, SectionError> {
    state
        .settings
        .with_section_async::<ReportSettings, _, _>(SETTINGS_KEY, move |_| {
            (SectionUpdate::Save(input), input)
        })
        .await
}

/// A report in the list.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ReportEntry {
    pub id: Uuid,
    pub period_start: Timestamp,
    pub period_end: Timestamp,
    /// The days a scheduled report covers, the end not included. `None` for
    /// one made by hand.
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    /// `None` until the user opens it.
    pub opened_at: Option<Timestamp>,
}

/// Every report, newest first.
pub async fn list_reports(db: &PgPool) -> sqlx::Result<Vec<ReportEntry>> {
    sqlx::query_as(
        "SELECT id, period_start, period_end, start_date, end_date, opened_at \
         FROM verification_reports \
         ORDER BY period_end DESC, created_at DESC",
    )
    .fetch_all(db)
    .await
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationReport {
    pub id: Uuid,
    pub summary: String,
    #[serde(flatten)]
    pub numbers: ReportNumbers,
    pub suggestions: ReportSuggestions,
}

pub async fn get_report(db: &PgPool, id: Uuid) -> sqlx::Result<Option<VerificationReport>> {
    let Some(numbers) = get_numbers(db, id).await? else {
        return Ok(None);
    };
    Ok(Some(VerificationReport {
        id,
        summary: numbers.summary(),
        numbers,
        suggestions: get_suggestions(db, id).await?,
    }))
}

async fn get_numbers(db: &PgPool, id: Uuid) -> sqlx::Result<Option<ReportNumbers>> {
    let numbers: Option<Json<ReportNumbers>> =
        sqlx::query_scalar("SELECT numbers FROM verification_reports WHERE id = $1")
            .bind(id)
            .fetch_optional(db)
            .await?;
    Ok(numbers.map(|Json(numbers)| numbers))
}

/// Reads the comments a report couldn't, and adds them to it. The rest of the
/// report stays as it was made. False when there is no such report.
pub async fn read_comments_again(
    db: &PgPool,
    id: Uuid,
    provider: &dyn RereviewDeps,
) -> sqlx::Result<bool> {
    let report: Option<(Timestamp, Timestamp, Json<ReportNumbers>)> = sqlx::query_as(
        "SELECT period_start, period_end, numbers FROM verification_reports WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let Some((start, end, Json(mut numbers))) = report else {
        return Ok(false);
    };
    let period = Period {
        start: start.0,
        end: end.0,
    };
    let (_, mut prs) = gather_numbers(db, period).await?;
    let mut linked = linked_prs(db, period).await?;
    prs.retain(|p| numbers.comments_unread.contains(&p.label));
    linked.retain(|p| numbers.comments_unread.contains(&p.checked.label));
    // One that isn't found any more was unlinked, so it no longer counts.
    numbers.comments_unread.clear();
    numbers.accounts_unread.clear();
    add_comments(&mut numbers, &prs, &linked, provider).await;
    sqlx::query("UPDATE verification_reports SET numbers = $2 WHERE id = $1")
        .bind(id)
        .bind(Json(&numbers))
        .execute(db)
        .await?;
    Ok(true)
}

/// Asks for a report's suggestions again, after a run that failed. The inner
/// error is why it can't, for the user.
pub async fn retry_suggestions(
    state: &AppState,
    id: Uuid,
    deps: RunDeps,
) -> Result<Result<(), &'static str>, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let Some(numbers) = get_numbers(db, id).await.map_err(|e| e.to_string())? else {
        return Ok(Err("there is no such report"));
    };
    if !numbers.is_enough_for_suggestions() {
        return Ok(Err("this report has too few answers for suggestions"));
    }
    settle_suggestions(db, id)
        .await
        .map_err(|e| e.to_string())?;
    match start_suggestions(state, id, &numbers, deps).await? {
        true => Ok(Ok(())),
        false => Ok(Err("this report's suggestions aren't waiting for a retry")),
    }
}

/// Starts a new report's suggestions when it has enough to go on. One that
/// couldn't start leaves the report as it is, with **Try again** on it.
async fn suggest(state: &AppState, id: Uuid, numbers: &ReportNumbers, deps: RunDeps) {
    if !numbers.is_enough_for_suggestions() {
        return;
    }
    if let Err(e) = start_suggestions(state, id, numbers, deps).await {
        tracing::warn!("[reflect] couldn't start suggestions for report {id}: {e}");
    }
}

enum MadeReport {
    Made(Uuid, Box<ReportNumbers>),
    /// It has nothing to say, or one of its days is in a scheduled report already.
    Nothing,
    /// It has nothing to say, but a linked PR couldn't be read.
    Unread,
}

/// Makes the report for a period.
async fn make_report(
    db: &PgPool,
    period: Period,
    days: Option<ReportDays>,
    provider: &dyn RereviewDeps,
) -> Result<MadeReport, String> {
    let (mut numbers, prs) = gather_numbers(db, period)
        .await
        .map_err(|e| e.to_string())?;
    let linked = linked_prs(db, period).await.map_err(|e| e.to_string())?;
    add_comments(&mut numbers, &prs, &linked, provider).await;
    if numbers.is_empty() {
        return Ok(match numbers.comments_unread.is_empty() {
            true => MadeReport::Nothing,
            false => MadeReport::Unread,
        });
    }
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO verification_reports \
           (period_start, period_end, start_date, end_date, numbers) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING RETURNING id",
    )
    .bind(period.start)
    .bind(period.end)
    .bind(days.map(|d| d.start))
    .bind(days.map(|d| d.end))
    .bind(Json(&numbers))
    .fetch_optional(db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(id.map_or(MadeReport::Nothing, |id| {
        MadeReport::Made(id, Box::new(numbers))
    }))
}

/// Makes a report on the days up to `now`, for the user who asked, and starts
/// its suggestions.
pub async fn make_report_now(
    state: &AppState,
    now: DateTime<Utc>,
    provider: &dyn RereviewDeps,
    deps: RunDeps,
) -> Result<Option<Uuid>, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let period = period_up_to(get_settings(state).await?.schedule, now);
    let MadeReport::Made(id, numbers) = make_report(db, period, None, provider).await? else {
        return Ok(None);
    };
    suggest(state, id, &numbers, deps).await;
    Ok(Some(id))
}

/// What a run of the job did about the last finished period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DueReport {
    /// Off, or the period has its report.
    NotDue,
    /// The user decided no PR with a report in these days, and reviewers found
    /// nothing it missed on their own.
    Empty(ReportDays),
    /// Nothing so far, with a PR's comments still to be read.
    Unread,
    Made(Uuid),
}

/// Makes the report for the last finished period, tells the user and starts its
/// suggestions, unless one of its days is in a report already or it was found
/// `empty` before. An error before it is made leaves it due for the next run.
pub async fn make_due_report<Tz: TimeZone>(
    state: &AppState,
    now: &DateTime<Tz>,
    github: Option<&GithubClient>,
    empty: Option<ReportDays>,
    provider: &dyn RereviewDeps,
    deps: RunDeps,
) -> Result<DueReport, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    // One made by a run that stopped before telling the user.
    announce_waiting(db).await.map_err(|e| e.to_string())?;
    let schedule = get_settings(state).await?.schedule;
    let Some((days, period)) = last_finished_period(schedule, now) else {
        return Ok(DueReport::NotDue);
    };
    let is_covered: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM verification_reports \
                        WHERE start_date < $2 AND end_date > $1)",
    )
    .bind(days.start)
    .bind(days.end)
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    if is_covered || empty == Some(days) {
        return Ok(DueReport::NotDue);
    }
    // The numbers are never counted again, so a review given on github.com has
    // to be logged before they are.
    if let Some(github) = github {
        sync_reviews_since(db, github, period.start, now.with_timezone(&Utc)).await?;
    }
    let (id, numbers) = match make_report(db, period, Some(days), provider).await? {
        MadeReport::Made(id, numbers) => (id, numbers),
        // The provider can be back in an hour. A PR the user lost access to
        // never is, so only the first day waits for it.
        MadeReport::Unread if now.date_naive() <= days.end => return Ok(DueReport::Unread),
        MadeReport::Unread | MadeReport::Nothing => return Ok(DueReport::Empty(days)),
    };
    let announced = announce_waiting(db).await;
    suggest(state, id, &numbers, deps).await;
    announced.map_err(|e| e.to_string())?;
    Ok(DueReport::Made(id))
}

/// Tells the user about each scheduled report they haven't been told of.
async fn announce_waiting(db: &PgPool) -> sqlx::Result<()> {
    let waiting: Vec<(Uuid, Json<ReportNumbers>)> = sqlx::query_as(
        "SELECT id, numbers FROM verification_reports \
         WHERE start_date IS NOT NULL AND announced_at IS NULL AND opened_at IS NULL",
    )
    .fetch_all(db)
    .await?;
    for (id, Json(numbers)) in waiting {
        raise_attention(
            db,
            RaiseAttention {
                body: Some(numbers.summary()),
                nav_target: Some(AttentionNavTarget::VerificationReport {
                    report_id: id.to_string(),
                }),
                dedupe_key: Some(ready_key(id)),
                ..RaiseAttention::new(
                    AttentionCategory::Review,
                    RaisableKind::Message,
                    "Reflect report is ready",
                )
            },
        )
        .await?;
        sqlx::query("UPDATE verification_reports SET announced_at = now() WHERE id = $1")
            .bind(id)
            .execute(db)
            .await?;
    }
    Ok(())
}

fn ready_key(id: Uuid) -> String {
    format!("reflect-report:{id}")
}

/// Records that the user opened the report, which settles its bell item.
/// Returns whether there is such a report.
pub async fn mark_opened(db: &PgPool, id: Uuid) -> sqlx::Result<bool> {
    let updated = sqlx::query(
        "UPDATE verification_reports SET opened_at = coalesce(opened_at, now()) WHERE id = $1",
    )
    .bind(id)
    .execute(db)
    .await?;
    resolve_raised_attention(db, &ready_key(id), AttentionSource::System).await?;
    Ok(updated.rows_affected() > 0)
}
