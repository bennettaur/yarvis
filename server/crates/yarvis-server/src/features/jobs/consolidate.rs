//! Turning the raw event trail into memory.
//!
//! Two passes. Every few hours, whatever hasn't been folded in yet becomes
//! one `activity-summary`. That's cheap, and it keeps "what am I in the
//! middle of" fresh without a model reading hundreds of rows at question
//! time. Then overnight, the day's window summaries become one
//! `day-summary`, which is what a weekly recap reads.
//!
//! Events are marked processed only once a summary is stored, so a run that
//! fails (or finds no model configured) leaves the window to the next one
//! rather than losing it.

use std::sync::Arc;

use chrono::{DateTime, Days, Local, NaiveTime, SecondsFormat, TimeZone, Utc};
use serde_json::json;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::schedule::{daily_at, every_hours};
use super::scheduler::{JobContext, JobDefinition, JobLane, JobResult};
use crate::features::agents::run::{MAX_MATERIAL_CHARS, RunSpecialist, run_specialist};
use crate::features::events::{
    EventRow, EventType, ListEvents, NewEvent, emit_event, list_events, mark_events_processed,
};
use crate::features::memory::MemoryKind;
use crate::features::memory::embedder::choose_embedder;
use crate::features::memory::store::{MemoryListOptions, MemoryStore, MemoryWrite};

/// Ceiling on events read per run. What is summarized is bounded by the
/// material budget, which is the smaller limit in practice.
const MAX_EVENTS_PER_RUN: i64 = 400;

/// A window with fewer events than this isn't worth a model call.
const MIN_EVENTS_TO_SUMMARIZE: usize = 3;

/// Events claimed but never summarized. Two are the jobs' own bookkeeping:
/// folding them into the next window would have the summarizer describing
/// the act of summarizing. Views are frequent and say little on their own, so
/// they stay in the log for lookups and out of the summaries. All three are
/// still marked processed, so they don't pile up as an unprocessed tail that
/// keeps tripping the minimum above.
const UNSUMMARIZED_TYPES: [EventType; 3] = [
    EventType::MemoryConsolidated,
    EventType::CcSessionSummarized,
    EventType::WorkspaceViewed,
];

fn is_unsummarized(event: &EventRow) -> bool {
    UNSUMMARIZED_TYPES.iter().any(|t| t.as_str() == event.kind)
}

/// The events that fit a material budget, oldest first.
#[derive(Debug)]
pub struct EventBatch<'a> {
    pub events: &'a [EventRow],
    pub material: String,
    /// How many of the candidates did not fit.
    pub dropped: usize,
}

/// Takes as many events as fit the specialist's material budget, oldest
/// first.
///
/// `material_block` cuts material silently. Without this, a run would hand
/// the model the first ~24k characters and then mark every event it read
/// processed, losing the newest events in the window: the ones the user is
/// most likely to ask about. Only the events in the batch are claimed.
pub fn events_within_budget(events: &[EventRow], budget: usize) -> EventBatch<'_> {
    let mut material = String::new();
    let mut used = 0;
    let mut taken = 0;
    for event in events {
        let line = event_line(event);
        // Every line but the first costs a newline too.
        let cost = line.chars().count() + usize::from(taken > 0);
        if used + cost > budget {
            break;
        }
        if taken > 0 {
            material.push('\n');
        }
        material.push_str(&line);
        used += cost;
        taken += 1;
    }
    EventBatch {
        events: &events[..taken],
        material,
        dropped: events.len() - taken,
    }
}

/// One event as a line of material.
fn event_line(event: &EventRow) -> String {
    let at = event.occurred_at.0.format("%Y-%m-%d %H:%M");
    let source = event
        .source
        .as_deref()
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    let detail = event
        .payload
        .as_ref()
        .filter(|p| !p.is_null())
        .map(|p| p.to_string())
        .unwrap_or_default();
    format!("{at} {}{source} {detail}", event.kind)
        .trim()
        .to_string()
}

/// Chronological material for a window of events, unbounded.
pub fn event_material(events: &[EventRow]) -> String {
    events.iter().map(event_line).collect::<Vec<_>>().join("\n")
}

