//! How heads-down mode has been doing, week by week, for the Heads down page.
//! Counted from what is already stored; no model is asked.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::config::start_of_local_day;
use super::control::PASS_LEASE_NAME;
use super::pass::{REACHED_STOP_TIME, STOPPED_BY_USER};
use super::pass_tools::NOT_ANNOUNCED;
use crate::features::agent_tools::risk::{ToolRisk, name_risk};
use crate::features::chat::usage::usage_by_session;

const WEEKS: i64 = 4;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WeekScore {
    /// The week's Monday, as a local date.
    pub start: NaiveDate,
    pub passes: i64,
    pub failed_passes: i64,
    /// Passes that ran to their end and changed nothing.
    pub idle_passes: i64,
    pub calls: i64,
    /// Calls to a tool that wasn't offered, or with arguments it doesn't take.
    pub invalid_calls: i64,
    /// Questions and approvals put to the user.
    pub questions: i64,
    /// Those that had been put to them before.
    pub repeat_questions: i64,
    pub answers: i64,
    pub median_answer_seconds: Option<f64>,
    /// The decision model's verdicts on calls that asked the user: approve, or
    /// leave it to them. One that gave no answer counts as neither.
    pub model_approved: i64,
    pub model_asked: i64,
    /// Of the calls it approved, those the user has answered, and denied.
    pub model_approved_answered: i64,
    pub model_approved_denied: i64,
    pub streams_closed: i64,
    /// What the week's passes used, or `None` when that isn't known for all of them.
    pub tokens: Option<i64>,
}

