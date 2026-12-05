//! The workspace routes that read and write inside a repo's worktrees (the
//! right column's files, changes, diffs and editor), the PRs and stacks read
//! from them, and closing the agent tab.

use std::path::PathBuf;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_forge::types::pr::MergeMethod;
use yarvis_git::{GitError, file_diff, list_changed_files, list_files};
use yarvis_llm::error::redact_secrets;

use super::{db, error_status, has_control_characters, uuid_param};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::workspaces::agent_sessions::{
    STOPPED_END_REASON, end_workspace_agent_sessions,
};
use crate::features::workspaces::brief::agent_tab_session_key;
use crate::features::workspaces::files::{MAX_FILE_BYTES, read_worktree_file, write_worktree_file};
use crate::features::workspaces::poller::{
    MAX_PR_NUMBER, PrLinkError, detect_workspace_prs, link_workspace_pr, lookup_branch_pr,
    unlink_workspace_pr,
};
use crate::features::workspaces::service::get_repo;
use crate::features::workspaces::stack::{merge_workspace_repo_stack, workspace_repo_stack};
use crate::features::workspaces::worktrees::{
    ResolvedWorktree, list_workspace_worktrees, resolve_worktree, worktree_diff_base,
};
use crate::features::{QueryPairs, json_body, parse_uuid};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/{id}/worktrees", get(worktrees))
        .route("/{id}/repos/{wr_id}/files", get(files))
        .route("/{id}/repos/{wr_id}/changes", get(changes))
        .route("/{id}/repos/{wr_id}/diff", get(diff))
        .route("/{id}/repos/{wr_id}/file", get(read_file).put(save_file))
        .route("/{id}/repos/{wr_id}/pr", get(branch_pr))
        .route("/{id}/prs/detect", post(detect_prs))
        .route("/{id}/repos/{wr_id}/prs", post(link_pr))
        .route("/{id}/repos/{wr_id}/prs/{number}", delete(unlink_pr))
        .route("/{id}/repos/{wr_id}/stack", get(stack))
        .route("/{id}/repos/{wr_id}/stack/merge", post(merge_stack))
        .route("/{id}/agent/stop", post(stop_agent))
}

/// Which of a repo's worktrees a request means, when it isn't the one the
/// workspace was provisioned with. Only a shape check: `resolve_worktree` is
/// the boundary, and it accepts nothing git doesn't list inside the workspace.
fn worktree_param(raw: Option<&str>) -> ApiResult<Option<PathBuf>> {
    let Some(raw) = raw else { return Ok(None) };
    if raw.is_empty() || raw.chars().count() > 4096 {
        return Err(ApiError::bad_request(
            "worktree must be 1 to 4096 characters",
        ));
    }
    if !raw.starts_with('/') {
        return Err(ApiError::bad_request("worktree must be an absolute path"));
    }
    if has_control_characters(raw) {
        return Err(ApiError::bad_request(
            "worktree must not contain control characters",
        ));
    }
    Ok(Some(PathBuf::from(raw)))
}

/// A path naming a file inside a worktree, held to a relative path on one
/// line. `resolve_in_worktree` is still the boundary; this keeps the read and
/// save routes agreeing about what a path is.
fn worktree_file_path(raw: Option<&str>) -> ApiResult<String> {
    let raw = raw.unwrap_or_default();
    if raw.is_empty() || raw.chars().count() > 1024 {
        return Err(ApiError::bad_request("path must be 1 to 1024 characters"));
    }
    if raw.starts_with('/') {
        return Err(ApiError::bad_request(
            "path must be relative to the worktree",
        ));
    }
    if raw.split('/').any(|s| s == "..") {
        return Err(ApiError::bad_request("path must not escape the worktree"));
    }
    if has_control_characters(raw) {
        return Err(ApiError::bad_request(
            "path must not contain control characters",
        ));
    }
    Ok(raw.to_string())
}

/// A workspace repo id from the path. A malformed one names no repo, so it
/// gets the same 404 an unknown one does.
fn workspace_repo_id(raw: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace repo not found"))
}

/// A git failure in a worktree view, with the status the sidecar's routes
/// gave it by message: "not found" is 404, anything else 400.
fn git_error(e: GitError) -> ApiError {
    let message = redact_secrets(&e.to_string());
    let status = if message.contains("not found") {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::BAD_REQUEST
    };
    ApiError::new(status, message)
}

async fn resolve(state: &AppState, wr_id: &str, query: &QueryPairs) -> ApiResult<ResolvedWorktree> {
    let wr_id = workspace_repo_id(wr_id)?;
    let worktree = worktree_param(query.get("worktree"))?;
    Ok(resolve_worktree(
        db(state)?,
        wr_id,
        worktree.as_deref(),
        state.workspaces.git(),
    )
    .await?)
}

/// Every worktree of each repo inside the workspace folder: the provisioned
/// one and any an agent added, such as one per layer of a stack.
async fn worktrees(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = uuid_param(&id, "workspace id")?;
    let listed = list_workspace_worktrees(db(&state)?, id, state.workspaces.git()).await?;
    Ok(Json(json!(listed)))
}

