//! Starting, stopping, pausing and resuming heads-down mode, and setting when
//! it stops, shared by the page, the chat tools and the loop's scheduled stop
//! so each does the same steps. Clearing out its old work lives here too.

use chrono::{DateTime, Duration, Local, NaiveTime, TimeZone, Utc};
use serde::Serialize;
use sqlx::PgPool;

use super::attention::dismiss_open_questions;
use super::config::{
    HeadsDownConfig, disable_always_on, get_heads_down_config, heads_down_config_or_default,
    is_hhmm,
};
use super::hub::HeadsDownStreamEvent;
use super::service::{
    HeadsDownRun, StopAtChange, clear_messages, get_active_run, pass_limit_reached, pause_run,
    resume_run, set_stop_at, start_run, stop_run,
};
use crate::AppState;
use crate::features::jobs::store::{FinishJob, FinishStatus, claim_job, finish_job, get_job_run};
use crate::features::scheduled_tasks::service::{cancel_pending_wakes, list_pending_wakes};
use crate::features::work_streams::service::drop_open_streams;

/// When the loop starts the pass after one that finished at `finished`: once
/// its sleep is over, or sooner for a wake-up, but never under the shortest
/// sleep. The same rule the loop sleeps by.
pub async fn next_pass_at(
    db: &PgPool,
    config: &HeadsDownConfig,
    finished: DateTime<Utc>,
    sleep_minutes: i64,
) -> sqlx::Result<DateTime<Utc>> {
    let slept = finished + Duration::minutes(sleep_minutes);
    let soonest = finished + Duration::minutes(config.min_sleep_minutes);
    let wakes = list_pending_wakes(db).await?;
    Ok(match wakes.first() {
        Some(wake) => slept.min(wake.due_at.max(soonest)),
        None => slept,
    })
}

pub const NOT_RUNNING: &str = "heads-down mode isn't on";

/// A stop time has to be ahead, or the run would stop the moment it starts.
pub const STOP_TIME_PASSED: &str = "that stop time has already passed";

const WAKE_WHILE_PAUSED: &str = "heads-down mode is paused; resume it instead";

const WAKE_PAST_LIMIT: &str = "today's pass limit is reached";

const WAKE_WHILE_PASS_RUNS: &str = "a pass is already running";

const CLEAR_WHILE_RUNNING: &str = "pause or stop heads-down mode before clearing";

/// A pass paused on another instance can still be finishing its last tool call.
const CLEAR_WHILE_PASS_RUNS: &str = "a pass is still finishing; try again in a minute";