fn iso(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn consolidate_events_job() -> JobDefinition {
    JobDefinition {
        name: "consolidate-events".into(),
        description:
            "Every four hours, summarize the activity events that haven't been folded into memory yet."
                .into(),
        schedule: every_hours(4),
        lease: None,
        lane: JobLane::Memory,
        run: Arc::new(|ctx| Box::pin(consolidate_events(ctx))),
    }
}

async fn consolidate_events(ctx: JobContext) -> Result<JobResult, String> {
    let db = ctx.state.db.pool().map_err(|e| e.to_string())?.clone();
    let claimed = list_events(
        &db,
        &ListEvents {
            unprocessed_only: true,
            until: Some(Timestamp(ctx.now)),
            limit: Some(MAX_EVENTS_PER_RUN),
            oldest_first: true,
            ..Default::default()
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    let (unsummarized, candidates): (Vec<EventRow>, Vec<EventRow>) =
        claimed.into_iter().partition(is_unsummarized);
    let unsummarized_ids: Vec<Uuid> = unsummarized.iter().map(|e| e.id).collect();
    if candidates.len() < MIN_EVENTS_TO_SUMMARIZE {
        // The unsummarized rows are consumed even on a skip. Left unprocessed,
        // they collect at the head of this oldest-first window until they fill
        // it, and then the job skips forever with real activity behind them.
        mark_events_processed(&db, &unsummarized_ids)
            .await
            .map_err(|e| e.to_string())?;
        return Ok(JobResult {
            skipped: true,
            detail: Some(format!(
                "only {} unprocessed event(s); leaving them",
                candidates.len()
            )),
            ..Default::default()
        });
    }

    let batch = events_within_budget(&candidates, MAX_MATERIAL_CHARS);
    let events = batch.events;
    let from = events[0].occurred_at.0;
    let to = events[events.len() - 1].occurred_at.0;
    let mut request = RunSpecialist::new(
        "activity-consolidator",
        format!(
            "Summarize what the user did between {} and {}, from the {} activity events below.",
            iso(from),
            iso(to),
            events.len()
        ),
    );
    request.material = Some(batch.material.clone());
    let run = run_specialist(&ctx.state, request).await?;
    let summary = run.text.trim();
    if summary.is_empty() {
        return Ok(JobResult {
            skipped: true,
            detail: Some("the summarizer returned nothing; window left unprocessed".into()),
            ..Default::default()
        });
    }

    let embedder = choose_embedder(&ctx.state)
        .await
        .map_err(|e| e.to_string())?;
    let event_ids: Vec<Uuid> = events.iter().map(|e| e.id).collect();
    let record = MemoryStore::new(db.clone())
        .add(
            &embedder,
            summary,
            MemoryWrite {
                kind: Some(MemoryKind::ActivitySummary),
                // Holds from the window it describes, so recall as of a moment
                // inside it finds this summary though it was written later.
                valid_from: Some(from),
                source_ref: Some(json!({
                    "type": "events",
                    "from": iso(from),
                    "to": iso(to),
                    "eventIds": event_ids,
                })),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    // Only what the model saw, plus the unsummarized rows that were never
    // candidates. Anything the budget dropped stays for the next run rather
    // than being summarized by nobody.
    let processed: Vec<Uuid> = event_ids.into_iter().chain(unsummarized_ids).collect();
    mark_events_processed(&db, &processed)
        .await
        .map_err(|e| e.to_string())?;
    emit_event(
        &db,
        NewEvent {
            source: Some("jobs"),
            payload: Some(json!({
                "memoryId": record.id,
                "kind": "activity-summary",
                "events": events.len(),
            })),
            ..NewEvent::new(EventType::MemoryConsolidated)
        },
    )
    .await;
    let mut detail = format!(
        "summarized {} event(s) into memory {}",
        events.len(),
        record.id
    );
    if batch.dropped > 0 {
        detail.push_str(&format!(
            "; {} did not fit and stay unprocessed",
            batch.dropped
        ));
    }
    Ok(JobResult {
        detail: Some(detail),
        ..Default::default()
    })
}

/// Local midnight to midnight of the day before `now`, and that day's date.
pub fn previous_day(now: DateTime<Local>) -> (DateTime<Local>, DateTime<Local>, String) {
    let today = now.date_naive();
    let yesterday = today - Days::new(1);
    let midnight = |day: chrono::NaiveDate| {
        Local
            .from_local_datetime(&day.and_time(NaiveTime::MIN))
            // A DST change at midnight makes it ambiguous or skipped; the
            // earliest instant of the day is what "since midnight" means.
            .earliest()
            .unwrap_or_else(|| Local.from_utc_datetime(&day.and_time(NaiveTime::MIN)))
    };
    (
        midnight(yesterday),
        midnight(today),
        yesterday.format("%Y-%m-%d").to_string(),
    )
}

fn daily_rollup_job() -> JobDefinition {
    JobDefinition {
        name: "daily-rollup".into(),
        description:
            "Overnight, fold yesterday's window summaries and session digests into one day summary."
                .into(),
        schedule: daily_at(3),
        lease: None,
        lane: JobLane::Memory,
        run: Arc::new(|ctx| Box::pin(daily_rollup(ctx))),
    }
}

async fn daily_rollup(ctx: JobContext) -> Result<JobResult, String> {
    let db = ctx.state.db.pool().map_err(|e| e.to_string())?.clone();
    let (from, to, label) = previous_day(ctx.now.with_timezone(&Local));
    let (from, to) = (from.with_timezone(&Utc), to.with_timezone(&Utc));
    let store = MemoryStore::new(db.clone());

    // Both halves of the day's record: the four-hourly windows and whatever
    // the Claude Code sweep digested. A day with neither had no work in it.
    let of_the_day = |kind, by_valid_from| MemoryListOptions {
        kinds: vec![kind],
        since: Some(from),
        until: Some(to),
        by_valid_from,
        limit: Some(100),
        ..Default::default()
    };
    let windows = store
        .list(&of_the_day(MemoryKind::ActivitySummary, false))
        .await
        .map_err(|e| e.to_string())?;
    // A session is digested the night after it, or weeks later from the
    // backlog, so it belongs to the day it was last active.
    let sessions = store
        .list(&of_the_day(MemoryKind::SessionSummary, true))
        .await
        .map_err(|e| e.to_string())?;
    let mut pieces: Vec<_> = windows
        .into_iter()
        .map(|m| (m.created_at.0, m))
        .chain(sessions.into_iter().map(|m| (m.valid_from.0, m)))
        .collect();
    pieces.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
    if pieces.is_empty() {
        return Ok(JobResult {
            skipped: true,
            detail: Some(format!("nothing recorded for {label}")),
            ..Default::default()
        });
    }

    let material = pieces
        .iter()
        .map(|(at, m)| format!("[{} {}]\n{}", m.kind.as_str(), iso(*at), m.content))
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut request = RunSpecialist::new(
        "activity-consolidator",
        format!(
            "Write one short summary of the user's day on {label}, combining the {} partial summaries below. Say what they worked on, what they finished, and what is still open.",
            pieces.len()
        ),
    );
    request.material = Some(material);
    let run = run_specialist(&ctx.state, request).await?;
    let summary = run.text.trim();
    if summary.is_empty() {
        return Ok(JobResult {
            skipped: true,
            detail: Some("the summarizer returned nothing".into()),
            ..Default::default()
        });
    }

    let embedder = choose_embedder(&ctx.state)
        .await
        .map_err(|e| e.to_string())?;
    let record = store
        .add(
            &embedder,
            summary,
            MemoryWrite {
                kind: Some(MemoryKind::DaySummary),
                valid_from: Some(from),
                source_ref: Some(json!({
                    "type": "events",
                    "from": iso(from),
                    "to": iso(to),
                    // Built from memories, not events; the window identifies it.
                    "eventIds": [],
                })),
                ..Default::default()
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    emit_event(
        &db,
        NewEvent {
            source: Some("jobs"),
            payload: Some(json!({
                "memoryId": record.id,
                "kind": "day-summary",
                "day": label,
                "pieces": pieces.len(),
            })),
            ..NewEvent::new(EventType::MemoryConsolidated)
        },
    )
    .await;
    Ok(JobResult {
        detail: Some(format!("summarized {label} from {} piece(s)", pieces.len())),
        ..Default::default()
    })
}

/// Both consolidation jobs, in the order a tick runs them.
pub fn jobs() -> Vec<JobDefinition> {
    vec![consolidate_events_job(), daily_rollup_job()]
}

#[cfg(test)]
mod tests {
    use chrono::Timelike;
    use serde_json::{Value, json};

    use super::*;

    fn event(kind: &str, source: Option<&str>, payload: Option<Value>) -> EventRow {
        let at = Timestamp("2026-08-24T14:35:00Z".parse().unwrap());
        EventRow {
            id: Uuid::new_v4(),
            kind: kind.into(),
            source: source.map(str::to_string),
            payload,
            occurred_at: at,
            processed_at: None,
            created_at: at,
            external_id: None,
        }
    }

    // event material

    #[test]
    fn renders_one_line_per_event_with_its_time_type_and_payload() {
        let material = event_material(&[
            event(
                "pr.approved",
                Some("github"),
                Some(json!({ "ref": "gh:me/app/1" })),
            ),
            event("task.completed", None, Some(json!({ "title": "ship it" }))),
        ]);
        assert_eq!(
            material.split('\n').collect::<Vec<_>>(),
            [
                r#"2026-08-24 14:35 pr.approved (github) {"ref":"gh:me/app/1"}"#,
                r#"2026-08-24 14:35 task.completed {"title":"ship it"}"#,
            ]
        );
    }

    #[test]
    fn handles_an_event_with_no_payload() {
        assert_eq!(
            event_material(&[event("pr.approved", Some("github"), None)]),
            "2026-08-24 14:35 pr.approved (github)"
        );
    }

    #[test]
    fn takes_only_the_events_that_fit_the_budget_oldest_first() {
        let events = vec![
            event("a.one", None, None),
            event("b.two", None, None),
            event("c.three", None, None),
        ];
        let line = "2026-08-24 14:35 a.one".chars().count();
        // The first line, plus a newline and the second.
        let batch = events_within_budget(&events, line * 2 + 1);
        assert_eq!(batch.events.len(), 2);
        assert_eq!(batch.dropped, 1);
        assert_eq!(batch.material, event_material(&events[..2]));
    }

    // previous day window

    #[test]
    fn covers_local_midnight_to_midnight_of_the_day_before() {
        let now = Local
            .from_local_datetime(
                &"2026-08-24T03:10:00"
                    .parse::<chrono::NaiveDateTime>()
                    .unwrap(),
            )
            .unwrap();
        let (from, to, label) = previous_day(now);
        assert_eq!(label, "2026-08-23");
        assert_eq!(from.hour(), 0);
        assert_eq!(
            to.date_naive() - from.date_naive(),
            chrono::Duration::days(1)
        );
    }
}
