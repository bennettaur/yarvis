//! Review workspaces: PRs checked out locally for review, and the git reads
//! the review UI makes against them. PR metadata (description, reviewers,
//! checks, threads) stays on the provider routes; this is only what needs the
//! checkout.

use std::convert::Infallible;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, State as AxumState};
use axum::http::StatusCode;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::checklist::verification_checklist;
use super::claude_session::{StartOptions, start_review_claude_session};
use super::definitions::is_valid_symbol;
use super::drafts::{
    CommentError, DraftAction, MAX_DRAFT_BODY_CHARS, PostDraftsRequest, ShownDraft,
    answer_review_draft, draft_poster, list_review_drafts, post_accepted_drafts,
    sync_verification_drafts,
};
use super::git::assert_safe_repo_path;
use super::kickoff::{KickoffDeps, judged_runs, second_opinion_in_background};
use super::report_comment::{
    CommentPart, PostReportComment, ReportCommentPreview, post_report_comment,
    preview_report_comment,
};
use super::review_marks::{mark_review_pr_here, review_last_review};
use super::service::{
    ReviewWorkspaceError, SetupAnswer, SymbolRequest, SymbolSearchKind, add_review_pr,
    answer_review_setup, archive_review_workspace, create_review_workspace, get_review_pr,
    get_review_workspace, list_review_workspaces, refresh_review_pr, remove_review_pr,
    rename_review_workspace, resume_if_stalled, review_changed_files, review_deps, review_diff,
    review_file, review_setup_info, review_symbol_search, review_tree, touch_review_workspace,
};
use super::verification::run::{StartVerificationOptions, start_verification};
use super::verification::{REPORT_SECTIONS, ReportSection};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::pr::models::RunChoice;
use crate::features::pr::tickets::MAX_NAMED_TICKETS;
use crate::features::pr::types::PrRef;
use crate::features::workspaces::files::has_control_characters;
use crate::features::workspaces::harnesses::is_valid_harness_id;
use crate::features::workspaces::service::is_safe_path_segment;
use crate::features::{QueryPairs, json_body, parse_uuid};

/// The most PRs a workspace can be created with.
const MAX_CREATE_REFS: usize = 20;
/// The longest workspace name.
const MAX_NAME_CHARS: usize = 200;
/// A frame sent to keep an idle progress stream open.
const HEARTBEAT: Duration = Duration::from_secs(15);

/// `/api/sidecar/api/review-workspaces`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/", get(list_route).post(create_route))
        .route("/{id}", get(get_route).patch(rename_route))
        .route("/{id}/open", post(open_route))
        .route("/{id}/archive", post(archive_route))
        .route("/{id}/claude-session", post(claude_session_route))
        .route("/{id}/prs", post(add_pr_route))
        .route("/{id}/prs/{pr_id}", axum::routing::delete(remove_pr_route))
        .route("/{id}/prs/{pr_id}/refresh", post(refresh_route))
        .route("/{id}/prs/{pr_id}/progress", get(progress_route))
        .route("/{id}/prs/{pr_id}/changed-files", get(changed_files_route))
        .route("/{id}/prs/{pr_id}/tree", get(tree_route))
        .route("/{id}/prs/{pr_id}/file", get(file_route))
        .route("/{id}/prs/{pr_id}/diff", get(diff_route))
        .route("/{id}/prs/{pr_id}/definitions", get(definitions_route))
        .route("/{id}/prs/{pr_id}/references", get(references_route))
        .route(
            "/{id}/prs/{pr_id}/setup",
            get(setup_info_route).post(answer_setup_route),
        )
        .route(
            "/{id}/prs/{pr_id}/verification",
            get(verification_checklist_route).post(start_verification_route),
        )
        .route("/{id}/prs/{pr_id}/last-review", get(last_review_route))
        .route("/{id}/prs/{pr_id}/review-mark", post(review_mark_route))
        .route(
            "/{id}/prs/{pr_id}/report-comment",
            get(report_comment_route).post(post_report_comment_route),
        )
        .route("/{id}/prs/{pr_id}/drafts", get(drafts_route))
        .route("/{id}/prs/{pr_id}/drafts/post", post(post_drafts_route))
        .route(
            "/{id}/prs/{pr_id}/drafts/{draft_id}",
            patch(answer_draft_route),
        )
        .merge(super::since_reads::router())
        .merge(super::feedback::router())
        .merge(super::rereview::run::router())
        .merge(super::claim_proof::router())
        .merge(super::mutation_routes::router())
        .merge(super::evidence_routes::router())
        .merge(super::decision_checks::router())
        .merge(super::verification::prevention::session::router())
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// One identity segment of a PR ref. Each one becomes a folder name under the
/// review clone root and a component of `refKey` (split on `/`), so anything
/// that could climb a directory or add a segment is refused here.
pub fn is_valid_ref_segment(s: &str) -> bool {
    (1..=200).contains(&s.chars().count())
        && is_safe_path_segment(s)
        && !has_control_characters(s)
        && !s.contains(':')
        && s.trim() == s
}