async fn files(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let target = resolve(&state, &wr_id, &query).await?;
    let files = list_files(state.workspaces.git(), &target.path)
        .await
        .map_err(git_error)?;
    Ok(Json(json!(files)))
}

/// Files changed on a worktree's branch versus the branch it is stacked on,
/// or the repo's base branch.
async fn changes(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let target = resolve(&state, &wr_id, &query).await?;
    let git = state.workspaces.git();
    let base = worktree_diff_base(git, &target).await.map_err(git_error)?;
    let changed: Vec<Value> = list_changed_files(git, &target.path, &base)
        .await
        .map_err(git_error)?
        .into_iter()
        .map(|f| {
            json!({
                "path": f.path,
                "status": f.status,
                "additions": f.additions,
                "deletions": f.deletions,
            })
        })
        .collect();
    Ok(Json(json!(changed)))
}

/// The unified diff for one changed file, opened in a workspace diff tab.
async fn diff(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let path = query
        .get("path")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| ApiError::bad_request("path query parameter is required"))?
        .to_string();
    let target = resolve(&state, &wr_id, &query).await?;
    let git = state.workspaces.git();
    let base = worktree_diff_base(git, &target).await.map_err(git_error)?;
    let patch = file_diff(git, &target.path, &base, &path)
        .await
        .map_err(git_error)?;
    Ok(Json(json!({ "path": path, "patch": patch })))
}

/// One file's contents for the editor, read from disk rather than through
/// git: the same view the agent session in that worktree has.
async fn read_file(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let path = worktree_file_path(query.get("path"))?;
    let target = resolve(&state, &wr_id, &query).await?;
    let file = tokio::task::spawn_blocking(move || read_worktree_file(&target.path, &path))
        .await
        .map_err(ApiError::internal)??;
    Ok(Json(json!(file)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveFileBody {
    path: String,
    content: String,
    /// The hash the editor was handed when it opened the file.
    expected_hash: String,
    worktree: Option<String>,
}

/// Saves an edit back into the worktree. A hash that no longer matches the
/// file on disk means the agent wrote since, and the save is refused.
async fn save_file(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let body: SaveFileBody = json_body(&body)?;
    let path = worktree_file_path(Some(&body.path))?;
    // A cheap cap in characters; the write measures the encoded bytes.
    if body.content.chars().count() as u64 > MAX_FILE_BYTES {
        return Err(ApiError::bad_request("content is too large"));
    }
    if body.expected_hash.chars().count() != 64 {
        return Err(ApiError::bad_request("expectedHash must be 64 characters"));
    }
    let worktree = worktree_param(body.worktree.as_deref())?;
    let wr_id = workspace_repo_id(&wr_id)?;
    let target = resolve_worktree(
        db(&state)?,
        wr_id,
        worktree.as_deref(),
        state.workspaces.git(),
    )
    .await?;
    let written = tokio::task::spawn_blocking(move || {
        write_worktree_file(&target.path, &path, &body.content, &body.expected_hash)
    })
    .await
    .map_err(ApiError::internal)??;
    Ok(Json(json!(written)))
}

fn pr_link_error(route: &str, e: PrLinkError) -> ApiError {
    match e {
        PrLinkError::Refused(message) => ApiError::bad_request(message),
        PrLinkError::NotLinked(message) => ApiError::new(StatusCode::NOT_FOUND, message),
        PrLinkError::Provider(message) => {
            tracing::error!("[workspaces] {route} failed: {message}");
            ApiError::new(StatusCode::BAD_GATEWAY, message)
        }
        PrLinkError::Db(e) => e.into(),
    }
}

/// The PR on a worktree's branch, read live. The primary worktree's is
/// already cached by the poller; this is for the ones it doesn't watch.
async fn branch_pr(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let wr_id = uuid_param(&wr_id, "workspace repo id")?;
    let worktree = worktree_param(query.get("worktree"))?;
    let db = db(&state)?;
    let target = resolve_worktree(db, wr_id, worktree.as_deref(), state.workspaces.git()).await?;
    let Some(branch) = target.branch else {
        return Ok(Json(json!({ "branch": null, "pr": null })));
    };
    let repo = get_repo(db, target.repo_id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "repo not found"))?;
    let pr = lookup_branch_pr(&state, &repo, &branch)
        .await
        .map_err(|e| pr_link_error("PR lookup", e))?;
    Ok(Json(json!({ "branch": branch, "pr": pr })))
}

async fn detect_prs(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = uuid_param(&id, "workspace id")?;
    let repos = detect_workspace_prs(&state, id)
        .await
        .map_err(|e| pr_link_error("PR detection", e))?;
    Ok(Json(json!({ "repos": repos })))
}

/// A PR number as the sidecar's `z.coerce.number()` read one: a positive
/// integer up to [`MAX_PR_NUMBER`], given as a number or as digits.
fn pr_number(value: &Value) -> Option<i64> {
    let number = match value {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))?,
        Value::String(s) => s.trim().parse::<i64>().ok()?,
        _ => return None,
    };
    (1..=MAX_PR_NUMBER).contains(&number).then_some(number)
}

