//! Routes for the Heads down page, mounted under /api/heads-down: turn the
//! loop on and off, read what each pass did, leave it messages, and answer its
//! questions.

use std::convert::Infallible;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use chrono::{DateTime, Local, Utc};
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use super::attention::settle_question_attention;
use super::config::{
    HeadsDownConfig, MAX_PASS_TIMEOUT_MINUTES, MAX_ROUTINES_PER_PASS, MAX_SHIP_CHECK_MINUTES,
    MAX_SHIP_MONITOR_WINDOW_MINUTES, MIN_SHIP_CHECK_MINUTES, NightShift, WorkingHours,
    get_heads_down_config, heads_down_config_or_default, is_hhmm, save_heads_down_config,
    start_of_local_day,
};
use super::config::{is_night_shift, is_within_working_hours, routine_switch};
use super::control::{
    ControlError, NOT_RUNNING, clear_heads_down, next_pass_at, parse_stop_time, pause_heads_down,
    resume_heads_down, set_heads_down_stop_time, start_heads_down, stop_heads_down,
    wake_heads_down,
};
use super::conversation::{RunConversation, latest_run_conversation};
use super::decision_memory::save_due_decisions;
use super::hub::HeadsDownStreamEvent;
use super::pass::pass_model_choice;
use super::routines::{
    DueInput, EVERY_PATTERN, NewRoutine, NightShiftMode, RoutineCatalog, RoutineFileError,
    RoutineSource, delete_routine_file, is_routine_name, reload_routines, routine_catalog,
    routine_schedules, set_routine_enabled, with_switches, write_routine_file,
};
use super::scorecard::{Scorecard, scorecard};
use super::service::{
    AnswerError, AnswerInput, DeleteComment, HeadsDownPass, ListQuestionsOptions, QuestionStatus,
    StopAtChange, add_message, add_stream_comment, answer_question, count_passes_since,
    delete_unread_comment, dismiss_question, get_active_run, get_pass, last_finished_pass,
    list_auto_approvals, list_messages, list_passes, list_questions, list_unattended_tools,
    pass_call_summaries, pass_limit_reached, pass_usage_since, routine_history,
    set_tool_unattended,
};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::chat::service::get_messages;
use crate::features::chat::usage::{UsageTotals, usage_by_session};
use crate::features::work_streams::service::get_stream;
use crate::features::{Patch, QueryPairs, json_body, parse_uuid};

const HEARTBEAT: Duration = Duration::from_secs(25);

/// One pass a minute, all day: past that the loop couldn't start them anyway.
const MAX_PASSES_PER_DAY: i64 = 24 * 60;

/// A page of rules at most: every pass carries the guidance in its prompt.
const MAX_GUIDANCE_CHARS: usize = 4000;

const MAX_MESSAGE_CHARS: usize = 4000;
const MAX_FOCUS_CHARS: usize = 2000;
const DAY_MINUTES: i64 = 24 * 60;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(status_route))
        .route("/start", post(start_route))
        .route("/stop", post(stop_route))
        .route("/pause", post(pause_route))
        .route("/resume", post(resume_route))
        .route("/wake", post(wake_route))
        .route("/stop-at", put(stop_at_route))
        .route("/clear", post(clear_route))
        .route("/config", get(get_config_route).put(put_config_route))
        .route("/routines", get(routines_route).post(add_routine_route))
        .route("/routines/reload", post(reload_routines_route))
        .route("/routines/{name}/enabled", put(routine_enabled_route))
        .route("/routines/{name}", delete(delete_routine_route))
        .route("/allowed-tools", get(allowed_tools_route))
        .route("/allowed-tools/{id}", put(allow_tool_route))
        .route("/auto-approvals", get(auto_approvals_route))
        .route("/passes", get(passes_route))
        .route("/scorecard", get(scorecard_route))
        .route("/passes/{id}", get(pass_route))
        .route("/conversation", get(conversation_route))
        .route("/messages", get(messages_route).post(add_message_route))
        .route("/messages/{id}", delete(delete_comment_route))
        .route("/questions", get(questions_route))
        .route("/questions/{id}/answer", post(answer_route))
        .route("/questions/{id}/dismiss", post(dismiss_route))
        .route("/stream", get(stream_route))
}