/// A GitHub owner or repo: a ref segment of the characters GitHub allows.
pub fn is_valid_github_name(s: &str) -> bool {
    is_valid_ref_segment(s)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

/// A PR number or Azure PR id: a positive whole number.
pub fn is_valid_pr_number(n: i64) -> bool {
    n > 0
}

/// A PR ref from a request body, with every segment checked.
pub fn parse_pr_ref(value: &Value) -> Result<PrRef, ApiError> {
    let invalid = || ApiError::bad_request("invalid pull request ref");
    let pr_ref: PrRef = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    let ok = match &pr_ref {
        PrRef::Github {
            owner,
            repo,
            number,
        } => {
            is_valid_github_name(owner) && is_valid_github_name(repo) && is_valid_pr_number(*number)
        }
        PrRef::Azure {
            org,
            project,
            repo,
            pr_id,
        } => {
            is_valid_ref_segment(org)
                && is_valid_ref_segment(project)
                && is_valid_ref_segment(repo)
                && is_valid_pr_number(*pr_id)
        }
    };
    ok.then_some(pr_ref).ok_or_else(invalid)
}

/// A workspace name, trimmed: 1 to 200 characters.
fn parse_name(value: Option<&Value>) -> Result<String, ApiError> {
    let name = value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|n| (1..=MAX_NAME_CHARS).contains(&n.chars().count()))
        .ok_or_else(|| ApiError::bad_request("name must be 1 to 200 characters"))?;
    Ok(name.to_string())
}

/// A body that is missing or not JSON reads as `null`.
fn body_value(body: &Bytes) -> Value {
    serde_json::from_slice(body).unwrap_or(Value::Null)
}

fn workspace_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request("invalid review workspace id"))
}

/// Both ids of a PR path, checked as uuids so a malformed one is a 400 rather
/// than a Postgres cast error.
fn pr_ids(raw_ws: &str, raw_pr: &str) -> ApiResult<(Uuid, Uuid)> {
    let ws = workspace_id(raw_ws)?;
    let pr = parse_uuid(raw_pr).ok_or_else(|| ApiError::bad_request("invalid pull request id"))?;
    Ok((ws, pr))
}

fn fail(e: ReviewWorkspaceError) -> ApiError {
    if e.status().is_none() {
        tracing::error!("[review-workspaces] {e}");
    }
    e.into()
}

type RwResult<T> = Result<T, ApiError>;

// ---------------------------------------------------------------------------
// Workspaces
// ---------------------------------------------------------------------------

async fn list_route(
    AxumState(state): AxumState<AppState>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let include_archived = query.get("archived") == Some("true");
    let list = list_review_workspaces(state.db.pool()?, include_archived).await?;
    Ok(Json(json!(list)))
}

