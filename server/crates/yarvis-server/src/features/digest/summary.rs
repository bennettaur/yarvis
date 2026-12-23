//! The material behind "what did I get done this week": data, not prose. The
//! model writes the paragraph.

use chrono::{DateTime, Datelike, Days, Local, NaiveDate, SecondsFormat, TimeZone, Utc};
use serde::Serialize;
use serde_json::Value;
use yarvis_db::Timestamp;
use yarvis_forge::types::pr::PrRef;

use crate::AppState;
use crate::features::events::{
    EventRow, EventType, EventTypeCount, ListEvents, count_events_by_type, list_events,
};
use crate::features::fencing::new_nonce;
use crate::features::github::github_client;
use crate::features::memory::MemoryKind;
use crate::features::memory::store::{MemoryListOptions, MemoryStore};
use crate::features::tasks::{TaskScope, tasks_completed_between};

/// Verdict events, which are the interesting half of review activity.
const REVIEW_VERDICT_EVENTS: [EventType; 4] = [
    EventType::PrApproved,
    EventType::PrChangesRequested,
    EventType::PrReviewCommented,
    EventType::PrCommented,
];

#[derive(Debug, Clone, Copy)]
pub struct SummaryWindow {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

fn local_midnight(date: NaiveDate) -> DateTime<Utc> {
    let midnight = date.and_hms_opt(0, 0, 0).expect("midnight is a time");
    Local
        .from_local_datetime(&midnight)
        .earliest()
        // A zone that skips midnight on a DST change.
        .map_or_else(|| midnight.and_utc(), |at| at.with_timezone(&Utc))
}

/// The window covering the current (or a past) week, Monday to now in local
/// time. `weeks_ago: 1` is last week, ending Sunday night rather than at the
/// same clock time.
pub fn week_window(now: DateTime<Utc>, weeks_ago: u64) -> SummaryWindow {
    let today = now.with_timezone(&Local).date_naive();
    let back = u64::from(today.weekday().num_days_from_monday()) + weeks_ago * 7;
    let monday = today - Days::new(back);
    SummaryWindow {
        from: local_midnight(monday),
        to: if weeks_ago == 0 {
            now
        } else {
            local_midnight(monday + Days::new(7))
        },
    }
}

#[derive(Debug, Serialize)]
pub struct Window {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrOutcome {
    pub key: String,
    pub title: String,
    pub url: String,
    pub state: String,
    pub draft: bool,
    pub updated_at: String,
}

#[derive(Debug, Serialize)]
pub struct ReviewGiven {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(rename = "ref")]
    pub pr: String,
    pub at: Timestamp,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDone {
    pub title: String,
    pub scope: TaskScope,
    pub completed_at: Option<Timestamp>,
}

#[derive(Debug, Serialize)]
pub struct ArchivedWorkspace {
    pub name: String,
    pub summary: Option<String>,
    pub at: Timestamp,
}

#[derive(Debug, Serialize)]
pub struct DaySummary {
    pub at: String,
    pub content: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeeklySummaryMaterial {
    pub window: Window,
    /// Every event type that fired in the window, with counts.
    pub activity: Vec<EventTypeCount>,
    /// Review verdicts the user gave, by pull request.
    pub reviews_given: Vec<ReviewGiven>,
    /// The user's own pull requests touched in the window, with current state.
    pub my_pull_requests: Vec<PrOutcome>,
    pub tasks_completed: Vec<TaskDone>,
    pub workspaces_archived: Vec<ArchivedWorkspace>,
    /// Day summaries the consolidation job already wrote for this window.
    pub day_summaries: Vec<DaySummary>,
    /// Sources that couldn't be read, so the summary can admit the gap.
    pub unavailable: Vec<String>,
}

/// A PR event's payload carries its ref as a key string; `pr.viewed` rows,
/// which the frontend writes, carry the structured ref instead. Both become
/// the key dismissals are matched on.
fn ref_from_payload(payload: Option<&Value>) -> Option<String> {
    match payload?.get("ref")? {
        Value::String(key) => Some(key.clone()),
        structured => serde_json::from_value::<PrRef>(structured.clone())
            .ok()
            .map(|r| r.key()),
    }
}

fn payload_string(event: &EventRow, key: &str) -> Option<String> {
    Some(event.payload.as_ref()?.get(key)?.as_str()?.to_string())
}

/// Gathers everything a weekly (or arbitrary-window) summary is written from.
pub async fn weekly_summary_material(
    state: &AppState,
    window: SummaryWindow,
) -> Result<WeeklySummaryMaterial, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let (from, to) = (Timestamp(window.from), Timestamp(window.to));
    let in_window = |options: ListEvents| ListEvents {
        since: Some(from),
        until: Some(to),
        ..options
    };
    let counted = in_window(ListEvents::default());
    let verdict_events = in_window(ListEvents {
        types: REVIEW_VERDICT_EVENTS.to_vec(),
        limit: Some(200),
        oldest_first: true,
        ..ListEvents::default()
    });
    let archived_events = in_window(ListEvents {
        types: vec![EventType::WorkspaceArchived],
        limit: Some(100),
        oldest_first: true,
        ..ListEvents::default()
    });
    // Bounded at both ends in the query: filtering the upper bound afterwards
    // would return the newest 30 and then discard them for any past week.
    let summaries = MemoryListOptions {
        kinds: vec![MemoryKind::DaySummary],
        since: Some(window.from),
        until: Some(window.to),
        limit: Some(30),
        ..MemoryListOptions::default()
    };
    let memory = MemoryStore::new(db.clone());
    let (activity, verdicts, archived, tasks, day_summaries) = tokio::join!(
        count_events_by_type(db, &counted),
        list_events(db, &verdict_events),
        list_events(db, &archived_events),
        tasks_completed_between(db, from, to),
        memory.list(&summaries),
    );