fn repo_ids(id: &str, wr_id: &str) -> ApiResult<(Uuid, Uuid)> {
    parse_uuid(id)
        .zip(parse_uuid(wr_id))
        .ok_or_else(|| ApiError::bad_request("invalid workspace or repo id"))
}

/// Links one of a repo's PRs by number, beside the ones it has.
async fn link_pr(
    State(state): State<AppState>,
    Path((id, wr_id)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let (id, wr_id) = repo_ids(&id, &wr_id)?;
    let body: Value = json_body(&body)?;
    let number = body
        .get("number")
        .and_then(pr_number)
        .ok_or_else(|| ApiError::bad_request("number must be a positive PR number"))?;
    // The user's own request may undo their earlier unlink.
    let pr = link_workspace_pr(&state, id, wr_id, number, true)
        .await
        .map_err(|e| pr_link_error("PR link", e))?;
    Ok(Json(json!({ "pr": pr })))
}

/// Unlinks one of a repo's PRs; a later search of its branch won't add it back.
async fn unlink_pr(
    State(state): State<AppState>,
    Path((id, wr_id, number)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let ids = parse_uuid(&id).zip(parse_uuid(&wr_id));
    let number = pr_number(&Value::String(number));
    let (Some((id, wr_id)), Some(number)) = (ids, number) else {
        return Err(ApiError::bad_request("invalid id or PR number"));
    };
    unlink_workspace_pr(db(&state)?, id, wr_id, number)
        .await
        .map_err(|e| pr_link_error("PR unlink", e))?;
    Ok(Json(json!({ "ok": true })))
}

/// The stacked pull requests this repo's branch belongs to. Both ids are
/// checked: the stack is matched on the pair, so a repo can only be read or
/// merged through the workspace holding it.
async fn stack(
    State(state): State<AppState>,
    Path((id, wr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let (id, wr_id) = repo_ids(&id, &wr_id)?;
    let worktree = worktree_param(query.get("worktree"))?;
    let stack = workspace_repo_stack(&state, id, wr_id, worktree.as_deref())
        .await
        .map_err(error_status)?;
    Ok(Json(stack))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StackMergeBody {
    up_to: i64,
    /// The plan the user was shown; a stack that moved since is refused.
    expect: Vec<i64>,
    method: Option<MergeMethod>,
    worktree: Option<String>,
}

/// Merges the stack up to one of its pull requests. All-or-nothing on
/// GitHub's side: if any layer in range can't merge, none do.
async fn merge_stack(
    State(state): State<AppState>,
    Path((id, wr_id)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let (id, wr_id) = repo_ids(&id, &wr_id)?;
    let body: StackMergeBody = json_body(&body)?;
    if body.up_to < 1 || body.expect.len() > 64 || body.expect.iter().any(|n| *n < 1) {
        return Err(ApiError::bad_request(
            "upTo and expect must be PR numbers, at most 64 of them",
        ));
    }
    let worktree = worktree_param(body.worktree.as_deref())?;
    let result = merge_workspace_repo_stack(
        &state,
        id,
        wr_id,
        body.up_to,
        &body.expect,
        body.method,
        worktree.as_deref(),
    )
    .await
    .map_err(error_status)?;
    Ok(Json(result))
}

/// The user closed the agent tab, which already killed its PTY. Ending its
/// registration here keeps that session from being resumed on the next
/// start, whether or not Claude reported its own end.
async fn stop_agent(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = uuid_param(&id, "workspace id")?;
    end_workspace_agent_sessions(
        db(&state)?,
        id,
        STOPPED_END_REASON,
        Some(&agent_tab_session_key(id)),
    )
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pr_number_is_a_positive_32_bit_integer_given_as_a_number_or_digits() {
        assert_eq!(pr_number(&json!(7)), Some(7));
        assert_eq!(pr_number(&json!("7")), Some(7));
        assert_eq!(pr_number(&json!(7.0)), Some(7));
        for bad in [json!(0), json!(-1), json!(1.5), json!("x"), json!(null)] {
            assert_eq!(pr_number(&bad), None, "{bad}");
        }
        assert_eq!(pr_number(&json!(MAX_PR_NUMBER)), Some(MAX_PR_NUMBER));
        assert_eq!(pr_number(&json!(MAX_PR_NUMBER + 1)), None);
    }

    #[test]
    fn a_worktree_must_be_an_absolute_single_line_path() {
        assert!(worktree_param(None).unwrap().is_none());
        assert!(worktree_param(Some("/a/b")).unwrap().is_some());
        for bad in ["", "a/b", "/a\nb"] {
            assert!(worktree_param(Some(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_file_path_stays_relative_and_inside_the_worktree() {
        assert_eq!(worktree_file_path(Some("src/a.rs")).unwrap(), "src/a.rs");
        for bad in ["", "/etc/passwd", "../x", "a/../../x", "a\tb"] {
            assert!(worktree_file_path(Some(bad)).is_err(), "{bad:?}");
        }
        assert!(worktree_file_path(None).is_err());
    }
}
