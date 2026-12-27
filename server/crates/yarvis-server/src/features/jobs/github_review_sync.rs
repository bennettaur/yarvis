//! Copies the review verdicts the user gave on github.com into the event log.
//!
//! Reviews submitted in Yarvis are logged as they happen. This job logs the
//! ones given in the browser, so the weekly summary, the review-cadence
//! nudge and the activity summaries count them too. A review is identified
//! by its GitHub node id (`external_id`), which the in-app submit records as
//! well, so the same approval is never logged twice.
//!
//! Only approvals and change requests are synced. GitHub also records a
//! single inline comment as a COMMENTED review, and the app logs those as
//! `pr.commented` with no review id, so syncing COMMENTED reviews would log
//! each one twice.

use std::sync::Arc;

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use yarvis_db::Timestamp;
use yarvis_forge::github::{GithubClient, ReviewContribution, ReviewContributions};
use yarvis_forge::types::pr::{PrRef, ReviewerState};

use super::schedule::every_hours;
use super::scheduler::{JobContext, JobDefinition, JobLane, JobResult};
use crate::features::events::{
    EventRow, EventType, ListEvents, NewEvent, list_events, record_event_once,
};
use crate::features::github::github_client;

/// The event a synced verdict becomes, matching what the in-app submit logs.
fn event_for(state: &ReviewerState) -> Option<EventType> {
    match state {
        ReviewerState::Approved => Some(EventType::PrApproved),
        ReviewerState::ChangesRequested => Some(EventType::PrChangesRequested),
        _ => None,
    }
}

/// How far back a run reads when there is no readable cursor.
const BACKFILL: Duration = Duration::days(14);

/// The oldest a window may start. GitHub rejects a contributions window
/// longer than a year, so a cursor left stale by a long absence would
/// otherwise fail every run.
const MAX_WINDOW: Duration = Duration::days(364);

/// Each run re-reads this much before where the last one ended, since GitHub
/// can take a while to list a contribution. Logged reviews are skipped by id.
const OVERLAP: Duration = Duration::days(1);

