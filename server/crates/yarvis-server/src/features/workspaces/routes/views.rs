//! The workspace routes for a repo's pull requests and stacks. The right
//! column's worktree and file routes are in `session_routes`.

use std::path::PathBuf;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_forge::types::pr::MergeMethod;

use super::{db, error_status, has_control_characters, uuid_param};
use crate::AppState;
use crate::auth::{DeviceContext, Scope};
use crate::error::{ApiError, ApiResult};
use crate::features::workspaces::poller::{
    MAX_PR_NUMBER, PrLinkError, detect_workspace_prs, link_workspace_pr, lookup_branch_pr,
    unlink_workspace_pr,
};
use crate::features::workspaces::service::{
    TrackBranchError, TrackRepo, get_repo, track_current_branch,
};
use crate::features::workspaces::stack::{
    StackMerge, merge_workspace_repo_stack, workspace_repo_stack,
};
use crate::features::workspaces::worktrees::resolve_worktree;
use crate::features::{QueryPairs, json_body, parse_uuid};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/{id}/repos/{wr_id}/pr", get(branch_pr))
        .route("/{id}/prs/detect", post(detect_prs))
        .route("/{id}/repos/{wr_id}/prs", post(link_pr))
        .route("/{id}/repos/{wr_id}/prs/{number}", delete(unlink_pr))
        .route("/{id}/repos/{wr_id}/track-branch", post(track_branch))
        .route("/{id}/repos/{wr_id}/stack", get(stack))
        .route("/{id}/repos/{wr_id}/stack/merge", post(merge_stack))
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

/// Searches every repo's branches for PRs now, adding what it finds.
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

/// A PR number: a positive integer up to [`MAX_PR_NUMBER`], given as a number
/// or as digits.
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

/// Makes the repo track the branch its worktree has checked out, for work
/// that moved onto a new branch stacked on the one the workspace started on.
async fn track_branch(
    State(state): State<AppState>,
    Path((id, wr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (id, wr_id) = repo_ids(&id, &wr_id)?;
    let result = track_current_branch(&state, id, TrackRepo::Id(wr_id))
        .await
        .map_err(|e| match e {
            TrackBranchError::Refused(message) => ApiError::bad_request(message),
            TrackBranchError::Failed(e) => error_status(e),
        })?;
    Ok(Json(json!(result)))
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
    /// Each layer's head commit as the user saw it, keyed by PR number.
    #[serde(default)]
    expect_heads: std::collections::HashMap<i64, String>,
    method: Option<MergeMethod>,
    worktree: Option<String>,
}

/// Merges the stack up to one of its pull requests. All-or-nothing on
/// GitHub's side: if any layer in range can't merge, none do.
async fn merge_stack(
    State(state): State<AppState>,
    Path((id, wr_id)): Path<(String, String)>,
    device: Option<Extension<DeviceContext>>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let (id, wr_id) = repo_ids(&id, &wr_id)?;
    let body: StackMergeBody = json_body(&body)?;
    if body.up_to < 1
        || body.expect.len() > 64
        || body.expect.iter().any(|n| *n < 1)
        || body.expect_heads.len() > 64
    {
        return Err(ApiError::bad_request(
            "upTo and expect must be PR numbers, at most 64 of them",
        ));
    }
    let worktree = worktree_param(body.worktree.as_deref())?;
    let result = merge_workspace_repo_stack(
        &state,
        id,
        wr_id,
        StackMerge {
            up_to: body.up_to,
            expected: &body.expect,
            expected_heads: &body.expect_heads,
            method: body.method,
            worktree: worktree.as_deref(),
            may_approve: device.is_some_and(|d| d.has(Scope::Approve)),
        },
    )
    .await
    .map_err(error_status)?;
    Ok(Json(result))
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
}