fn changed(state: &AppState) {
    state.heads_down.hub.publish(HeadsDownStreamEvent::Changed);
}

fn chars(text: &str) -> usize {
    text.encode_utf16().count()
}

/// A refusal is the client's to fix; anything else is the server's.
fn control_error(e: ControlError, status: StatusCode) -> ApiError {
    match e {
        ControlError::Refused(reason) => ApiError::new(status, reason),
        ControlError::Db(e) => e.into(),
    }
}

/// A stop time as an ISO timestamp with an offset, or a local "HH:MM".
fn stop_time(raw: &str) -> ApiResult<DateTime<Utc>> {
    parse_stop_time(raw, &Local::now())
        .ok_or_else(|| ApiError::bad_request("give an ISO timestamp or HH:MM"))
}

async fn status_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let db = state.db.pool()?;
    let now = Local::now();
    let open = ListQuestionsOptions::default();
    let today = start_of_local_day(&now);
    let (run, questions, passes_today, usage_today) = tokio::try_join!(
        get_active_run(db),
        list_questions(db, &open),
        count_passes_since(db, today),
        pass_usage_since(db, today),
    )?;
    // A settings file that won't parse mustn't take the page down with it.
    let hd = heads_down_config_or_default(&state.settings).await;
    // This run's last pass: a pass from an earlier run says nothing about
    // when this one looks next.
    let last = match &run {
        Some(run) => last_finished_pass(db, run.id).await?,
        None => None,
    };
    let slept = last
        .as_ref()
        .and_then(|last| Some((last.finished_at?.0, last.sleep_minutes?)));
    let next_pass = match (&run, slept) {
        (Some(run), Some((finished, sleep))) if run.paused_at.is_none() => {
            let next = next_pass_at(db, &hd, finished, sleep.into()).await?;
            // A pass due after the stop time never runs: the run stops first.
            run.stop_at.is_none_or(|stop| next < stop.0).then_some(next)
        }
        _ => None,
    };
    let model = pass_model_choice(&state.secrets, &state.settings, &hd)
        .await
        .ok()
        .flatten();
    Ok(Json(json!({
        "run": run,
        "lastPass": last,
        "nextPassAt": next_pass.map(yarvis_db::Timestamp),
        "openQuestionCount": questions.len(),
        "passesToday": passes_today,
        "maxPassesPerDay": hd.max_passes_per_day,
        "usageToday": usage_today,
        "model": model,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartBody {
    focus: Option<String>,
    #[serde(default)]
    stop_at: Patch<String>,
}

async fn start_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<Value>> {
    // No body at all starts with no focus.
    let body: StartBody = if body.is_empty() {
        StartBody {
            focus: None,
            stop_at: Patch::Absent,
        }
    } else {
        json_body(&body)?
    };
    let focus = body.focus.as_deref().map(str::trim);
    if focus.is_some_and(|f| chars(f) > MAX_FOCUS_CHARS) {
        return Err(ApiError::bad_request("focus is too long"));
    }
    let stop_at = match body.stop_at {
        Patch::Absent => StopAtChange::Keep,
        Patch::Null => StopAtChange::Set(None),
        Patch::Value(raw) => StopAtChange::Set(Some(stop_time(&raw)?)),
    };
    let db = state.db.pool()?;
    let run = start_heads_down(&state, db, focus.filter(|f| !f.is_empty()), stop_at)
        .await
        .map_err(|e| control_error(e, StatusCode::BAD_REQUEST))?;
    Ok(Json(json!(run)))
}

async fn stop_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let run = stop_heads_down(&state, state.db.pool()?)
        .await
        .map_err(|e| control_error(e, StatusCode::BAD_REQUEST))?;
    Ok(Json(json!({ "stopped": run.is_some() })))
}

async fn pause_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let run = pause_heads_down(&state, state.db.pool()?)
        .await
        .map_err(|e| control_error(e, StatusCode::BAD_REQUEST))?
        .ok_or_else(|| ApiError::conflict(NOT_RUNNING))?;
    Ok(Json(json!(run)))
}

async fn resume_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let run = resume_heads_down(&state, state.db.pool()?)
        .await
        .map_err(|e| control_error(e, StatusCode::BAD_REQUEST))?
        .ok_or_else(|| ApiError::conflict("heads-down mode isn't paused"))?;
    Ok(Json(json!(run)))
}

async fn wake_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let run = wake_heads_down(&state, state.db.pool()?)
        .await
        .map_err(|e| control_error(e, StatusCode::CONFLICT))?;
    Ok(Json(json!(run)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopAtBody {
    stop_at: Option<String>,
}

async fn stop_at_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<Value>> {
    let body: StopAtBody = json_body(&body)?;
    let stop_at = body.stop_at.as_deref().map(stop_time).transpose()?;
    let run = set_heads_down_stop_time(&state, state.db.pool()?, stop_at)
        .await
        .map_err(|e| match e {
            ControlError::Refused(NOT_RUNNING) => ApiError::conflict(NOT_RUNNING),
            e => control_error(e, StatusCode::BAD_REQUEST),
        })?;
    Ok(Json(json!(run)))
}

async fn clear_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let cleared = clear_heads_down(&state, state.db.pool()?)
        .await
        .map_err(|e| control_error(e, StatusCode::CONFLICT))?;
    Ok(Json(json!(cleared)))
}

async fn get_config_route(State(state): State<AppState>) -> ApiResult<Json<HeadsDownConfig>> {
    Ok(Json(get_heads_down_config(&state.settings).await?))
}

/// The settings form. Fields marked optional may be left out by a client
/// that doesn't know about them, which keeps what is stored.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigBody {
    min_sleep_minutes: i64,
    max_sleep_minutes: i64,
    idle_sleep_minutes: i64,
    working_hours: Option<WorkingHours>,
    user_away_after_minutes: i64,
    pass_timeout_minutes: Option<i64>,
    provider: Option<String>,
    model: Option<String>,
    guidance: Option<String>,
    max_routines_per_pass: Option<i64>,
    always_on: Option<bool>,
    #[serde(default)]
    night_shift: Patch<NightShift>,
    night_shift_min_sleep_minutes: Option<i64>,
    #[serde(default)]
    max_passes_per_day: Patch<i64>,
    ship_monitor_window_minutes: Option<i64>,
    ship_check_every_minutes: Option<i64>,
}

fn check_range(field: &str, value: Option<i64>, min: i64, max: i64) -> ApiResult<()> {
    match value {
        Some(v) if !(min..=max).contains(&v) => Err(ApiError::bad_request(format!(
            "{field} must be between {min} and {max}"
        ))),
        _ => Ok(()),
    }
}

fn check_hhmm(field: &str, value: &str) -> ApiResult<()> {
    if is_hhmm(value) {
        Ok(())
    } else {
        Err(ApiError::bad_request(format!("{field} must be HH:MM")))
    }
}

impl ConfigBody {
    fn validate(&self) -> ApiResult<()> {
        check_range(
            "minSleepMinutes",
            Some(self.min_sleep_minutes),
            1,
            DAY_MINUTES,
        )?;
        check_range(
            "maxSleepMinutes",
            Some(self.max_sleep_minutes),
            1,
            DAY_MINUTES,
        )?;
        check_range(
            "idleSleepMinutes",
            Some(self.idle_sleep_minutes),
            1,
            DAY_MINUTES,
        )?;
        check_range(
            "userAwayAfterMinutes",
            Some(self.user_away_after_minutes),
            1,
            7 * DAY_MINUTES,
        )?;
        check_range(
            "passTimeoutMinutes",
            self.pass_timeout_minutes,
            1,
            MAX_PASS_TIMEOUT_MINUTES,
        )?;
        check_range(
            "maxRoutinesPerPass",
            self.max_routines_per_pass,
            0,
            MAX_ROUTINES_PER_PASS,
        )?;
        check_range(
            "nightShiftMinSleepMinutes",
            self.night_shift_min_sleep_minutes,
            1,
            DAY_MINUTES,
        )?;
        if let Patch::Value(n) = self.max_passes_per_day {
            check_range("maxPassesPerDay", Some(n), 1, MAX_PASSES_PER_DAY)?;
        }
        check_range(
            "shipMonitorWindowMinutes",
            self.ship_monitor_window_minutes,
            0,
            MAX_SHIP_MONITOR_WINDOW_MINUTES,
        )?;
        check_range(
            "shipCheckEveryMinutes",
            self.ship_check_every_minutes,
            MIN_SHIP_CHECK_MINUTES,
            MAX_SHIP_CHECK_MINUTES,
        )?;
        if let Some(hours) = &self.working_hours {
            if hours.days.len() > 7 || hours.days.iter().any(|d| *d > 6) {
                return Err(ApiError::bad_request(
                    "workingHours.days must be up to 7 days from 0 to 6",
                ));
            }
            check_hhmm("workingHours.start", &hours.start)?;
            check_hhmm("workingHours.end", &hours.end)?;
        }
        if let Patch::Value(shift) = &self.night_shift {
            check_hhmm("nightShift.start", &shift.start)?;
            check_hhmm("nightShift.end", &shift.end)?;
        }
        for (field, value) in [("provider", &self.provider), ("model", &self.model)] {
            if value.as_deref() == Some("") {
                return Err(ApiError::bad_request(format!("{field} can't be empty")));
            }
        }
        if self
            .guidance
            .as_deref()
            .is_some_and(|g| chars(g.trim()) > MAX_GUIDANCE_CHARS)
        {
            return Err(ApiError::bad_request(format!(
                "guidance must be at most {MAX_GUIDANCE_CHARS} characters"
            )));
        }
        if self.min_sleep_minutes > self.max_sleep_minutes {
            return Err(ApiError::bad_request("min sleep must not exceed max sleep"));
        }
        if self.idle_sleep_minutes > self.max_sleep_minutes {
            return Err(ApiError::bad_request(
                "idle sleep must not exceed max sleep",
            ));
        }
        Ok(())
    }

    /// The config to save: what was sent, and what is stored for each
    /// optional field left out. `null` clears night shift and the pass limit.
    fn merged(self, stored: &HeadsDownConfig) -> HeadsDownConfig {
        HeadsDownConfig {
            min_sleep_minutes: self.min_sleep_minutes,
            max_sleep_minutes: self.max_sleep_minutes,
            idle_sleep_minutes: self.idle_sleep_minutes,
            working_hours: self.working_hours,
            user_away_after_minutes: self.user_away_after_minutes,
            pass_timeout_minutes: self
                .pass_timeout_minutes
                .unwrap_or(stored.pass_timeout_minutes),
            provider: self.provider,
            model: self.model,
            guidance: self
                .guidance
                .map(|g| g.trim().to_string())
                .filter(|g| !g.is_empty()),
            max_routines_per_pass: self
                .max_routines_per_pass
                .unwrap_or(stored.max_routines_per_pass),
            ship_monitor_window_minutes: self
                .ship_monitor_window_minutes
                .unwrap_or(stored.ship_monitor_window_minutes),
            ship_check_every_minutes: self
                .ship_check_every_minutes
                .unwrap_or(stored.ship_check_every_minutes),
            always_on: self.always_on.unwrap_or(stored.always_on),
            night_shift: self
                .night_shift
                .into_option()
                .unwrap_or_else(|| stored.night_shift.clone()),
            night_shift_min_sleep_minutes: self
                .night_shift_min_sleep_minutes
                .unwrap_or(stored.night_shift_min_sleep_minutes),
            max_passes_per_day: self
                .max_passes_per_day
                .into_option()
                .unwrap_or(stored.max_passes_per_day),
            routines: stored.routines.clone(),
        }
    }
}

async fn put_config_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<Json<HeadsDownConfig>> {
    let body: ConfigBody = json_body(&body)?;
    body.validate()?;
    let db = state.db.pool()?;
    let stored = get_heads_down_config(&state.settings).await?;
    let now = Local::now();
    let was_held_by_limit = pass_limit_reached(db, &stored, &now).await?;
    let saved = save_heads_down_config(&state.settings, body.merged(&stored)).await?;
    changed(&state);
    // Turning always-on on starts a run now, and lifting a limit that held
    // the loop lets it run.
    let limit_lifted = was_held_by_limit && !pass_limit_reached(db, &saved, &now).await?;
    if (saved.always_on && !stored.always_on) || limit_lifted {
        state.heads_down.wake();
    }
    Ok(Json(saved))
}

// The files say what each routine does and the switches in the settings
// whether it runs: the page lists what loaded, where each stands, names the
// directory, and shows files that failed. Writes go through the same file
// helpers a pass's approved proposal uses.
async fn routines_response(state: &AppState, catalog: &RoutineCatalog) -> ApiResult<Value> {
    let history = routine_history(state.db.pool()?).await?;
    let config = heads_down_config_or_default(&state.settings).await;
    let local = Local::now();
    let now = local.with_timezone(&Utc);
    let routines = with_switches(&catalog.routines, &config.routines);
    let schedules = routine_schedules(&DueInput {
        routines: &routines,
        last_done: &history.last_done,
        last_offered: &history.last_offered,
        now,
        within_working_hours: is_within_working_hours(&local, config.working_hours.as_ref()),
        during_night_shift: is_night_shift(&local, config.night_shift.as_ref()),
        limit: usize::try_from(config.max_routines_per_pass).unwrap_or(0),
    });
    let listed: Vec<Value> = routines
        .iter()
        .map(|r| {
            let schedule = schedules.get(&r.name);
            json!({
                "name": r.name,
                "description": r.description,
                "everyMinutes": r.every_minutes,
                "workingHoursOnly": r.working_hours_only,
                "nightShift": r.night_shift,
                "enabled": r.enabled,
                "enabledByDefault": r.enabled_by_default,
                // The user's own switch, or null when the file's default decides.
                "switchedTo": routine_switch(&config.routines, &r.name),
                "once": r.once,
                "source": r.source,
                "path": (r.source == RoutineSource::User).then_some(&r.path),
                "tools": r.tools,
                "config": r.config,
                "body": r.prompt,
                "lastDoneAt": history.last_done.get(&r.name).map(|t| yarvis_db::Timestamp(*t)),
                "nextPass": schedule.is_some_and(|s| s.next_pass),
                "queued": schedule.is_some_and(|s| s.queued),
                "dueAt": schedule.and_then(|s| s.due_at),
                "heldBy": schedule.and_then(|s| s.held_by),
            })
        })
        .collect();
    Ok(json!({
        "routines": listed,
        "problems": catalog.problems,
        "userDir": catalog.user_dir,
        "maxRoutinesPerPass": config.max_routines_per_pass,
    }))
}

async fn routines_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let catalog = routine_catalog(&state.heads_down.routines).await;
    Ok(Json(routines_response(&state, &catalog).await?))
}