async fn create_route(AxumState(state): AxumState<AppState>, body: Bytes) -> RwResult<Response> {
    let body = body_value(&body);
    let name = parse_name(body.get("name"))?;
    let refs = match body.get("refs") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) if items.len() <= MAX_CREATE_REFS => items
            .iter()
            .map(parse_pr_ref)
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => {
            return Err(ApiError::bad_request(
                "refs must be at most 20 pull requests",
            ));
        }
    };
    let deps = review_deps(&state);
    let ws = create_review_workspace(&state, &name, &refs, None, &deps)
        .await
        .map_err(fail)?;
    Ok((StatusCode::CREATED, Json(json!(ws))).into_response())
}

async fn get_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = workspace_id(&id)?;
    let ws = get_review_workspace(state.db.pool()?, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(json!(ws)))
}

async fn rename_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let id = workspace_id(&id)?;
    let name = parse_name(body_value(&body).get("name"))?;
    let ws = rename_review_workspace(state.db.pool()?, id, &name)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(json!(ws)))
}

async fn open_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = workspace_id(&id)?;
    let ws = touch_review_workspace(state.db.pool()?, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(json!(ws)))
}

/// Answers once the workspace reads `archiving`; worktrees are removed in the
/// background and the workspace reads `archived` when that is done.
async fn archive_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
) -> RwResult<Response> {
    let id = workspace_id(&id)?;
    let deps = review_deps(&state);
    let ws = archive_review_workspace(&state, id, &deps)
        .await
        .map_err(fail)?;
    Ok((StatusCode::ACCEPTED, Json(json!(ws))).into_response())
}

/// Starts Claude Code over the workspace's checked-out PRs for the user to ask
/// questions in, or leaves the session already running. A body may save
/// whether sessions load the repos' own config; the answer says which
/// applies.
async fn claude_session_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> RwResult<Json<Value>> {
    let id = workspace_id(&id)?;
    let load_repo_config = match body_value(&body) {
        Value::Null => None,
        Value::Object(fields) => match fields.get("loadRepoConfig") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => return Err(ApiError::bad_request("loadRepoConfig must be a boolean")),
        },
        _ => return Err(ApiError::bad_request("expected an object")),
    };
    let started = start_review_claude_session(&state, id, StartOptions { load_repo_config })
        .await
        .map_err(fail)?;
    Ok(Json(json!(started)))
}

// ---------------------------------------------------------------------------
// Pull requests
// ---------------------------------------------------------------------------

async fn add_pr_route(
    AxumState(state): AxumState<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> RwResult<Response> {
    let id = workspace_id(&id)?;
    let body = body_value(&body);
    let pr_ref = parse_pr_ref(body.get("ref").unwrap_or(&Value::Null))?;
    let deps = review_deps(&state);
    let pr = add_review_pr(&state, id, &pr_ref, &deps)
        .await
        .map_err(fail)?;
    Ok((StatusCode::CREATED, Json(json!(pr))).into_response())
}

async fn remove_pr_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let deps = review_deps(&state);
    remove_review_pr(&state, id, pr_id, &deps)
        .await
        .map_err(fail)?;
    Ok(Json(json!({ "ok": true })))
}

async fn refresh_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> RwResult<Response> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let deps = review_deps(&state);
    let pr = refresh_review_pr(&state, id, pr_id, &deps)
        .await
        .map_err(fail)?;
    Ok((StatusCode::ACCEPTED, Json(json!(pr))).into_response())
}

fn frame(event: &impl serde::Serialize) -> Event {
    Event::default().data(serde_json::to_string(event).unwrap_or_default())
}

/// Replays the PR's latest clone, refresh or setup run and streams the rest
/// of it. Ends at once when nothing has run since the server started. A PR
/// left mid-clone by a restart is picked back up here, since opening its
/// progress is what a view does when it finds the PR not ready.
async fn progress_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> RwResult<Response> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let pr = get_review_pr(state.db.pool()?, id, pr_id)
        .await
        .map_err(fail)?;
    let deps = review_deps(&state);
    if let Err(e) = resume_if_stalled(&state, &pr, &deps).await {
        tracing::error!("[review-workspaces] could not resume the clone: {e}");
    }
    let rx = state.review_workspaces.progress.follow(&pr.id.to_string());
    let frames = futures_util::stream::unfold(rx, |rx| async move {
        let mut rx = rx?;
        let frame = match tokio::time::timeout(HEARTBEAT, rx.recv()).await {
            Ok(Some(event)) => frame(&event),
            Ok(None) => return None,
            Err(_) => frame(&json!({ "type": "ping" })),
        };
        Some((Ok::<_, Infallible>(frame), Some(rx)))
    });
    Ok(Sse::new(frames).into_response())
}