    let mut unavailable = Vec::new();
    let mut my_pull_requests = Vec::new();
    match github_client(state).await {
        Ok(Some(gh)) => {
            // Open and closed both: a week's story includes what merged, and
            // leaving out `is:` is how search matches any state.
            let since = window.from.format("%Y-%m-%d");
            match gh
                .search(&format!("is:pr author:@me updated:>={since}"))
                .await
            {
                Ok(prs) => {
                    my_pull_requests = prs
                        .into_iter()
                        .map(|pr| PrOutcome {
                            key: format!("gh:{}/{}/{}", pr.owner, pr.repo, pr.number),
                            title: format!("{}/{}#{} {}", pr.owner, pr.repo, pr.number, pr.title),
                            url: pr.url,
                            state: pr.state,
                            draft: pr.draft,
                            updated_at: pr.updated_at,
                        })
                        .collect();
                }
                Err(e) => unavailable.push(format!("github ({e})")),
            }
        }
        Ok(None) => unavailable.push("github (no token configured)".into()),
        Err(e) => unavailable.push(format!("github ({e})")),
    }

    let nonce = new_nonce();
    let iso = |t: DateTime<Utc>| t.to_rfc3339_opts(SecondsFormat::Millis, true);
    Ok(WeeklySummaryMaterial {
        window: Window {
            from: iso(window.from),
            to: iso(window.to),
        },
        activity: activity.map_err(|e| e.to_string())?,
        reviews_given: verdicts
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter_map(|event| {
                Some(ReviewGiven {
                    pr: ref_from_payload(event.payload.as_ref())?,
                    kind: event.kind,
                    at: event.occurred_at,
                })
            })
            .collect(),
        my_pull_requests,
        tasks_completed: tasks
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|t| TaskDone {
                title: t.model_title(&nonce),
                scope: t.scope,
                completed_at: t.completed_at,
            })
            .collect(),
        workspaces_archived: archived
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|event| ArchivedWorkspace {
                name: payload_string(&event, "name").unwrap_or_else(|| "a workspace".into()),
                summary: payload_string(&event, "summary"),
                at: event.occurred_at,
            })
            .collect(),
        day_summaries: day_summaries
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|m| DaySummary {
                at: m.created_at.to_js_string(),
                content: m.content,
            })
            .collect(),
        unavailable,
    })
}

#[cfg(test)]
mod tests {
    use chrono::{Timelike, Weekday};

    use super::*;

    /// A Wednesday afternoon, local time.
    fn wednesday() -> DateTime<Utc> {
        let at = NaiveDate::from_ymd_opt(2026, 8, 26)
            .unwrap()
            .and_hms_opt(15, 0, 0)
            .unwrap();
        Local.from_local_datetime(&at).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn runs_from_monday_to_now_for_the_current_week() {
        let window = week_window(wednesday(), 0);
        let from = window.from.with_timezone(&Local);
        assert_eq!((from.weekday(), from.hour()), (Weekday::Mon, 0));
        assert_eq!(window.to.with_timezone(&Local).hour(), 15);
    }

    #[test]
    fn covers_a_whole_past_week_rather_than_ending_at_the_same_clock_time() {
        let window = week_window(wednesday(), 1);
        assert_eq!(window.from.with_timezone(&Local).weekday(), Weekday::Mon);
        assert_eq!(window.to.with_timezone(&Local).weekday(), Weekday::Mon);
        let days = (window.to - window.from).num_hours() as f64 / 24.0;
        assert_eq!(days.round(), 7.0);
    }
}