async fn reload_routines_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let catalog = reload_routines(&state.heads_down.routines).await;
    Ok(Json(routines_response(&state, &catalog).await?))
}

fn routine_error(e: RoutineFileError) -> ApiError {
    match e {
        RoutineFileError::Refused(message) => ApiError::bad_request(message),
        other => ApiError::internal(other),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RoutineBody {
    name: String,
    description: String,
    every: Option<String>,
    once: Option<bool>,
    working_hours: Option<bool>,
    night_shift: Option<NightShiftMode>,
    tools: Option<Vec<String>>,
    body: String,
}

impl RoutineBody {
    fn checked(self) -> ApiResult<NewRoutine> {
        let description = self.description.trim().to_string();
        let body = self.body.trim().to_string();
        let tools = self.tools.unwrap_or_default();
        let every_ok = self.every.as_deref().is_none_or(|e| {
            regex::Regex::new(EVERY_PATTERN)
                .expect("EVERY_PATTERN is a regex")
                .is_match(e)
        });
        if !is_routine_name(&self.name)
            || !(1..=200).contains(&chars(&description))
            || !every_ok
            || tools.len() > 20
            || tools.iter().any(|t| !(1..=200).contains(&chars(t)))
            || !(1..=4000).contains(&chars(&body))
        {
            return Err(ApiError::bad_request("invalid routine"));
        }
        let once = self.once.unwrap_or(false);
        if !once && self.every.is_none() {
            return Err(ApiError::bad_request(
                "give how often it runs, or make it a one-off",
            ));
        }
        Ok(NewRoutine {
            name: self.name,
            description,
            every: self.every,
            working_hours: self.working_hours.unwrap_or(false),
            night_shift: self.night_shift.unwrap_or_default(),
            tools,
            config: Default::default(),
            once,
            body,
        })
    }
}

async fn add_routine_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let routine = json_body::<RoutineBody>(&body)?.checked()?;
    let routines = &state.heads_down.routines;
    write_routine_file(routines, &state.settings, &routine, false)
        .await
        .map_err(routine_error)?;
    changed(&state);
    let catalog = routine_catalog(routines).await;
    Ok((
        StatusCode::CREATED,
        Json(routines_response(&state, &catalog).await?),
    ))
}

#[derive(Deserialize)]
struct EnabledBody {
    enabled: bool,
}

async fn routine_enabled_route(
    State(state): State<AppState>,
    Path(name): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let body: EnabledBody = json_body(&body)?;
    let routines = &state.heads_down.routines;
    set_routine_enabled(routines, &state.settings, &name, body.enabled)
        .await
        .map_err(routine_error)?;
    changed(&state);
    let catalog = routine_catalog(routines).await;
    Ok(Json(routines_response(&state, &catalog).await?))
}

async fn delete_routine_route(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    let routines = &state.heads_down.routines;
    delete_routine_file(routines, &name)
        .await
        .map_err(routine_error)?;
    changed(&state);
    let catalog = routine_catalog(routines).await;
    Ok(Json(routines_response(&state, &catalog).await?))
}

// MCP tools heads-down mode may call without asking. Kept with the tool's
// other consent in Postgres, and reset with it when the tool changes.
async fn allowed_tools_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(list_unattended_tools(state.db.pool()?).await?)))
}

