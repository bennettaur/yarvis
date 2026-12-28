//! `/api/sidecar/api/jobs`: the built-in jobs' state and run now, the
//! consent settings for the jobs that reach off the machine, and the user's
//! own scheduled jobs.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::agent_jobs::{
    AgentJob, AgentJobInput, AgentJobTarget, CLAUDE_PERMISSION_MODES, RUNS_LISTED,
    agent_job_statuses, create_agent_job, delete_agent_job, get_agent_job, job_scheduler_name,
    list_agent_job_runs, set_agent_job_enabled, update_agent_job,
};
use super::config::{JobConfigUpdate, get_job_config, save_job_config};
use super::cron::is_valid_cron;
use super::registry::{all_jobs, find_any_job, find_job};
use super::scheduler::{JobDefinition, JobTrigger, RunOutcome, RunStatus, job_statuses, run_job};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::cc::list_projects;
use crate::features::{json_body, parse_uuid};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route))
        .route("/config", get(get_config_route).put(put_config_route))
        .route("/agent-jobs", get(list_agent_jobs_route).post(create_route))
        .route("/agent-jobs/{id}", put(update_route).delete(delete_route))
        .route("/agent-jobs/{id}/enabled", put(enabled_route))
        .route("/agent-jobs/{id}/runs", get(runs_route))
        .route("/agent-jobs/{id}/run", post(run_agent_job_route))
        .route("/{name}/run", post(run_route))
}

async fn list_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let jobs = job_statuses(&all_jobs(), state.db.pool()?, Utc::now()).await?;
    Ok(Json(json!({ "jobs": jobs })))
}

/// Runs a built-in job now, schedule or not. A job already in flight
/// answers 409 with `busy`: the lease refuses a second copy rather than
/// queueing it.
async fn run_route(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> ApiResult<(StatusCode, Json<RunOutcome>)> {
    let job = find_job(&name).ok_or_else(unknown_job)?;
    run_now(&job, &state).await
}

async fn run_now(
    job: &JobDefinition,
    state: &AppState,
) -> ApiResult<(StatusCode, Json<RunOutcome>)> {
    let outcome = run_job(job, state, Utc::now(), JobTrigger::Manual).await?;
    let status = if outcome.status == RunStatus::Busy {
        StatusCode::CONFLICT
    } else {
        StatusCode::OK
    };
    Ok((status, Json(outcome)))
}

fn unknown_job() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "unknown job")
}

// The consent settings.

/// The settings, plus the project directories there are to allow, so the UI
/// needn't make a second call to the Claude Code routes.
async fn get_config_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let (config, projects) = tokio::join!(
        get_job_config(&state.settings),
        list_projects(&state.claude_home)
    );
    let available: Vec<_> = projects
        .map_err(ApiError::internal)?
        .into_iter()
        .map(|p| json!({ "dir": p.dir, "path": p.path }))
        .collect();
    Ok(Json(json!({
        "config": config?,
        "availableProjectDirs": available,
    })))
}

async fn put_config_route(State(state): State<AppState>, body: Bytes) -> ApiResult<Json<Value>> {
    let config: JobConfigUpdate = json_body(&body)?;
    check_project_dirs(&config.cc_digest_project_dirs)?;
    let saved = save_job_config(&state.settings, config).await?;
    Ok(Json(json!({ "config": saved })))
}