/// The user's answers to one tool's approvals in one week.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct ApprovalAnswers {
    pub answered: i64,
    pub denied: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolDenials {
    /// Registry id, such as `mcp:<server>:<tool>`.
    pub tool: String,
    /// One per week, in the order of `Scorecard::weeks`.
    pub weeks: Vec<ApprovalAnswers>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Scorecard {
    /// Oldest first; the last is the week so far.
    pub weeks: Vec<WeekScore>,
    /// Most denied first.
    pub tools: Vec<ToolDenials>,
}

/// Each week's Monday, and when it began.
fn week_starts<Tz: TimeZone>(now: &DateTime<Tz>) -> Vec<(NaiveDate, DateTime<Utc>)> {
    let today = now.date_naive();
    let monday = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
    let noon = NaiveTime::from_hms_opt(12, 0, 0).unwrap_or_default();
    (0..WEEKS)
        .rev()
        .filter_map(|ago| {
            // From noon, which no clock change skips.
            let date = monday - Duration::weeks(ago);
            let day = now
                .timezone()
                .from_local_datetime(&date.and_time(noon))
                .earliest()?;
            Some((date, start_of_local_day(&day)))
        })
        .collect()
}

/// The entry for a week numbered from 1, or `None` for one outside the scorecard.
fn week_mut<T>(weeks: &mut [T], week: i32) -> Option<&mut T> {
    weeks.get_mut(usize::try_from(week).ok()?.checked_sub(1)?)
}

/// Tools that change nothing but whose names don't say so, and the ones a pass
/// keeps its own notes with. A question counts by itself once it is filed, so
/// `ask_user` is here too.
pub const IDLE_TOOLS: &[&str] = &[
    "activity_summary",
    "ask_user",
    "azure_boards_get_work_item",
    "azure_boards_list_work_item_types",
    "azure_boards_search",
    "check_pr_verification_queue",
    "consult_decisions",
    "factory_queue",
    "factory_run_status",
    "finish_pass",
    "gather_factory_retro",
    "gather_generation_reflection",
    "gather_review_reflection",
    "heads_down_status",
    "inspect_browser_page",
    "link_to_work_stream",
    "lookup_entity",
    "mount_tools",
    "read_web_page",
    "recall",
    "report_watch",
    "scroll_browser_page",
    "suggest_next_work",
    "unlink_from_work_stream",
    "unmount_tools",
    "update_work_stream",
    "wait_for_answer",
    "web_search",
    "work_summary",
    "yarvis_setup_status",
];

/// Whether a call to a tool only looks things up or keeps the pass's notes.
pub fn changes_nothing(tool: &str) -> bool {
    IDLE_TOOLS.contains(&tool) || name_risk(tool) == ToolRisk::Read
}

/// How often a pass made one kind of call.
#[derive(Debug, sqlx::FromRow)]
struct CallCount {
    session_id: Uuid,
    name: String,
    /// Failed, denied or refused by the tool.
    not_run: bool,
    invalid: bool,
    closes_stream: bool,
    count: i64,
}

impl CallCount {
    /// Beyond looking things up and keeping its notes.
    fn did_something(&self) -> bool {
        !self.not_run && (self.closes_stream || !changes_nothing(&self.name))
    }
}

#[derive(sqlx::FromRow)]
struct EndedPass {
    week: i32,
    chat_session_id: Option<Uuid>,
    error: Option<String>,
    sleep_reason: Option<String>,
    crashed: bool,
    /// It put a new question or approval to the user.
    asked: bool,
    /// Its transcript has something the model said or called.
    model_answered: bool,
}

pub async fn scorecard<Tz: TimeZone>(db: &PgPool, now: &DateTime<Tz>) -> sqlx::Result<Scorecard> {
    let (days, starts): (Vec<_>, Vec<_>) = week_starts(now).into_iter().unzip();
    let mut weeks: Vec<WeekScore> = days
        .into_iter()
        .map(|start| WeekScore {
            start,
            passes: 0,
            failed_passes: 0,
            idle_passes: 0,
            calls: 0,
            invalid_calls: 0,
            questions: 0,
            repeat_questions: 0,
            answers: 0,
            median_answer_seconds: None,
            model_approved: 0,
            model_asked: 0,
            model_approved_answered: 0,
            model_approved_denied: 0,
            streams_closed: 0,
            tokens: Some(0),
        })
        .collect();
    count_passes(db, &starts, &mut weeks).await?;
    count_questions(db, &starts, &mut weeks).await?;
    count_verdicts(db, &starts, &mut weeks).await?;
    Ok(Scorecard {
        tools: tool_denials(db, &starts).await?,
        weeks,
    })
}

// In these queries `width_bucket` numbers the weeks from 1, with 0 for
// anything before the first.

async fn count_passes(
    db: &PgPool,
    starts: &[DateTime<Utc>],
    weeks: &mut [WeekScore],
) -> sqlx::Result<()> {
    // An unfinished pass is still running only if it is the latest and the lease
    // is held. Any other was cut off by a crash.
    let passes: Vec<EndedPass> = sqlx::query_as(
        "SELECT width_bucket(p.started_at, $1) AS week, p.chat_session_id, p.error,
             p.sleep_reason, p.finished_at IS NULL AS crashed,
             EXISTS (SELECT 1 FROM heads_down_questions q
                 WHERE q.created_at BETWEEN p.started_at AND p.finished_at
                   AND q.answered_by IS DISTINCT FROM 'decision-model') AS asked,
             EXISTS (SELECT 1 FROM chat_messages m
                 WHERE m.session_id = p.chat_session_id AND m.role = 'assistant')
                 AS model_answered
         FROM heads_down_passes p
         WHERE p.started_at >= ($1::timestamptz[])[1]
           AND (p.finished_at IS NOT NULL
               OR EXISTS (SELECT 1 FROM heads_down_passes later
                   WHERE later.started_at > p.started_at)
               OR NOT EXISTS (SELECT 1 FROM job_runs WHERE name = $2 AND lease_until > now()))",
    )
    .bind(starts)
    .bind(PASS_LEASE_NAME)
    .fetch_all(db)
    .await?;
    let sessions: Vec<Uuid> = passes.iter().filter_map(|p| p.chat_session_id).collect();
    let rows: Vec<CallCount> = sqlx::query_as(
        // The result says whether a stream was closed, since long arguments are
        // stored cut off.
        "SELECT session_id, name, not_run, invalid, closes_stream, count(*) AS count
         FROM (SELECT m.session_id, coalesce(c->>'name', '') AS name,
                   coalesce(c->>'status' IN ('error', 'denied')
                       OR starts_with(c->>'result', '{\"error\":')
                       OR (c->>'name' = 'announce_merge' AND starts_with(c->>'result', $2)),
                       false) AS not_run,
                   coalesce(c->>'status' = 'error'
                       AND starts_with(c->>'result', 'Invalid input for tool:'), false) AS invalid,
                   coalesce(c->>'name' = 'update_work_stream'
                       AND c->>'result' ~ '\"status\":\"(done|dropped)\"', false) AS closes_stream
               FROM chat_messages m
               CROSS JOIN LATERAL jsonb_array_elements(coalesce(m.tool_calls, '[]'::jsonb)) AS c
               WHERE m.session_id = ANY($1) AND m.role = 'assistant') AS calls
         GROUP BY session_id, name, not_run, invalid, closes_stream",
    )
    .bind(&sessions)
    // The start of the answer, since the stored result may be cut off before
    // its `"ok":false`.
    .bind(format!(r#"{{"message":"{NOT_ANNOUNCED}"#))
    .fetch_all(db)
    .await?;
    let mut calls: HashMap<Uuid, Vec<CallCount>> = HashMap::new();
    for row in rows {
        calls.entry(row.session_id).or_default().push(row);
    }
    let usage = usage_by_session(db, &sessions).await?;
    for pass in passes {
        let Some(week) = week_mut(weeks, pass.week) else {
            continue;
        };
        let calls = pass
            .chat_session_id
            .and_then(|id| calls.get(&id))
            .map_or(&[][..], Vec::as_slice);
        week.passes += 1;
        week.calls += calls.iter().map(|c| c.count).sum::<i64>();
        week.invalid_calls += calls
            .iter()
            .filter(|c| c.invalid)
            .map(|c| c.count)
            .sum::<i64>();
        let cut_short = matches!(
            pass.sleep_reason.as_deref(),
            Some(STOPPED_BY_USER | REACHED_STOP_TIME)
        );
        if pass.error.is_some() || pass.crashed {
            week.failed_passes += 1;
        } else if !cut_short && !pass.asked && !calls.iter().any(CallCount::did_something) {
            week.idle_passes += 1;
        }
        let used = pass.chat_session_id.and_then(|id| usage.get(&id));
        week.tokens = match used {
            Some(used) => week
                .tokens
                .map(|total| total + used.input_tokens + used.output_tokens),
            // One that ended before its model answered used nothing.
            None if (pass.error.is_some() || cut_short) && !pass.model_answered => week.tokens,
            None => None,
        };
    }
    let closed: Vec<(i32, i64)> = sqlx::query_as(
        "SELECT width_bucket(closed_at, $1) AS week, count(*) FROM work_streams
         WHERE width_bucket(closed_at, $1) > 0 AND kind = 'work' AND status = 'done'
         GROUP BY week",
    )
    .bind(starts)
    .fetch_all(db)
    .await?;
    for (week, count) in closed {
        if let Some(week) = week_mut(weeks, week) {
            week.streams_closed = count;
        }
    }
    Ok(())
}

async fn count_questions(
    db: &PgPool,
    starts: &[DateTime<Utc>],
    weeks: &mut [WeekScore],
) -> sqlx::Result<()> {
    // The same question as `ask_question` means it. Questions about a post
    // share a headline, and their situation shows which message each is about.
    let asked: Vec<(i32, i64, i64)> = sqlx::query_as(
        "SELECT width_bucket(q.created_at, $1) AS week, count(*),
             count(*) FILTER (WHERE CASE WHEN q.kind = 'approval' THEN EXISTS (
                 SELECT 1 FROM heads_down_questions earlier
                 WHERE earlier.action = q.action AND earlier.args_hash = q.args_hash
                   AND earlier.kind = q.kind AND earlier.created_at < q.created_at
                   AND earlier.answered_by IS DISTINCT FROM 'decision-model')
             ELSE EXISTS (
                 SELECT 1 FROM heads_down_questions earlier
                 WHERE earlier.question = q.question
                   AND earlier.stream_id IS NOT DISTINCT FROM q.stream_id
                   AND (q.tool_args IS NULL
                        OR earlier.situation IS NOT DISTINCT FROM q.situation)
                   AND earlier.kind = q.kind AND earlier.created_at < q.created_at
                   AND earlier.answered_by IS DISTINCT FROM 'decision-model') END)
         FROM heads_down_questions q
         WHERE width_bucket(q.created_at, $1) > 0
           AND q.answered_by IS DISTINCT FROM 'decision-model'
         GROUP BY week",
    )
    .bind(starts)
    .fetch_all(db)
    .await?;
    for (week, questions, repeats) in asked {
        if let Some(week) = week_mut(weeks, week) {
            week.questions = questions;
            week.repeat_questions = repeats;
        }
    }
    let answered: Vec<(i32, i64, f64)> = sqlx::query_as(
        "SELECT width_bucket(answered_at, $1) AS week, count(*),
             percentile_cont(0.5) WITHIN GROUP (
                 ORDER BY extract(epoch FROM answered_at - created_at)::float8)
         FROM heads_down_questions
         WHERE width_bucket(answered_at, $1) > 0
           AND answered_by IS DISTINCT FROM 'decision-model'
         GROUP BY week",
    )
    .bind(starts)
    .fetch_all(db)
    .await?;
    for (week, answers, median) in answered {
        if let Some(week) = week_mut(weeks, week) {
            week.answers = answers;
            week.median_answer_seconds = Some(median);
        }
    }
    Ok(())
}

async fn count_verdicts(
    db: &PgPool,
    starts: &[DateTime<Utc>],
    weeks: &mut [WeekScore],
) -> sqlx::Result<()> {
    // By when the call was judged, so all four counts cover the same calls.
    let verdicts: Vec<(i32, i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT week, count(*) FILTER (WHERE verdict = 'approve'),
             count(*) FILTER (WHERE verdict = 'ask'),
             count(*) FILTER (WHERE verdict = 'approve' AND choice IN ('approve', 'deny')),
             count(*) FILTER (WHERE verdict = 'approve' AND choice = 'deny')
         FROM (SELECT width_bucket(created_at, $1) AS week,
                   decision_review->>'decision' AS verdict, choice
               FROM heads_down_questions WHERE decision_review IS NOT NULL) AS judged
         WHERE week > 0
         GROUP BY week",
    )
    .bind(starts)
    .fetch_all(db)
    .await?;
    for (week, approved, asked, answered, denied) in verdicts {
        if let Some(week) = week_mut(weeks, week) {
            week.model_approved = approved;
            week.model_asked = asked;
            week.model_approved_answered = answered;
            week.model_approved_denied = denied;
        }
    }
    Ok(())
}

async fn tool_denials(db: &PgPool, starts: &[DateTime<Utc>]) -> sqlx::Result<Vec<ToolDenials>> {
    let rows: Vec<(String, i32, i64, i64)> = sqlx::query_as(
        "SELECT action, width_bucket(answered_at, $1) AS week, count(*),
             count(*) FILTER (WHERE choice = 'deny')
         FROM heads_down_questions
         WHERE width_bucket(answered_at, $1) > 0 AND kind = 'approval' AND action IS NOT NULL
           AND answered_by IS DISTINCT FROM 'decision-model'
         GROUP BY action, week",
    )
    .bind(starts)
    .fetch_all(db)
    .await?;
    let mut by_tool: BTreeMap<String, Vec<ApprovalAnswers>> = BTreeMap::new();
    for (tool, week, answered, denied) in rows {
        let weeks = by_tool
            .entry(tool)
            .or_insert_with(|| vec![ApprovalAnswers::default(); starts.len()]);
        if let Some(week) = week_mut(weeks, week) {
            *week = ApprovalAnswers { answered, denied };
        }
    }
    let mut tools: Vec<ToolDenials> = by_tool
        .into_iter()
        .map(|(tool, weeks)| ToolDenials { tool, weeks })
        .collect();
    tools.sort_by_key(|t| std::cmp::Reverse(t.weeks.iter().map(|w| w.denied).sum::<i64>()));
    Ok(tools)
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    #[test]
    fn weeks_start_on_local_mondays_and_end_with_this_one() {
        let zone = FixedOffset::west_opt(5 * 3600).unwrap();
        // Sunday evening there, already Monday in UTC.
        let now = zone.with_ymd_and_hms(2026, 10, 18, 22, 0, 0).unwrap();
        let starts: Vec<(String, String)> = week_starts(&now)
            .iter()
            .map(|(day, start)| (day.to_string(), start.to_rfc3339()))
            .collect();
        let expected = ["2026-09-21", "2026-09-28", "2026-10-05", "2026-10-12"]
            .map(|day| (day.to_string(), format!("{day}T05:00:00+00:00")));
        assert_eq!(starts, expected);
    }

    #[test]
    fn a_week_outside_the_scorecard_has_no_entry() {
        let mut weeks = [10, 20];
        assert_eq!(week_mut(&mut weeks, 2), Some(&mut 20));
        for week in [i32::MIN, -1, 0, 3] {
            assert_eq!(week_mut(&mut weeks, week), None, "{week}");
        }
    }
}