#[derive(Deserialize)]
struct AllowBody {
    allowed: bool,
}

async fn allow_tool_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let body: AllowBody = json_body(&body)?;
    if !set_tool_unattended(state.db.pool()?, &id, body.allowed).await? {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no MCP tool with that id",
        ));
    }
    Ok(Json(json!({ "id": id, "allowed": body.allowed })))
}

/// Calls the decision model approved on the user's behalf, so they can see
/// what ran without them.
async fn auto_approvals_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(
        list_auto_approvals(state.db.pool()?, 20).await?
    )))
}

/// Each pass with how many calls it made and which failed, so a failure
/// reads without opening it.
async fn passes_route(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    let db = state.db.pool()?;
    let passes = list_passes(db, 50).await?;
    let sessions: Vec<_> = passes.iter().filter_map(|p| p.chat_session_id).collect();
    let (summaries, usage) = tokio::try_join!(
        pass_call_summaries(db, &sessions),
        usage_by_session(db, &sessions),
    )?;
    Ok(Json(
        passes
            .into_iter()
            .map(|pass| {
                let used = pass.chat_session_id.and_then(|id| usage.get(&id));
                with_summary(pass, &summaries, used)
            })
            .collect(),
    ))
}

async fn scorecard_route(State(state): State<AppState>) -> ApiResult<Json<Scorecard>> {
    Ok(Json(scorecard(state.db.pool()?, &Local::now()).await?))
}