/// Directory names, never paths: the digest resolves them under
/// `~/.claude/projects`, so a separator or `..` must not get through.
fn check_project_dirs(dirs: &[String]) -> ApiResult<()> {
    if dirs.len() > 200 {
        return Err(ApiError::bad_request(
            "ccDigestProjectDirs holds at most 200 directories",
        ));
    }
    let plain = |dir: &String| {
        (1..=400).contains(&dir.len())
            && dir
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    if !dirs.iter().all(plain) {
        return Err(ApiError::bad_request(
            "each of ccDigestProjectDirs must be a directory name of letters, digits, '.', '_' and '-'",
        ));
    }
    Ok(())
}

// The user's scheduled jobs.

/// A user's job as the panel submits it.
#[derive(Deserialize)]
struct AgentJobBody {
    name: String,
    description: Option<String>,
    cron: String,
    prompt: String,
    enabled: bool,
    target: TargetBody,
}

#[derive(Deserialize)]
#[serde(tag = "kind")]
enum TargetBody {
    #[serde(rename = "yarvis")]
    Yarvis { specialist: Option<String> },
    #[serde(rename = "claude-code", rename_all = "camelCase")]
    ClaudeCode {
        cwd: String,
        model: Option<String>,
        permission_mode: Option<String>,
    },
}

/// Trimmed, then held to `min..=max` characters.
fn trimmed(field: &str, value: &str, min: usize, max: usize) -> ApiResult<String> {
    let value = value.trim();
    let len = value.chars().count();
    if len < min {
        return Err(ApiError::bad_request(format!("{field} is required")));
    }
    if len > max {
        return Err(ApiError::bad_request(format!(
            "{field} is longer than {max} characters"
        )));
    }
    Ok(value.to_string())
}

/// Validates a submitted job. The prompt is capped because it is stored and
/// sent to an agent on a schedule, and the cron expression goes through the
/// parser so a job is never saved with a schedule the tick would refuse.
fn agent_job_input(body: AgentJobBody) -> ApiResult<AgentJobInput> {
    let cron = trimmed("cron", &body.cron, 1, 200)?;
    if !is_valid_cron(&cron) {
        return Err(ApiError::bad_request("not a valid cron expression"));
    }
    let target = match body.target {
        TargetBody::Yarvis { specialist } => AgentJobTarget::Yarvis {
            specialist: specialist
                .map(|s| trimmed("specialist", &s, 1, 200))
                .transpose()?,
        },
        // The directory is checked when the job runs rather than here: one can
        // be removed between saving and running, so the runner checks anyway,
        // and refusing a path that is briefly unmounted would be wrong.
        TargetBody::ClaudeCode {
            cwd,
            model,
            permission_mode,
        } => AgentJobTarget::ClaudeCode {
            cwd: trimmed("cwd", &cwd, 1, 1_000)?,
            model: model.map(|m| check_model(&m)).transpose()?,
            permission_mode: permission_mode
                .map(|mode| {
                    CLAUDE_PERMISSION_MODES
                        .contains(&mode.as_str())
                        .then_some(mode)
                        .ok_or_else(|| ApiError::bad_request("unknown permissionMode"))
                })
                .transpose()?,
        },
    };
    Ok(AgentJobInput {
        name: trimmed("name", &body.name, 1, 200)?,
        description: body
            .description
            .map(|d| trimmed("description", &d, 0, 1_000))
            .transpose()?,
        cron,
        prompt: trimmed("prompt", &body.prompt, 1, 20_000)?,
        enabled: body.enabled,
        target,
    })
}

/// A model name, never free text: it becomes the argv element after
/// `--model`, and one opening with a dash would read as another flag.
fn check_model(model: &str) -> ApiResult<String> {
    let model = trimmed("model", model, 0, 200)?;
    let allowed = model
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if !allowed || model.starts_with('-') {
        return Err(ApiError::bad_request(
            "model must be letters, digits, '.', '_', ':' and '-', and can't start with '-'",
        ));
    }
    Ok(model)
}

/// Ids land in a uuid column, so a malformed one would otherwise come back
/// as a Postgres type error and a 500 for what is a bad request.
fn job_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request("invalid job id"))
}

/// Two jobs called "morning sweep" is ordinary use, so the unique name is a
/// 409 rather than a Postgres error.
fn saved(result: sqlx::Result<impl Into<Option<AgentJob>>>) -> ApiResult<Option<AgentJob>> {
    match result {
        Ok(job) => Ok(job.into()),
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23505") => {
            Err(ApiError::conflict("a job with that name already exists"))
        }
        Err(e) => Err(e.into()),
    }
}

async fn list_agent_jobs_route(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let jobs = agent_job_statuses(state.db.pool()?, Utc::now()).await?;
    Ok(Json(json!({ "jobs": jobs })))
}

async fn create_route(
    State(state): State<AppState>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let input = agent_job_input(json_body(&body)?)?;
    let job = saved(create_agent_job(state.db.pool()?, input).await)?.ok_or_else(unknown_job)?;
    Ok((StatusCode::CREATED, Json(json!({ "job": job }))))
}

async fn update_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let id = job_id(&id)?;
    let input = agent_job_input(json_body(&body)?)?;
    let job =
        saved(update_agent_job(state.db.pool()?, id, input).await)?.ok_or_else(unknown_job)?;
    Ok(Json(json!({ "job": job })))
}

#[derive(Deserialize)]
struct EnabledBody {
    enabled: bool,
}

async fn enabled_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let id = job_id(&id)?;
    let EnabledBody { enabled } = json_body(&body)?;
    let job = set_agent_job_enabled(state.db.pool()?, id, enabled)
        .await?
        .ok_or_else(unknown_job)?;
    Ok(Json(json!({ "job": job })))
}

async fn delete_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = job_id(&id)?;
    if !delete_agent_job(state.db.pool()?, id).await? {
        return Err(unknown_job());
    }
    Ok(Json(json!({ "deleted": true })))
}

/// A job's runs, newest first, with their output: a run's answer is why the
/// history exists, and the panel shows it inline.
async fn runs_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = job_id(&id)?;
    let db = state.db.pool()?;
    let job = get_agent_job(db, id).await?.ok_or_else(unknown_job)?;
    let runs = list_agent_job_runs(db, job.id, RUNS_LISTED).await?;
    Ok(Json(json!({ "runs": runs })))
}

/// Runs a user's job now, schedule or not, a paused one included: trying a
/// job before putting it on a schedule is the point. A copy already in
/// flight answers 409 with `busy`.
async fn run_agent_job_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<RunOutcome>)> {
    let id = job_id(&id)?;
    state.db.pool()?;
    let job = find_any_job(&state, &job_scheduler_name(id))
        .await
        .ok_or_else(unknown_job)?;
    run_now(&job, &state).await
}