/// The database lease a pass holds while it runs, on whichever instance runs
/// it. Clearing holds it too, so no pass starts partway through.
pub const PASS_LEASE_NAME: &str = "heads-down";
const CLEAR_LEASE: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub enum ControlError {
    /// Refused, for this reason (shown to the user).
    #[error("{0}")]
    Refused(&'static str),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// Reads a stop time: a local "HH:MM", meaning its next occurrence in
/// `now`'s time zone (the machine's, outside tests; a time already past
/// today means tomorrow, as on the page), or an ISO timestamp with a UTC
/// offset. `None` when it is neither.
pub fn parse_stop_time<Tz: TimeZone>(input: &str, now: &DateTime<Tz>) -> Option<DateTime<Utc>> {
    if is_hhmm(input) {
        let time = NaiveTime::parse_from_str(input, "%H:%M").ok()?;
        let today = now.date_naive().and_time(time);
        let local = |naive| {
            let tz = now.timezone();
            tz.from_local_datetime(&naive)
                .earliest()
                // A time a clock change skips is taken an hour on.
                .or_else(|| {
                    tz.from_local_datetime(&(naive + Duration::hours(1)))
                        .earliest()
                })
                .map(|d| d.with_timezone(&Utc))
        };
        let at = local(today)?;
        return if at <= now.with_timezone(&Utc) {
            local(today + Duration::days(1))
        } else {
            Some(at)
        };
    }
    DateTime::parse_from_rfc3339(input)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// Tells the loop and the pass in flight that the stop time changed.
fn stop_time_changed(state: &AppState, run: &HeadsDownRun) {
    state.heads_down.reschedule();
    state
        .heads_down
        .update_pass_stop_time(run.stop_at.map(|t| t.0));
}

fn changed(state: &AppState) {
    state.heads_down.hub.publish(HeadsDownStreamEvent::Changed);
}

fn already_passed(stop_at: Option<DateTime<Utc>>) -> bool {
    stop_at.is_some_and(|at| at <= Utc::now())
}

/// Turns heads-down mode on, or updates the run already going (see
/// [`start_run`]), and wakes the loop for a pass.
pub async fn start_heads_down(
    state: &AppState,
    db: &PgPool,
    focus: Option<&str>,
    stop_at: StopAtChange,
) -> Result<HeadsDownRun, ControlError> {
    if let StopAtChange::Set(at) = stop_at
        && already_passed(at)
    {
        return Err(ControlError::Refused(STOP_TIME_PASSED));
    }
    let run = start_run(db, focus, stop_at).await?;
    changed(state);
    if stop_at != StopAtChange::Keep {
        stop_time_changed(state, &run);
    }
    state.heads_down.wake();
    Ok(run)
}

/// Sets when the active run stops, or clears it with `None`.
pub async fn set_heads_down_stop_time(
    state: &AppState,
    db: &PgPool,
    stop_at: Option<DateTime<Utc>>,
) -> Result<HeadsDownRun, ControlError> {
    if already_passed(stop_at) {
        return Err(ControlError::Refused(STOP_TIME_PASSED));
    }
    let run = set_stop_at(db, stop_at)
        .await?
        .ok_or(ControlError::Refused(NOT_RUNNING))?;
    changed(state);
    stop_time_changed(state, &run);
    Ok(run)
}

/// Stops the run and the pass in flight, and dismisses its open questions
/// and wake-ups, since no pass would read them. Turns always-on off too, or
/// the loop would start a fresh run a minute later.
pub async fn stop_heads_down(
    state: &AppState,
    db: &PgPool,
) -> Result<Option<HeadsDownRun>, ControlError> {
    // Before the run stops, so a loop cycle that finds no run can't still see
    // always-on and start a fresh one. A settings file that can't be read or
    // written mustn't keep the run going.
    let always_on = get_heads_down_config(&state.settings).await;
    match always_on {
        Ok(config) if config.always_on => {
            if let Err(e) = disable_always_on(&state.settings).await {
                tracing::error!("[heads-down] turning always-on off failed: {e}");
            }
        }
        Ok(_) => {}
        Err(e) => tracing::error!("[heads-down] turning always-on off failed: {e}"),
    }
    let run = stop_run(db).await?;
    state.heads_down.abort_pass();
    dismiss_open_questions(db).await?;
    cancel_pending_wakes(db).await?;
    changed(state);
    Ok(run)
}

/// Stops the pass in flight and runs no more until resumed. Open questions
/// stay: the user can still answer them, and the next pass reads the answers.
pub async fn pause_heads_down(
    state: &AppState,
    db: &PgPool,
) -> Result<Option<HeadsDownRun>, ControlError> {
    let run = pause_run(db).await?;
    if run.is_some() {
        state.heads_down.abort_pass();
    }
    changed(state);
    Ok(run)
}

/// Resumes a paused run and wakes the loop for a pass. `None` when no run was
/// paused.
pub async fn resume_heads_down(
    state: &AppState,
    db: &PgPool,
) -> Result<Option<HeadsDownRun>, ControlError> {
    let Some(run) = resume_run(db).await? else {
        return Ok(None);
    };
    changed(state);
    state.heads_down.wake();
    Ok(Some(run))
}

/// Has the loop run a pass now instead of sleeping on. Refused when no pass
/// could start, so the user isn't left waiting for one.
pub async fn wake_heads_down(state: &AppState, db: &PgPool) -> Result<HeadsDownRun, ControlError> {
    let run = get_active_run(db)
        .await?
        .ok_or(ControlError::Refused(NOT_RUNNING))?;
    if run.paused_at.is_some() {
        return Err(ControlError::Refused(WAKE_WHILE_PAUSED));
    }
    let config = heads_down_config_or_default(&state.settings).await;
    if pass_limit_reached(db, &config, &Local::now()).await? {
        return Err(ControlError::Refused(WAKE_PAST_LIMIT));
    }
    // The loop would only note a wake-up mid-pass and sleep before acting on
    // it. A page opened during a pass can't tell one is running.
    let lease_until = get_job_run(db, PASS_LEASE_NAME)
        .await?
        .and_then(|job| job.lease_until);
    if lease_until.is_some_and(|until| until.0 > Utc::now()) {
        return Err(ControlError::Refused(WAKE_WHILE_PASS_RUNS));
    }
    state.heads_down.wake();
    Ok(run)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Cleared {
    pub dropped_streams: usize,
    pub deleted_messages: u64,
}

/// Starts heads-down mode over: drops every open work stream, deletes the
/// user's messages, and dismisses open questions, which were about that
/// work. Refused while a run is going and not paused, or while a pass holds
/// the lease, since a pass may be partway through those streams.
pub async fn clear_heads_down(state: &AppState, db: &PgPool) -> Result<Cleared, ControlError> {
    if claim_job(db, PASS_LEASE_NAME, CLEAR_LEASE).await?.is_none() {
        return Err(ControlError::Refused(CLEAR_WHILE_PASS_RUNS));
    }
    let result = clear_holding_lease(state, db).await;
    // Released whatever happened, so a failed clear doesn't hold passes back
    // for the lease's full length.
    let released = finish_job(
        db,
        PASS_LEASE_NAME,
        FinishJob {
            status: FinishStatus::Skipped,
            error: None,
            cursor: None,
        },
    )
    .await;
    let cleared = result?;
    released?;
    Ok(cleared)
}

async fn clear_holding_lease(state: &AppState, db: &PgPool) -> Result<Cleared, ControlError> {
    if get_active_run(db)
        .await?
        .is_some_and(|run| run.paused_at.is_none())
    {
        return Err(ControlError::Refused(CLEAR_WHILE_RUNNING));
    }
    let dropped = drop_open_streams(db).await?;
    let deleted_messages = clear_messages(db).await?;
    dismiss_open_questions(db).await?;
    changed(state);
    Ok(Cleared {
        dropped_streams: dropped.len(),
        deleted_messages,
    })
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn at(local: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(&format!("{local}-04:00")).unwrap()
    }

    fn utc(s: &str) -> DateTime<Utc> {
        s.parse().unwrap()
    }

    #[test]
    fn reads_a_local_time_as_its_next_occurrence() {
        let now = at("2026-10-19T14:00:00");
        assert_eq!(
            parse_stop_time("19:00", &now),
            Some(utc("2026-10-19T23:00:00Z"))
        );
        // Already past today means tomorrow.
        assert_eq!(
            parse_stop_time("09:30", &now),
            Some(utc("2026-10-20T13:30:00Z"))
        );
        assert_eq!(
            parse_stop_time("14:00", &now),
            Some(utc("2026-10-20T18:00:00Z"))
        );
    }

    #[test]
    fn reads_an_iso_timestamp_with_an_offset_and_nothing_else() {
        let now = at("2026-10-19T14:00:00");
        assert_eq!(
            parse_stop_time("2026-10-21T09:00:00+02:00", &now),
            Some(utc("2026-10-21T07:00:00Z"))
        );
        for bad in ["2026-10-21T09:00:00", "7pm", "24:00", "tomorrow", ""] {
            assert_eq!(parse_stop_time(bad, &now), None, "{bad}");
        }
    }
}