async fn changed_files_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let deps = review_deps(&state);
    let read = review_changed_files(&state, id, pr_id, deps.as_ref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(read)))
}

async fn tree_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let deps = review_deps(&state);
    let read = review_tree(&state, id, pr_id, deps.as_ref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(read)))
}

async fn file_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let path = query.get("path").unwrap_or_default();
    let head_side = match query.get("side").unwrap_or("head") {
        "head" => true,
        "base" => false,
        _ => return Err(ApiError::bad_request("side must be head or base")),
    };
    let deps = review_deps(&state);
    let read = review_file(&state, id, pr_id, path, head_side, deps.as_ref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(read)))
}

async fn diff_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let path = query.get("path").unwrap_or_default();
    // Checked here because the lookup it guards is a match against the
    // changed-file list, where a malformed path would only read as "not
    // changed" (404) rather than as the bad request it is.
    assert_safe_repo_path(path).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let deps = review_deps(&state);
    let read = review_diff(&state, id, pr_id, path, deps.as_ref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(read)))
}

/// `?path=&symbol=&line=`: `path` is the file asking and `symbol` the
/// identifier under the cursor.
fn symbol_request(query: &QueryPairs) -> RwResult<SymbolRequest> {
    let path = query.get("path").unwrap_or_default();
    if path.is_empty() || path.chars().count() > 4096 {
        return Err(ApiError::bad_request("path must be 1-4096 characters"));
    }
    let symbol = query.get("symbol").unwrap_or_default();
    if !is_valid_symbol(symbol) {
        return Err(ApiError::bad_request("symbol must be a single identifier"));
    }
    let line = match query.get("line") {
        None => None,
        Some(raw) => match raw.parse::<u64>() {
            Ok(n) if n > 0 => Some(n),
            _ => return Err(ApiError::bad_request("line must be a positive integer")),
        },
    };
    Ok(SymbolRequest {
        path: path.to_string(),
        symbol: symbol.to_string(),
        line,
    })
}

async fn symbol_search(
    state: &AppState,
    id: &str,
    pr_id: &str,
    query: &QueryPairs,
    kind: SymbolSearchKind,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(id, pr_id)?;
    let request = symbol_request(query)?;
    let deps = review_deps(state);
    let read = review_symbol_search(state, id, pr_id, kind, request, deps.as_ref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(read)))
}

async fn definitions_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> RwResult<Json<Value>> {
    symbol_search(&state, &id, &pr_id, &query, SymbolSearchKind::Definitions).await
}

async fn references_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> RwResult<Json<Value>> {
    symbol_search(&state, &id, &pr_id, &query, SymbolSearchKind::References).await
}

/// The latest review mark, with its commit fetched into the clone.
async fn setup_info_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let deps = review_deps(&state);
    let info = review_setup_info(&state, id, pr_id, deps.as_ref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(info)))
}

/// A nullable string field of a JSON body, absent or null meaning `None`.
fn nullable_string(
    fields: &serde_json::Map<String, Value>,
    key: &str,
) -> ApiResult<Option<String>> {
    match fields.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ApiError::bad_request(format!(
            "{key} must be a string or null"
        ))),
    }
}

