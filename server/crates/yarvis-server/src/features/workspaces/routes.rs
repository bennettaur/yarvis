//! `/api/sidecar/api/repos` and `/api/sidecar/api/workspaces`.

use std::collections::HashMap;
use std::convert::Infallible;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::brief::{ResolveBriefInput, resolve_workspace_brief};
use super::builtin_checks::{BUILT_IN_CHECKS, BuiltInCheck};
use super::decision_checks::{DecisionCheck, normalize_decision_checks};
use super::env_file::{fill_env_file, remove_env_file};
use super::env_template::{self, EnvTemplate, check_env_path, check_ttl};
use super::harnesses::{harness_user_launchable, is_valid_harness_id};
use super::playbooks::{PlaybookInput, normalize_playbooks};
use super::service::{
    self, ArchiveWorkspaceInput, CreateRepoInput, CreateWorkspaceInput, LinkIssueInput, PrLocator,
    ProvisionOptions, UpdateRepoInput, WorkspaceError, without_pending_brief,
};
use super::tracker::RepoTracker;
use crate::AppState;
use crate::auth::fresh::Fresh;
use crate::auth::{Admin, DeviceContext};
use crate::error::{ApiError, ApiResult};
use crate::factory_lines::BuilderIsolation;
use crate::features::factory::app_identity::GithubIdentity;
use crate::features::{Patch, QueryPairs, is_web_link, json_body, parse_uuid};
use crate::store::StoreError;

mod views;

/// The verification report's sections, in report order.
const REPORT_SECTIONS: [&str; 20] = [
    "summary",
    "changeMap",
    "claims",
    "risk",
    "malice",
    "security",
    "rollout",
    "externalServices",
    "bugs",
    "tests",
    "performance",
    "complexity",
    "comments",
    "observability",
    "quality",
    "repoVerify",
    "playbookVerify",
    "improvements",
    "approach",
    "flow",
];

/// Stored in report order without repeats, so the repo's set reads the same
/// however it was sent.
fn verification_checks(picked: Vec<String>) -> ApiResult<Vec<String>> {
    if picked.is_empty() || picked.len() > REPORT_SECTIONS.len() {
        return Err(ApiError::bad_request(format!(
            "verificationChecks must pick 1 to {} sections",
            REPORT_SECTIONS.len()
        )));
    }
    if let Some(unknown) = picked
        .iter()
        .find(|s| !REPORT_SECTIONS.contains(&s.as_str()))
    {
        return Err(ApiError::bad_request(format!(
            "unknown verification section: {unknown}"
        )));
    }
    Ok(REPORT_SECTIONS
        .iter()
        .filter(|s| picked.iter().any(|p| p == *s))
        .map(|s| s.to_string())
        .collect())
}

fn has_control_characters(text: &str) -> bool {
    text.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}

fn bad_id(what: &str) -> ApiError {
    ApiError::bad_request(format!("invalid {what}"))
}

fn uuid_param(raw: &str, what: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| bad_id(what))
}

fn db(state: &AppState) -> ApiResult<&sqlx::PgPool> {
    Ok(state.db.pool()?)
}

/// An error the service wrote for the user, with a status by kind:
/// "not found" is 404, "being archived" 409, a missing scope 403, anything /// else 400.
fn error_status(e: WorkspaceError) -> ApiError {
    match e {
        WorkspaceError::Db(_) | WorkspaceError::Unavailable(_) | WorkspaceError::Forbidden(_) => {
            e.into()
        }
        other => {
            let message = other.to_string();
            let status = if message.contains("not found") {
                StatusCode::NOT_FOUND
            } else if message.contains("being archived") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            ApiError::new(status, message)
        }
    }
}

/// A 400 with the service's message.
fn bad_request(e: WorkspaceError) -> ApiError {
    match e {
        WorkspaceError::Db(_) | WorkspaceError::Unavailable(_) | WorkspaceError::Forbidden(_) => {
            e.into()
        }
        other => ApiError::bad_request(other.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Repos
// ---------------------------------------------------------------------------

/// `/api/sidecar/api/repos`.
pub fn repos_router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_repos).post(create_repo))
        .route(
            "/{id}",
            get(get_repo).patch(update_repo).delete(delete_repo),
        )
        .route("/builtin-decision-checks", get(built_in_decision_checks))
        .route("/env-template/check", post(check_env_template))
        .route("/{id}/branches", get(list_repo_branches))
        .route("/{id}/signed-approval", put(set_signed_approval))
}