fn with_summary(
    pass: HeadsDownPass,
    summaries: &std::collections::HashMap<uuid::Uuid, super::service::PassCallSummary>,
    usage: Option<&UsageTotals>,
) -> Value {
    let summary = pass
        .chat_session_id
        .and_then(|id| summaries.get(&id).cloned())
        .unwrap_or_default();
    let mut value = json!(pass);
    if let (Value::Object(map), Value::Object(extra)) = (&mut value, json!(summary)) {
        map.extend(extra);
        map.insert("usage".into(), json!(usage));
    }
    value
}

/// A pass with its transcript: the hidden chat session it ran in.
async fn pass_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    let db = state.db.pool()?;
    let pass = get_pass(db, id).await?.ok_or_else(ApiError::not_found)?;
    let messages = match pass.chat_session_id {
        Some(session) => get_messages(db, session).await?,
        None => Vec::new(),
    };
    Ok(Json(json!({ "pass": pass, "messages": messages })))
}

/// What the user and Yarvis said across the latest run's passes, in order.
async fn conversation_route(State(state): State<AppState>) -> ApiResult<Json<RunConversation>> {
    Ok(Json(latest_run_conversation(state.db.pool()?).await?))
}

async fn messages_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(list_messages(state.db.pool()?, 50).await?)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageBody {
    body: String,
    /// Leaves the message on this work stream rather than for the whole run.
    stream_id: Option<uuid::Uuid>,
}