/// On a yes, the script's output streams on `…/progress`.
async fn answer_setup_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    body: Bytes,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let Value::Object(fields) = body_value(&body) else {
        return Err(ApiError::bad_request("expected an object"));
    };
    let Some(Value::Bool(grant)) = fields.get("grant") else {
        return Err(ApiError::bad_request("grant must be a boolean"));
    };
    let answer = SetupAnswer {
        grant: *grant,
        script: nullable_string(&fields, "script")?,
        head_sha: nullable_string(&fields, "headSha")?,
    };
    let deps = review_deps(&state);
    let row = answer_review_setup(&state, id, pr_id, answer, deps.as_ref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(row)))
}

/// Longest named ticket key or link accepted.
const MAX_TICKET_CHARS: usize = 300;

#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartVerificationBody {
    sections: Option<Vec<ReportSection>>,
    named_tickets: Option<Vec<String>>,
    /// A model or effort for every section this starts, over the settings.
    #[serde(rename = "override")]
    choice: Option<RunChoice>,
    /// The harness every section this starts runs with, over the settings.
    harness: Option<String>,
    /// Run even where nothing a section read has changed since its last result. When absent,
    /// true for one section, since that is its own Run again button.
    fresh: Option<bool>,
}

fn start_options(body: &Bytes) -> ApiResult<StartVerificationOptions> {
    let body: Option<StartVerificationBody> = if body.is_empty() {
        None
    } else {
        json_body(body)?
    };
    let body = body.unwrap_or_default();
    if body
        .sections
        .as_ref()
        .is_some_and(|s| s.len() > REPORT_SECTIONS.len())
    {
        return Err(ApiError::bad_request("too many sections"));
    }
    let mut named_tickets = Vec::new();
    if let Some(tickets) = body.named_tickets {
        if tickets.len() > 50 {
            return Err(ApiError::bad_request("too many tickets"));
        }
        for ticket in tickets {
            let ticket = ticket.trim();
            if ticket.is_empty() || ticket.chars().count() > MAX_TICKET_CHARS {
                return Err(ApiError::bad_request("invalid ticket"));
            }
            named_tickets.push(ticket.to_string());
        }
        named_tickets.truncate(MAX_NAMED_TICKETS);
    }
    if let Some(harness) = &body.harness
        && !is_valid_harness_id(harness)
    {
        return Err(ApiError::bad_request("invalid harness id"));
    }
    let one_section = body.sections.as_ref().is_some_and(|s| s.len() == 1);
    Ok(StartVerificationOptions {
        fresh: body.fresh.unwrap_or(one_section),
        sections: body.sections,
        named_tickets,
        choice: body.choice.unwrap_or_default(),
        harness: body.harness,
        user_asked: true,
        ..StartVerificationOptions::default()
    })
}

/// 202 when some section started a run, 200 when every one joined a run
/// already going or its last result still holds.
async fn start_verification_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    body: Bytes,
) -> RwResult<(StatusCode, Json<Value>)> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let options = start_options(&body)?;
    let deps = KickoffDeps::for_state(&state);
    let started = start_verification(
        &state,
        id,
        pr_id,
        deps.review.as_ref(),
        deps.verification.as_ref(),
        options,
    )
    .await
    .map_err(fail)?;
    let judged = judged_runs(&started);
    if !judged.is_empty() {
        let pr = get_review_pr(state.db.pool()?, id, pr_id)
            .await
            .map_err(fail)?;
        let fresh = started.runs.iter().filter(|r| !r.existing);
        let fresh = fresh.map(|r| r.run_id).collect();
        let checks = state.review_workspaces.kickoffs.awaited(pr, judged, fresh);
        second_opinion_in_background(&state, deps, checks);
    }
    let status = if started.runs.iter().any(|r| !r.existing) {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(json!(started))))
}

/// Each section's latest run and newest result, and the report those
/// results make.
async fn verification_checklist_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let deps = KickoffDeps::for_state(&state);
    let registry = &state.agent_runs.registry;
    let checklist = verification_checklist(
        &state,
        id,
        pr_id,
        deps.review.as_ref(),
        deps.verification.as_ref(),
        |run| registry.is_live(&run.to_string()),
    )
    .await
    .map_err(fail)?;
    Ok(Json(json!(checklist)))
}