async fn list_repos(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(json!(service::list_repos(db(&state)?).await?)))
}

/// The decision checks Yarvis ships, for the repo forms to offer.
async fn built_in_decision_checks() -> Json<&'static [BuiltInCheck]> {
    Json(BUILT_IN_CHECKS)
}

fn non_empty(value: Option<String>, field: &str) -> ApiResult<Option<String>> {
    match value {
        Some(v) if v.is_empty() => Err(ApiError::bad_request(format!("{field} must not be empty"))),
        other => Ok(other),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateRepoBody {
    clone_url: String,
    name: Option<String>,
    setup_script: Option<String>,
    run_script: Option<String>,
    pull_issues: Option<bool>,
    tracker: Option<RepoTracker>,
    playbooks: Option<PlaybookInput>,
    verification_checks: Option<Vec<String>>,
    decision_checks: Option<Vec<DecisionCheck>>,
    /// `KEY=op://vault/item/field` and `KEY=value` lines; null clears it.
    #[serde(default)]
    env_template: Patch<String>,
    /// Where the filled file goes; null is `.env`.
    #[serde(default)]
    env_path: Patch<String>,
    /// Null keeps a filled file until archive.
    #[serde(default)]
    env_ttl_minutes: Patch<i32>,
}

/// Checks a repo's env settings before they can be stored.
fn validated_env_settings(
    template: Patch<String>,
    path: Patch<String>,
    ttl_minutes: Patch<i32>,
) -> ApiResult<service::EnvSettings> {
    if let Patch::Value(text) = &template {
        EnvTemplate::parse(text).map_err(ApiError::bad_request)?;
    }
    if let Patch::Value(path) = &path {
        check_env_path(path).map_err(ApiError::bad_request)?;
    }
    if let Patch::Value(minutes) = &ttl_minutes {
        check_ttl(*minutes).map_err(ApiError::bad_request)?;
    }
    Ok(service::EnvSettings {
        template: template.into_option(),
        path: path.into_option(),
        ttl_minutes: ttl_minutes.into_option(),
    })
}

#[derive(Deserialize)]
struct CheckEnvTemplateBody {
    template: String,
}

/// Warnings to show beside a template while it is edited. Nothing is stored,
/// and a warning never stops a save.
async fn check_env_template(body: Bytes) -> ApiResult<Json<Value>> {
    let body: CheckEnvTemplateBody = json_body(&body)?;
    Ok(Json(
        json!({ "warnings": env_template::warnings(&body.template) }),
    ))
}

fn validated_tracker(tracker: Option<RepoTracker>) -> ApiResult<Option<RepoTracker>> {
    tracker
        .map(|t| t.validated().map_err(ApiError::bad_request))
        .transpose()
}

fn validated_playbooks(playbooks: Option<PlaybookInput>) -> ApiResult<Option<Value>> {
    playbooks
        .map(|p| {
            p.validate().map_err(ApiError::bad_request)?;
            Ok(normalize_playbooks(&p))
        })
        .transpose()
}

fn validated_decision_checks(
    checks: Option<Vec<DecisionCheck>>,
) -> ApiResult<Option<Vec<DecisionCheck>>> {
    checks
        .map(|c| normalize_decision_checks(c).map_err(ApiError::bad_request))
        .transpose()
}

async fn create_repo(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let body: CreateRepoBody = json_body(&body)?;
    if body.clone_url.is_empty() {
        return Err(ApiError::bad_request("cloneUrl must not be empty"));
    }
    let input = CreateRepoInput {
        clone_url: body.clone_url,
        name: non_empty(body.name, "name")?,
        setup_script: body.setup_script,
        run_script: body.run_script,
        pull_issues: body.pull_issues,
        tracker: validated_tracker(body.tracker)?,
        playbooks: validated_playbooks(body.playbooks)?,
        verification_checks: body
            .verification_checks
            .map(verification_checks)
            .transpose()?,
        decision_checks: validated_decision_checks(body.decision_checks)?.unwrap_or_default(),
        env: validated_env_settings(body.env_template, body.env_path, body.env_ttl_minutes)?,
    };
    let repo = service::create_repo(db(&state)?, state.workspaces.root(), input)
        .await
        .map_err(bad_request)?;
    Ok((StatusCode::CREATED, Json(repo)).into_response())
}

async fn get_repo(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let Some(id) = parse_uuid(&id) else {
        return Err(ApiError::not_found());
    };
    match service::get_repo(db(&state)?, id).await? {
        Some(repo) => Ok(Json(repo).into_response()),
        None => Err(ApiError::not_found()),
    }
}

/// Remote branch names, for offering an existing branch when creating a
/// workspace. Ensures the clone exists and fetches first, so it can be slow.
async fn list_repo_branches(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<String>>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    if service::get_repo(db(&state)?, id).await?.is_none() {
        return Err(ApiError::not_found());
    }
    // A clone or fetch failure (offline, auth) is a 400, not a missing repo.
    Ok(Json(
        service::list_repo_branches(&state, id)
            .await
            .map_err(bad_request)?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateRepoBody {
    name: Option<String>,
    clone_url: Option<String>,
    #[serde(default)]
    setup_script: Patch<String>,
    #[serde(default)]
    run_script: Patch<String>,
    pull_issues: Option<bool>,
    /// Null clears the setting; leaving it out keeps it.
    #[serde(default)]
    tracker: Patch<RepoTracker>,
    /// Replaces every prompt; one left out or empty is cleared.
    playbooks: Option<PlaybookInput>,
    /// Null goes back to the app's defaults; leaving it out keeps it.
    #[serde(default)]
    verification_checks: Patch<Vec<String>>,
    /// Replaces every decision check.
    decision_checks: Option<Vec<DecisionCheck>>,
    /// `user` or `app`: how factory builds on this repo reach GitHub.
    github_identity: Option<GithubIdentity>,
    /// The least builder isolation factory runs on this repo get. Null
    /// clears the floor; leaving it out keeps it.
    #[serde(default)]
    min_builder_isolation: Patch<BuilderIsolation>,
    /// Whether the repo builds and tests on Linux.
    container_builds: Option<bool>,
    /// Files and folders whose changes a person always looks at.
    protected_paths: Option<Vec<String>>,
    /// `KEY=op://vault/item/field` and `KEY=value` lines; null clears it.
    #[serde(default)]
    env_template: Patch<String>,
    /// Where the filled file goes; null is `.env`.
    #[serde(default)]
    env_path: Patch<String>,
    /// Null keeps a filled file until archive.
    #[serde(default)]
    env_ttl_minutes: Patch<i32>,
    /// Leaving it out keeps it. Changing it needs a fresh sign-in.
    require_signed_approval: Option<bool>,
}

async fn update_repo(
    State(state): State<AppState>,
    fresh: Result<Fresh<Admin>, ApiError>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    let body: UpdateRepoBody = json_body(&body)?;
    let tracker = match body.tracker {
        Patch::Value(t) => Some(Some(t.validated().map_err(ApiError::bad_request)?)),
        other => other.into_option(),
    };
    let verification_checks = match body.verification_checks {
        Patch::Value(v) => Some(Some(verification_checks(v)?)),
        other => other.into_option(),
    };
    let patch = UpdateRepoInput {
        name: non_empty(body.name, "name")?,
        clone_url: non_empty(body.clone_url, "cloneUrl")?,
        setup_script: body.setup_script.into_option(),
        run_script: body.run_script.into_option(),
        pull_issues: body.pull_issues,
        tracker,
        playbooks: validated_playbooks(body.playbooks)?,
        verification_checks,
        decision_checks: validated_decision_checks(body.decision_checks)?,
        github_identity: body.github_identity,
        min_builder_isolation: body.min_builder_isolation.into_option(),
        container_builds: body.container_builds,
        protected_paths: body
            .protected_paths
            .map(|paths| service::normalize_protected_paths(&paths))
            .transpose()
            .map_err(ApiError::bad_request)?,
        env: validated_env_settings(body.env_template, body.env_path, body.env_ttl_minutes)?,
        require_signed_approval: body.require_signed_approval,
    };
    let Some(id) = parse_uuid(&id) else {
        return Err(ApiError::not_found());
    };
    let updated = match service::update_repo(db(&state)?, id, patch, fresh.is_ok()).await {
        // The sign-in check's own error says why, such as the database being down.
        Err(e @ WorkspaceError::NeedsFreshSignIn) => {
            return Err(fresh.err().unwrap_or_else(|| e.into()));
        }
        other => other
            .map_err(bad_request)?
            .ok_or_else(ApiError::not_found)?,
    };
    if let (Some(changed), Ok(Fresh { device, .. })) = (&updated.signing_changed_repo, &fresh) {
        let required = updated.repo.require_signed_approval;
        // An error here would tell the client a finished save had failed.
        if let Err(e) = record_signing_change(&state, device, changed, required).await {
            tracing::error!("[repos] couldn't record the signed approval change on {changed}: {e}");
        }
    }
    Ok(Json(updated.repo).into_response())
}

/// Tells every device that a repo's signed-approval requirement was set.
async fn record_signing_change(
    state: &AppState,
    device: &DeviceContext,
    repo: &str,
    required: bool,
) -> Result<(), StoreError> {
    state
        .events
        .append(
            Some(&device.device_id),
            "repo.signed_approval_changed",
            json!({ "repo": repo, "required": required }),
        )
        .await?;
    Ok(())
}

#[derive(Deserialize)]
struct SignedApprovalBody {
    required: bool,
}

/// Turns the signed-approval requirement on or off, which `PATCH` can also do
/// along with other fields. Both need a fresh sign-in: a stolen admin token
/// that could turn the requirement off would get around it.
async fn set_signed_approval(
    State(state): State<AppState>,
    Fresh { device, .. }: Fresh<Admin>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<service::Repo>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    let SignedApprovalBody { required } = json_body(&body)?;
    let patch = UpdateRepoInput {
        require_signed_approval: Some(required),
        ..Default::default()
    };
    let repo = service::update_repo(db(&state)?, id, patch, true)
        .await
        .map_err(bad_request)?
        .ok_or_else(ApiError::not_found)?
        .repo;
    let name = format!("{}/{}", repo.owner, repo.repo);
    record_signing_change(&state, &device, &name, required).await?;
    Ok(Json(repo))
}

async fn delete_repo(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let Some(id) = parse_uuid(&id) else {
        return Err(ApiError::not_found());
    };
    match service::delete_repo(db(&state)?, id).await {
        Ok(true) => Ok(Json(json!({"ok": true})).into_response()),
        Ok(false) => Err(ApiError::not_found()),
        Err(WorkspaceError::Invalid(why)) => Err(ApiError::conflict(why)),
        // The foreign key refuses a repo a workspace still uses. Its ON DELETE
        // RESTRICT is 23001 on Postgres 18 and 23503 before.
        Err(WorkspaceError::Db(e))
            if e.as_database_error()
                .is_some_and(|d| matches!(d.code().as_deref(), Some("23503" | "23001"))) =>
        {
            Err(ApiError::conflict("repo is in use by a workspace").with_detail(e.to_string()))
        }
        Err(e) => Err(e.into()),
    }
}

// ---------------------------------------------------------------------------
// Workspaces
// ---------------------------------------------------------------------------

/// `/api/sidecar/api/workspaces`. The review-comment routes are added with
/// the module they call.
pub fn router() -> Router<AppState> {
    Router::new()
        .merge(views::router())
        .route("/", get(list_workspaces).post(create_workspace))
        .route("/for-pr", get(workspace_for_pr))
        .merge(super::disk::router())
        .route("/agent-activity", get(agent_activity))
        .route("/live-sessions", get(live_sessions))
        .route("/{id}", get(get_workspace).patch(rename_workspace))
        .route("/{id}/teammates", get(teammates))
        .route("/{id}/provision", post(provision))
        .route("/{id}/ignore-error", post(ignore_error))
        .route("/{id}/repos/{wr_id}/sync", get(repo_sync))
        .route("/{id}/repos/{wr_id}/pull", post(repo_pull))
        .route("/{id}/repos/{wr_id}/merge-base", post(repo_merge_base))
        .route("/{id}/repos/{wr_id}/push", post(repo_push))
        .route("/{id}/repos/{wr_id}/env", post(fill_env).delete(remove_env))
        .route("/{id}/tasks", post(link_task))
        .route("/{id}/tasks/{task_id}", delete(unlink_task))
        .route("/{id}/issues", post(link_issue).delete(unlink_issue))
        .route("/{id}/archive", post(archive))
        .merge(super::session_routes::router())
        .merge(super::ticket_draft::router())
        .merge(super::review_comments::router())
}

async fn list_workspaces(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    // `badges=1` says the list's PR badges are on screen, so the poller keeps them current.
    if query.get("badges") == Some("1") {
        super::poller::mark_workspace_list_viewed();
    }
    let rows = service::list_workspaces(&state, true)
        .await
        .map_err(ApiError::from)?;
    Ok(Json(json!(rows)))
}

/// Which workspaces' agents are working or waiting on the user, keyed by
/// workspace id. Polled every few seconds, so it stays free of PR and repo
/// reads.
async fn agent_activity(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let activity = super::agent_activity::workspaces_agent_activity(&state, db(&state)?).await?;
    Ok(Json(json!(activity)))
}

/// Every live Claude Code session in the active workspaces, or in the one
/// `workspaceId` names, with what each is doing.
async fn live_sessions(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<super::live_sessions::LiveSession>>> {
    let workspace_id = query
        .get("workspaceId")
        .map(|raw| {
            parse_uuid(raw).ok_or_else(|| ApiError::bad_request("workspaceId must be a uuid"))
        })
        .transpose()?;
    let sessions =
        super::live_sessions::list_live_sessions(&state, db(&state)?, workspace_id).await?;
    Ok(Json(sessions))
}

/// The workspace's agent team teammates that run in tmux panes.
async fn teammates(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<super::teammates::Teammates>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    Ok(Json(
        super::teammates::list_teammates(&state, db(&state)?, id).await?,
    ))
}

/// The active workspace (if any) a PR was raised from, so the PR view can link
/// back to it. `null` when there's no match. `provider` picks which identity
/// fields are required (GitHub owner/repo, Azure org/project/repo).
async fn workspace_for_pr(
    State(state): State<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let number = query
        .get("number")
        .and_then(|n| n.trim().parse::<i64>().ok())
        .ok_or_else(|| ApiError::bad_request("number is required"))?;
    let present = |key| query.get(key).filter(|v| !v.is_empty()).map(str::to_string);
    let locator = if query.get("provider") == Some("azure") {
        match (present("org"), present("project"), present("repo")) {
            (Some(org), Some(project), Some(repo)) => PrLocator::Azure {
                org,
                project,
                repo,
                number,
            },
            _ => {
                return Err(ApiError::bad_request("org, project, and repo are required"));
            }
        }
    } else {
        match (present("owner"), present("repo")) {
            (Some(owner), Some(repo)) => PrLocator::Github {
                owner,
                repo,
                number,
            },
            _ => return Err(ApiError::bad_request("owner and repo are required")),
        }
    };
    Ok(Json(json!(
        service::find_workspace_for_pr(db(&state)?, &locator).await?
    )))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateWorkspaceBody {
    name: String,
    /// Empty is a scratch workspace: just a folder to run Claude in.
    #[serde(default)]
    repo_ids: Vec<String>,
    /// Repo id to an existing branch to check out instead of a fresh one.
    #[serde(default)]
    existing_branches: HashMap<String, String>,
    task_id: Option<String>,
    /// Whether a linked task starts the session working on it. The brief is
    /// composed here rather than sent, so a client can't put arbitrary text in
    /// front of an auto-approved session.
    #[serde(default)]
    start_work: bool,
    /// Id of the agent harness the workspace's session runs; `None` is the
    /// user's default. Kept on the row only while a kick-off is owed, since
    /// that is the one launch the server makes itself.
    #[serde(default)]
    harness: Option<String>,
}

async fn create_workspace(State(state): State<AppState>, body: Bytes) -> ApiResult<Response> {
    let body: CreateWorkspaceBody = json_body(&body)?;
    if body.name.is_empty() {
        return Err(ApiError::bad_request("name must not be empty"));
    }
    let uuid = |raw: &str| parse_uuid(raw).ok_or_else(|| bad_id("repo id"));
    let repo_ids = body
        .repo_ids
        .iter()
        .map(|id| uuid(id))
        .collect::<ApiResult<Vec<_>>>()?;
    let existing_branches = body
        .existing_branches
        .iter()
        .map(|(id, branch)| Ok((uuid(id)?, branch.clone())))
        .collect::<ApiResult<HashMap<_, _>>>()?;
    let task_id = body
        .task_id
        .as_deref()
        .map(|id| parse_uuid(id).ok_or_else(|| bad_id("task id")))
        .transpose()?;
    // Refused before the workspace is built, so a harness removed since the
    // client listed it fails here with a clear error instead of falling back
    // to the default at kick-off or at a later session start. A malformed id
    // is refused on its shape first — the way the assistant's tool schema
    // does — so the name echoed back is always a bounded, format-valid one,
    // never the raw body.
    if body
        .harness
        .as_deref()
        .is_some_and(|h| !is_valid_harness_id(h))
    {
        return Err(ApiError::bad_request("harness id has an invalid format"));
    }
    if let Some(harness) = body
        .harness
        .as_deref()
        .filter(|h| !harness_user_launchable(&state, h))
    {
        return Err(ApiError::bad_request(format!(
            "no agent harness named \"{harness}\""
        )));
    }
    let brief = resolve_workspace_brief(
        db(&state)?,
        ResolveBriefInput {
            workspace_name: &body.name,
            task_id,
            brief: None,
            start_work: body.start_work,
        },
    )
    .await?
    .map_err(ApiError::bad_request)?;
    let workspace = service::create_workspace(
        &state,
        CreateWorkspaceInput {
            name: body.name,
            repo_ids,
            existing_branches,
            task_id,
            brief,
            harness: body.harness,
            denied_tools: Vec::new(),
            factory_app_builder: false,
            factory_builder_isolation: None,
            // Only the factory engine makes a container build's workspace.
            code_in_container: false,
            shaping: false,
        },
    )
    .await
    .map_err(bad_request)?;
    Ok((StatusCode::CREATED, Json(without_pending_brief(&workspace))).into_response())
}

async fn get_workspace(
    State(state): State<AppState>,
    Path(id): Path<String>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    let detail = service::get_workspace(db(&state)?, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    // `viewing=1` says the user has this workspace open, so the poller keeps its PR current.
    if query.get("viewing") == Some("1") {
        super::poller::mark_workspace_viewed(&detail.id.to_string());
    }
    // `pendingBrief` stays on the server: it is how provisioning remembers a
    // kick-off it still owes a session.
    Ok(Json(without_pending_brief(&detail)))
}

#[derive(Deserialize)]
struct RenameBody {
    name: String,
}

async fn rename_workspace(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let id = uuid_param(&id, "workspace id")?;
    let body: RenameBody = json_body(&body)?;
    let name = body.name.trim();
    // One line: the name heads the AGENTS.md the agent reads, where a line
    // break would start a section of its own.
    if name.is_empty() || name.chars().count() > 200 {
        return Err(ApiError::bad_request(
            "name must be between 1 and 200 characters",
        ));
    }
    if has_control_characters(name) {
        return Err(ApiError::bad_request("name must be a single line"));
    }
    let workspace = service::rename_workspace(db(&state)?, id, name)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(without_pending_brief(&workspace)))
}

/// Drives provisioning and streams its progress as SSE: the setup script's
/// output as `log` events, ending with `done` or `error`. Re-driving a
/// workspace already being provisioned follows the run in flight, so reopening
/// a workspace mid-provision picks the log back up. Closing the stream stops
/// following; the run goes on.
async fn provision(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    let events = service::provision_workspace(&state, id, ProvisionOptions::default());
    let stream = futures_util::stream::unfold(events, |mut events| async move {
        let event = events.recv().await?;
        let frame = Event::default().data(serde_json::to_string(&event).unwrap_or_default());
        Some((Ok(frame), events))
    });
    Ok(Sse::new(stream))
}

/// Accepts a failed provision: the workspace goes back to `active` so it can
/// be worked in, while the repos that failed keep their status and setup logs.
async fn ignore_error(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = parse_uuid(&id).ok_or_else(ApiError::not_found)?;
    // A run in flight is "come back in a moment" (409), not a bad request.
    let detail = service::ignore_workspace_error(&state, id)
        .await
        .map_err(|e| match e {
            WorkspaceError::Busy(_) => ApiError::from(e),
            other => bad_request(other),
        })?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(without_pending_brief(&detail)))
}

/// Push/pull divergence for a workspace repo's branch (the header status strip).
async fn repo_sync(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let wr_id = parse_uuid(&wr_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace repo not found"))?;
    let sync = service::workspace_repo_sync(&state, wr_id)
        .await
        .map_err(error_status)?;
    Ok(Json(json!(sync)))
}

/// A workspace's and one of its repos' ids from the path. The action routes
/// map their errors by kind rather than through [`error_status`], whose match
/// on the message would turn git's own "not found" into a 404.
fn workspace_repo_ids(id: &str, wr_id: &str) -> ApiResult<(Uuid, Uuid)> {
    let id = parse_uuid(id).ok_or_else(ApiError::not_found)?;
    let wr_id = parse_uuid(wr_id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace repo not found"))?;
    Ok((id, wr_id))
}

/// Fast-forwards a workspace repo's branch to its remote branch.
async fn repo_pull(
    State(state): State<AppState>,
    Path((id, wr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (id, wr_id) = workspace_repo_ids(&id, &wr_id)?;
    let result = service::pull_workspace_repo(&state, id, wr_id).await?;
    Ok(Json(json!(result)))
}

/// Merges the base branch into a workspace repo's branch, without pushing.
async fn repo_merge_base(
    State(state): State<AppState>,
    Path((id, wr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (id, wr_id) = workspace_repo_ids(&id, &wr_id)?;
    let result = service::merge_base_into_workspace_repo(&state, id, wr_id).await?;
    Ok(Json(json!(result)))
}

/// Pushes a workspace repo's branch.
async fn repo_push(
    State(state): State<AppState>,
    Path((id, wr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (id, wr_id) = workspace_repo_ids(&id, &wr_id)?;
    let result = service::push_workspace_repo(&state, id, wr_id).await?;
    Ok(Json(json!(result)))
}

/// Fills the repo's env template from 1Password into its worktree. Answers
/// with where the file is and when it goes, never what is in it.
async fn fill_env(
    State(state): State<AppState>,
    Path((id, wr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (id, wr_id) = workspace_repo_ids(&id, &wr_id)?;
    // Spawned, so a client that hangs up can't stop it between the row and the file.
    let filled = tokio::spawn(async move { fill_env_file(&state, id, wr_id).await })
        .await
        .map_err(|e| ApiError::internal(e.to_string()))??;
    Ok(Json(json!(filled)))
}

async fn remove_env(
    State(state): State<AppState>,
    Path((id, wr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (id, wr_id) = workspace_repo_ids(&id, &wr_id)?;
    remove_env_file(&state, id, wr_id).await?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkTaskBody {
    task_id: String,
}

async fn link_task(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let body: LinkTaskBody = json_body(&body)?;
    let task_id = uuid_param(&body.task_id, "task id")?;
    let id = uuid_param(&id, "workspace id")?;
    // A workspace id with no row is the foreign key's refusal, a 400 as before.
    let linked = service::link_task(db(&state)?, id, task_id)
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if !linked {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "task not found"));
    }
    Ok(Json(json!({"ok": true})))
}

async fn unlink_task(
    State(state): State<AppState>,
    Path((id, task_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let task_id = uuid_param(&task_id, "task id")?;
    let id = uuid_param(&id, "workspace id")?;
    if !service::unlink_task(db(&state)?, id, task_id).await? {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "task not found"));
    }
    Ok(Json(json!({"ok": true})))
}

/// The source-agnostic triple identifying an issue across providers.
fn issue_ref(
    provider: Option<&str>,
    source_key: Option<&str>,
    external_id: Option<&str>,
) -> ApiResult<(String, String, String)> {
    let provider = provider
        .filter(|p| matches!(*p, "github" | "jira" | "azure"))
        .ok_or_else(|| ApiError::bad_request("provider must be github, jira or azure"))?;
    let bounded = |value: Option<&str>, field: &str| {
        value
            .filter(|v| !v.is_empty() && v.chars().count() <= 256)
            .map(str::to_string)
            .ok_or_else(|| ApiError::bad_request(format!("{field} must be 1 to 256 characters")))
    };
    Ok((
        provider.to_string(),
        bounded(source_key, "sourceKey")?,
        bounded(external_id, "externalId")?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkIssueBody {
    provider: Option<String>,
    source_key: Option<String>,
    external_id: Option<String>,
    title: Option<String>,
    url: Option<String>,
}

async fn link_issue(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let body: LinkIssueBody = json_body(&body)?;
    let (provider, source_key, external_id) = issue_ref(
        body.provider.as_deref(),
        body.source_key.as_deref(),
        body.external_id.as_deref(),
    )?;
    if body
        .title
        .as_ref()
        .is_some_and(|t| t.chars().count() > 1024)
    {
        return Err(ApiError::bad_request(
            "title must be at most 1024 characters",
        ));
    }
    // The url is later rendered as an anchor href, so only http(s) gets in.
    if body
        .url
        .as_ref()
        .is_some_and(|u| u.chars().count() > 2048 || !is_web_link(u))
    {
        return Err(ApiError::bad_request("url must be http(s)"));
    }
    let id = parse_uuid(&id)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
    let link = service::link_issue(
        db(&state)?,
        id,
        LinkIssueInput {
            provider,
            source_key,
            external_id,
            title: body.title,
            url: body.url,
        },
    )
    .await
    .map_err(|e| ApiError::bad_request(e.to_string()))?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace not found"))?;
    Ok(Json(json!(link)))
}

/// `sourceKey` ("owner/repo") carries a slash, so the issue is named by query
/// parameters rather than path segments.
async fn unlink_issue(
    State(state): State<AppState>,
    Path(id): Path<String>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let (provider, source_key, external_id) = issue_ref(
        query.get("provider"),
        query.get("sourceKey"),
        query.get("externalId"),
    )?;
    let not_found = || ApiError::new(StatusCode::NOT_FOUND, "issue link not found");
    let id = parse_uuid(&id).ok_or_else(not_found)?;
    if !service::unlink_issue(db(&state)?, id, &provider, &source_key, &external_id).await? {
        return Err(not_found());
    }
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ArchiveBody {
    summary: Option<String>,
    merged_pr_url: Option<String>,
    force: Option<bool>,
    close_issue_ids: Option<Vec<String>>,
}

/// Starts the archive and answers 202 once the workspace reads `archiving`;
/// the teardown goes on in the background. Clients poll `GET /:id`.
async fn archive(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    // A body that isn't JSON is read as no options.
    let body: ArchiveBody = if body.is_empty() {
        ArchiveBody::default()
    } else {
        match serde_json::from_slice::<Option<ArchiveBody>>(&body) {
            Ok(parsed) => parsed.unwrap_or_default(),
            Err(e) if e.is_syntax() || e.is_eof() => ArchiveBody::default(),
            Err(e) => return Err(ApiError::bad_request(e.to_string())),
        }
    };
    let close_issue_ids = body.close_issue_ids.unwrap_or_default();
    if close_issue_ids.len() > 100 {
        return Err(ApiError::bad_request("closeIssueIds takes at most 100 ids"));
    }
    let close_issue_ids = close_issue_ids
        .iter()
        .map(|id| parse_uuid(id).ok_or_else(|| bad_id("issue id")))
        .collect::<ApiResult<Vec<_>>>()?;
    let id = parse_uuid(&id).ok_or_else(|| ApiError::bad_request("workspace not found"))?;
    let result = service::start_archive_workspace(
        &state,
        id,
        ArchiveWorkspaceInput {
            summary: body.summary,
            merged_pr_url: body.merged_pr_url,
            force: body.force.unwrap_or(false),
            close_issue_ids,
        },
    )
    .await
    .map_err(bad_request)?;
    Ok((StatusCode::ACCEPTED, Json(result)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repo_can_pick_every_check_but_the_second_opinion() {
        use crate::features::review_workspaces::verification::{REPORT_SECTIONS, ReportSection};
        let every: Vec<String> = REPORT_SECTIONS
            .into_iter()
            .filter(|s| *s != ReportSection::SecondOpinion)
            .map(|s| s.as_str().to_string())
            .collect();
        assert_eq!(verification_checks(every.clone()).unwrap(), every);
    }

    #[test]
    fn verification_checks_keep_report_order_and_drop_repeats() {
        let picked = vec!["tests".into(), "summary".into(), "tests".into()];
        assert_eq!(
            verification_checks(picked).unwrap(),
            vec!["summary".to_string(), "tests".to_string()]
        );
    }

    #[test]
    fn verification_checks_refuse_an_unknown_or_empty_pick() {
        assert!(verification_checks(vec![]).is_err());
        assert!(verification_checks(vec!["nope".into()]).is_err());
    }

    #[test]
    fn control_characters_are_caught() {
        assert!(has_control_characters("a\nb"));
        assert!(has_control_characters("a\u{7f}"));
        assert!(!has_control_characters("plain name"));
    }
}