async fn add_message_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let body: MessageBody = json_body(&body)?;
    let text = body.body.trim();
    if text.is_empty() || chars(text) > MAX_MESSAGE_CHARS {
        return Err(ApiError::bad_request(format!(
            "body must be 1 to {MAX_MESSAGE_CHARS} characters"
        )));
    }
    let db = state.db.pool()?;
    let (message, on_paused_stream) = match body.stream_id {
        None => (add_message(db, text).await?, false),
        Some(id) => {
            let stream = get_stream(db, id).await?.ok_or_else(ApiError::not_found)?;
            let comment = add_stream_comment(db, id, text).await?;
            (comment, stream.paused_at.is_some())
        }
    };
    changed(&state);
    // No pass reads a paused stream's comment, so there is nothing to wake for.
    if !on_paused_stream {
        state.heads_down.wake();
    }
    Ok((StatusCode::CREATED, Json(json!(message))))
}

async fn delete_comment_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    match delete_unread_comment(state.db.pool()?, id).await? {
        DeleteComment::Deleted => {
            changed(&state);
            Ok(Json(json!({ "deleted": true })))
        }
        DeleteComment::AlreadyRead => Err(ApiError::conflict(
            "heads-down mode has already read that comment",
        )),
        DeleteComment::NotFound => Err(ApiError::not_found()),
    }
}