async fn last_review_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let deps = review_deps(&state);
    let read = review_last_review(&state, id, pr_id, deps.as_ref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(read)))
}

/// "Mark reviewed here": a manual mark at the checkout's head.
async fn review_mark_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> RwResult<Response> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let deps = review_deps(&state);
    let mark = mark_review_pr_here(&state, id, pr_id, deps.as_ref())
        .await
        .map_err(fail)?;
    Ok((StatusCode::CREATED, Json(json!(mark))).into_response())
}

// ---------------------------------------------------------------------------
// Drafts
// ---------------------------------------------------------------------------

/// The PR's draft review comments, brought in line with the verification
/// report at its head first, so a report that finished while nobody was
/// looking still has its drafts.
async fn drafts_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let db = state.db.pool()?;
    let pr = get_review_pr(db, id, pr_id).await.map_err(fail)?;
    sync_verification_drafts(&state, &pr).await.map_err(fail)?;
    let drafts = list_review_drafts(db, &pr.ref_key).await?;
    Ok(Json(json!({ "headSha": pr.head_sha, "drafts": drafts })))
}

fn parse_draft_action(body: &Value) -> Result<DraftAction, ApiError> {
    let invalid = || ApiError::bad_request("action must be accept, drop or reopen");
    match body.get("action").and_then(Value::as_str) {
        Some("accept") => {
            let text = match body.get("body") {
                None => None,
                Some(Value::String(text)) if text.chars().count() <= MAX_DRAFT_BODY_CHARS => {
                    Some(text.clone())
                }
                Some(Value::String(_)) => {
                    return Err(ApiError::bad_request("the comment is too long"));
                }
                Some(_) => return Err(invalid()),
            };
            let shown = match body.get("shown") {
                None | Some(Value::Null) => None,
                Some(shown) => Some(
                    ShownDraft::deserialize(shown)
                        .map_err(|_| ApiError::bad_request("shown must be the draft as shown"))?,
                ),
            };
            Ok(DraftAction::Accept { body: text, shown })
        }
        Some("drop") => Ok(DraftAction::Drop),
        Some("reopen") => Ok(DraftAction::Reopen),
        _ => Err(invalid()),
    }
}

/// Accept (optionally with edited text), drop or reopen one draft. Nothing is
/// posted here.
async fn answer_draft_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id, draft_id)): Path<(String, String, String)>,
    body: Bytes,
) -> RwResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let draft_id =
        parse_uuid(&draft_id).ok_or_else(|| ApiError::bad_request("invalid draft id"))?;
    let action = parse_draft_action(&body_value(&body))?;
    let pr = get_review_pr(state.db.pool()?, id, pr_id)
        .await
        .map_err(fail)?;
    let draft = answer_review_draft(&state, &pr.ref_key, draft_id, action)
        .await
        .map_err(fail)?;
    Ok(Json(json!(draft)))
}

/// Post every accepted draft as one review. A partial failure (Azure posts
/// one thread at a time) still marks what went up, so a retry skips it.
async fn post_drafts_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    body: Bytes,
) -> RwResult<Response> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let request = match body_value(&body) {
        Value::Null => PostDraftsRequest::default(),
        value => {
            let summary = match value.get("summary") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) if s.chars().count() <= MAX_DRAFT_BODY_CHARS => s.clone(),
                Some(_) => return Err(ApiError::bad_request("the summary is too long")),
            };
            let shown = match value.get("shown") {
                None | Some(Value::Null) => None,
                Some(shown) => Some(Vec::<ShownDraft>::deserialize(shown).map_err(|_| {
                    ApiError::bad_request("shown must list the accepted drafts as shown")
                })?),
            };
            let seen = json_body(&Bytes::from(value.to_string()))?;
            PostDraftsRequest {
                summary,
                seen,
                shown,
            }
        }
    };
    request.seen.validate()?;
    let deps = review_deps(&state);
    let poster = draft_poster(&state);
    let result = post_accepted_drafts(&state, id, pr_id, deps.as_ref(), poster.as_ref(), request)
        .await
        .map_err(fail)?;
    let status = if result.error.is_some() {
        StatusCode::BAD_GATEWAY
    } else {
        StatusCode::CREATED
    };
    Ok((status, Json(json!(result))).into_response())
}