/// An in-app event with no `external_id` this close to a review's submit
/// time is taken to be that review. In-app events lack the id when an older
/// Yarvis logged them, or when GitHub's submit reply had no node id. The
/// event is written right after GitHub accepts the review, so minutes is
/// generous.
const ID_LESS_MATCH: Duration = Duration::minutes(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncWindow {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

fn iso(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

fn parse_cursor(cursor: Option<&Value>) -> Option<DateTime<Utc>> {
    parse_time(cursor?.get("nextFrom")?.as_str()?)
}

/// The window a run reads, from its cursor or, without one, the backfill.
pub fn sync_window(cursor: Option<&Value>, now: DateTime<Utc>) -> SyncWindow {
    let start = parse_cursor(cursor).unwrap_or(now - BACKFILL);
    SyncWindow {
        from: start.max(now - MAX_WINDOW),
        to: now,
    }
}

/// The cursor the next run starts from. A read the page cap cut short
/// carries on from the last review it got, so the reviews after it aren't
/// skipped.
pub fn next_cursor(window: SyncWindow, read: &ReviewContributions) -> Value {
    match read.contributions.last() {
        Some(last) if read.truncated => json!({ "nextFrom": last.submitted_at }),
        _ => json!({ "nextFrom": iso(window.to - OVERLAP) }),
    }
}

fn payload_ref(event: &EventRow) -> Option<&str> {
    event.payload.as_ref()?.get("ref")?.as_str()
}

/// An event with no id that is this review: the same verdict on the same PR,
/// logged within a few minutes of GitHub's timestamp.
fn find_id_less_match(
    candidates: &[EventRow],
    kind: EventType,
    pr: &str,
    submitted_at: DateTime<Utc>,
) -> Option<usize> {
    candidates.iter().position(|event| {
        event.kind == kind.as_str()
            && payload_ref(event) == Some(pr)
            && (event.occurred_at.0 - submitted_at).abs() <= ID_LESS_MATCH
    })
}

/// Logs the reviews the log doesn't already hold. Returns how many it added.
pub async fn record_review_contributions(
    db: &PgPool,
    contributions: &[ReviewContribution],
    window: SyncWindow,
) -> sqlx::Result<usize> {
    let mut id_less = list_events(
        db,
        &ListEvents {
            types: vec![EventType::PrApproved, EventType::PrChangesRequested],
            without_external_id: true,
            // Widened by the match tolerance, so an event logged just before
            // the window's start can still claim a review just inside it.
            since: Some(Timestamp(window.from - ID_LESS_MATCH)),
            until: Some(Timestamp(window.to + ID_LESS_MATCH)),
            // Far more in-app reviews than one window holds; synced and newly
            // submitted reviews carry an id and aren't counted here.
            limit: Some(1000),
            ..Default::default()
        },
    )
    .await?;

    let mut added = 0;
    for contribution in contributions {
        let Some(kind) = event_for(&contribution.state) else {
            continue;
        };
        let Some(submitted_at) = parse_time(&contribution.submitted_at) else {
            tracing::warn!(
                "[jobs] skipped GitHub review {}: unreadable submit time",
                contribution.review_id
            );
            continue;
        };
        let pr = PrRef::Github {
            owner: contribution.owner.clone(),
            repo: contribution.repo.clone(),
            number: contribution.number,
        }
        .key();
        if let Some(at) = find_id_less_match(&id_less, kind, &pr, submitted_at) {
            // One event stands for one review, so it can't also claim a second
            // approval of the same PR a minute later.
            id_less.remove(at);
            continue;
        }
        let external_id = yarvis_forge::github::review_external_id(&contribution.review_id);
        let row = record_event_once(
            db,
            &NewEvent {
                source: Some("github-sync"),
                // Only the ref: the payload is fed to the consolidation model,
                // and a PR title is text anyone opening a PR controls.
                payload: Some(json!({ "ref": pr })),
                occurred_at: Some(Timestamp(submitted_at)),
                external_id: Some(&external_id),
                ..NewEvent::new(kind)
            },
        )
        .await?;
        if row.is_some() {
            added += 1;
        }
    }
    Ok(added)
}

/// One sync run against `client`. Errors when GitHub does, so the scheduler
/// keeps the old cursor.
pub async fn sync_reviews(
    db: &PgPool,
    client: &GithubClient,
    cursor: Option<&Value>,
    now: DateTime<Utc>,
) -> Result<JobResult, String> {
    let window = sync_window(cursor, now);
    let read = client
        .review_contributions(window.from, window.to)
        .await
        .map_err(|e| e.to_string())?;
    let added = record_review_contributions(db, &read.contributions, window)
        .await
        .map_err(|e| e.to_string())?;
    let mut notes = Vec::new();
    if read.truncated {
        notes.push("hit the page cap, the next run carries on".to_string());
    }
    if read.restricted_count > 0 {
        notes.push(format!(
            "{} contribution(s) hidden from this token; check its repo access and SSO authorization",
            read.restricted_count
        ));
    }
    let mut detail = format!(
        "logged {added} of {} GitHub review(s) since {}",
        read.contributions.len(),
        iso(window.from)
    );
    if !notes.is_empty() {
        detail.push_str(&format!(" ({})", notes.join("; ")));
    }
    Ok(JobResult {
        cursor: Some(next_cursor(window, &read)),
        skipped: added == 0 && notes.is_empty(),
        detail: Some(detail),
    })
}

/// Logs every review given since `from`, for a count that is made only once
/// and so can't wait for the next runs to catch up.
pub async fn sync_reviews_since(
    db: &PgPool,
    client: &GithubClient,
    from: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let mut window = SyncWindow { from, to: now };
    loop {
        let read = client
            .review_contributions(window.from, window.to)
            .await
            .map_err(|e| e.to_string())?;
        record_review_contributions(db, &read.contributions, window)
            .await
            .map_err(|e| e.to_string())?;
        if !read.truncated {
            return Ok(());
        }
        // The page cap cut it short, so it carries on from the last one it got.
        let reached = read
            .contributions
            .last()
            .and_then(|last| parse_time(&last.submitted_at));
        match reached.filter(|at| *at > window.from) {
            Some(at) => window.from = at,
            None => return Err("GitHub's list of reviews didn't move on".into()),
        }
    }
}

async fn run(ctx: JobContext) -> Result<JobResult, String> {
    let Some(client) = github_client(&ctx.state).await? else {
        return Ok(JobResult {
            skipped: true,
            detail: Some("no GitHub token configured".into()),
            ..Default::default()
        });
    };
    let db = ctx.state.db.pool().map_err(|e| e.to_string())?.clone();
    sync_reviews(&db, &client, ctx.cursor.as_ref(), ctx.now).await
}

pub fn jobs() -> Vec<JobDefinition> {
    vec![JobDefinition {
        name: "github-review-sync".into(),
        description: "Every hour, log the approvals and change requests you gave on github.com, so they count alongside the ones given in Yarvis.".into(),
        schedule: every_hours(1),
        lease: None,
        lane: JobLane::Memory,
        run: Arc::new(|ctx| Box::pin(run(ctx))),
    }]
}