async fn questions_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let statuses = if query.get("status") == Some("all") {
        vec![
            QuestionStatus::Open,
            QuestionStatus::Answered,
            QuestionStatus::Dismissed,
        ]
    } else {
        vec![QuestionStatus::Open]
    };
    let options = ListQuestionsOptions {
        statuses,
        since: None,
        limit: 100,
    };
    Ok(Json(json!(
        list_questions(state.db.pool()?, &options).await?
    )))
}

async fn answer_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    let input: AnswerInput = json_body(&body)?;
    let choice_ok = input
        .choice
        .as_deref()
        .is_none_or(|c| (1..=80).contains(&chars(c)));
    let answer_ok = input
        .answer
        .as_deref()
        .is_none_or(|a| (1..=4000).contains(&chars(a)));
    if !choice_ok || !answer_ok {
        return Err(ApiError::bad_request(
            "choice must be 1 to 80 characters and answer 1 to 4000",
        ));
    }
    if input.choice.is_none() && input.answer.is_none() {
        return Err(ApiError::bad_request("give a choice or an answer"));
    }
    let db = state.db.pool()?;
    let question = answer_question(db, id, &input).await.map_err(|e| match e {
        AnswerError::Refused(reason) => ApiError::conflict(reason),
        AnswerError::Db(e) => e.into(),
    })?;
    // The answer is in, so a failure clearing the bell mustn't keep it from the loop.
    changed(&state);
    state.heads_down.wake();
    let saving = state.clone();
    tokio::spawn(async move { save_due_decisions(&saving).await });
    if let Err(e) = settle_question_attention(db, id).await {
        tracing::error!("[heads-down] clearing an answered question's bell item failed: {e}");
    }
    Ok(Json(json!(question)))
}

async fn dismiss_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let gone = || ApiError::new(StatusCode::NOT_FOUND, "no open question with that id");
    let id = parse_uuid(&id).ok_or_else(gone)?;
    let db = state.db.pool()?;
    if !dismiss_question(db, id).await? {
        return Err(gone());
    }
    settle_question_attention(db, id).await?;
    changed(&state);
    Ok(Json(json!({ "dismissed": true })))
}

fn frame(event: &HeadsDownStreamEvent) -> Result<Event, Infallible> {
    Ok(Event::default().data(serde_json::to_string(event).expect("an event serializes")))
}

/// Live updates for the page. Forward only: a page that reconnects re-reads
/// the routes above. A page that falls more than the hub's buffer behind
/// loses the oldest events.
async fn stream_route(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = state.heads_down.hub.subscribe();
    let frames = futures_util::stream::unfold(events, |mut events| async move {
        loop {
            match tokio::time::timeout(HEARTBEAT, events.recv()).await {
                Ok(Ok(event)) => return Some((frame(&event), events)),
                Ok(Err(RecvError::Lagged(_))) => continue,
                Ok(Err(RecvError::Closed)) => return None,
                Err(_) => return Some((frame(&HeadsDownStreamEvent::Ping), events)),
            }
        }
    });
    Sse::new(frames)
}