/// The comment the parts in `?parts=summary,claims` would make, and which
/// parts there are. Posts nothing.
async fn report_comment_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> RwResult<Json<ReportCommentPreview>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let parts = query
        .get("parts")
        .unwrap_or_default()
        .split(',')
        .filter(|p| !p.is_empty())
        .map(CommentPart::parse)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| ApiError::bad_request("parts must be summary, runs or claims"))?;
    let deps = KickoffDeps::for_state(&state);
    let preview = preview_report_comment(&state, id, pr_id, &deps, &parts)
        .await
        .map_err(fail)?;
    Ok(Json(preview))
}

/// Posts the picked parts as one comment, if it is still the one shown.
async fn post_report_comment_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    body: Bytes,
) -> RwResult<Response> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let request: PostReportComment = json_body(&body)?;
    let deps = KickoffDeps::for_state(&state);
    let poster = draft_poster(&state);
    post_report_comment(&state, id, pr_id, &deps, poster.as_ref(), &request)
        .await
        .map_err(fail)?
        .map_err(|e| match e {
            CommentError::NotPosted(e) => ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, e),
            // Clients warn that it may be up on any 5xx.
            CommentError::MayBePosted(e) => ApiError::new(StatusCode::BAD_GATEWAY, e),
        })?;
    Ok((StatusCode::CREATED, Json(json!({ "ok": true }))).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_ref_segment_that_could_climb_or_split() {
        for bad in ["", "..", ".", "a/b", "a\\b", "a:b", " a", "a ", "a\u{7}b"] {
            assert!(!is_valid_ref_segment(bad), "{bad:?}");
        }
        assert!(!is_valid_ref_segment(&"x".repeat(201)));
        assert!(is_valid_ref_segment("My Project"));
    }

    #[test]
    fn holds_github_names_to_the_characters_github_allows() {
        assert!(is_valid_github_name("octo-cat.io_2"));
        assert!(!is_valid_github_name("My Project"));
        assert!(!is_valid_github_name(".."));
    }

    #[test]
    fn parses_a_ref_only_when_every_segment_is_valid() {
        assert!(
            parse_pr_ref(&json!({"provider": "github", "owner": "o", "repo": "r", "number": 1}))
                .is_ok()
        );
        assert!(
            parse_pr_ref(&json!({"provider": "github", "owner": "o", "repo": "r", "number": 0}))
                .is_err()
        );
        assert!(
            parse_pr_ref(&json!({"provider": "github", "owner": "..", "repo": "r", "number": 1}))
                .is_err()
        );
        assert!(
            parse_pr_ref(&json!({"provider": "azure", "org": "O", "project": "My Project", "repo": "R&D", "prId": 3}))
                .is_ok()
        );
        assert!(
            parse_pr_ref(
                &json!({"provider": "azure", "org": "O", "project": "a/b", "repo": "R", "prId": 3})
            )
            .is_err()
        );
    }

    #[test]
    fn reads_the_draft_an_accept_was_shown_and_does_without_it() {
        let shown = json!({
            "id": Uuid::nil(), "path": "a.ts", "line": 3, "headSha": "h", "text": "t",
        });
        let parsed = parse_draft_action(&json!({ "action": "accept", "shown": shown })).unwrap();
        assert!(matches!(
            parsed,
            DraftAction::Accept { body: None, shown: Some(s) } if s.line == 3 && s.text == "t"
        ));
        assert!(matches!(
            parse_draft_action(&json!({ "action": "accept" })).unwrap(),
            DraftAction::Accept { shown: None, .. }
        ));
        assert!(
            parse_draft_action(&json!({ "action": "accept", "shown": { "id": "x" } })).is_err()
        );
    }
}
