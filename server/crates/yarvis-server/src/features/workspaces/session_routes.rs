//! The right column's routes under `/api/workspaces`: a workspace's
//! worktrees, their files and changes, one file's diff, reading and saving a
//! file, and closing the agent tab.
//!
//! A worktree is used only after [`resolve_worktree`] matched it against git,
//! and a file path only through `files::resolve_in_worktree`.

use std::path::{Path as FsPath, PathBuf};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_git::{GitError, file_diff, list_changed_files, list_files, list_untracked_files};

use super::agent_sessions::{STOPPED_END_REASON, end_workspace_agent_sessions};
use super::claude_session::agent_tab_session_key;
use super::env_file::{is_filled_env_file, patch_shows_filled_file};
use super::files::{
    FILLED_SECRETS, MAX_FILE_BYTES, WorktreeFile, WriteResult, has_control_characters,
    read_worktree_file, write_worktree_file,
};
use super::review_comments::check_worktree_path;
use super::worktrees::{
    ResolveWorktreeError, ResolvedWorktree, WorkspaceRepoWorktrees, list_workspace_worktrees,
    resolve_worktree, worktree_diff_base,
};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::{QueryPairs, json_body, parse_uuid};

/// Longest `worktree` a request may name.
const MAX_WORKTREE_CHARS: usize = 4_096;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/{id}/worktrees", get(worktrees_route))
        .route("/{id}/repos/{wr_id}/files", get(files_route))
        .route("/{id}/repos/{wr_id}/changes", get(changes_route))
        .route("/{id}/repos/{wr_id}/diff", get(diff_route))
        .route("/{id}/repos/{wr_id}/file", get(read_route).put(save_route))
        .route("/{id}/agent/stop", post(agent_stop_route))
}

fn uuid_param(raw: &str, what: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request(format!("invalid {what}")))
}

/// Which of a repo's worktrees a request means, when it isn't the one the
/// workspace was provisioned with. Only a shape check: [`resolve_worktree`] is
/// the boundary, and it accepts nothing git doesn't list inside the workspace.
fn worktree_param(raw: Option<&str>) -> ApiResult<Option<PathBuf>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let chars = raw.chars().count();
    if chars == 0 || chars > MAX_WORKTREE_CHARS {
        return Err(ApiError::bad_request(format!(
            "worktree must be 1 to {MAX_WORKTREE_CHARS} characters"
        )));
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

/// The worktree a request means, checked against git.
async fn target(
    state: &AppState,
    wr_id: &str,
    worktree: Option<&str>,
) -> ApiResult<ResolvedWorktree> {
    let worktree = worktree_param(worktree)?;
    let wr_id = uuid_param(wr_id, "workspace repo id")?;
    Ok(resolve_worktree(
        state.db.pool()?,
        wr_id,
        worktree.as_deref(),
        state.workspaces.git(),
    )
    .await?)
}

/// A git failure, with a status chosen from its message.
fn git_error(e: GitError) -> ApiError {
    ResolveWorktreeError::Git(e).into()
}

/// Every worktree of each repo that sits inside the workspace folder: the
/// provisioned one and any an agent added, such as one per layer of a stack.
async fn worktrees_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<WorkspaceRepoWorktrees>>> {
    let id = uuid_param(&id, "workspace id")?;
    Ok(Json(
        list_workspace_worktrees(state.db.pool()?, id, state.workspaces.git()).await?,
    ))
}

/// Every tracked file in the worktree. `untracked=1` adds the ones git doesn't
/// track, so a client can offer an ignored `.env` to edit.
async fn files_route(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<String>>> {
    let target = target(&state, &wr_id, query.get("worktree")).await?;
    let git = state.workspaces.git();
    let mut files = list_files(git, &target.path).await.map_err(git_error)?;
    if query.get("untracked") == Some("1") {
        files.extend(
            list_untracked_files(git, &target.path)
                .await
                .map_err(git_error)?,
        );
        files.sort();
    }
    Ok(Json(files))
}

/// Files changed on the worktree's branch against the branch it is stacked
/// on, or the repo's base branch.
async fn changes_route(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Vec<Value>>> {
    let target = target(&state, &wr_id, query.get("worktree")).await?;
    let git = state.workspaces.git();
    let base = worktree_diff_base(git, &target).await.map_err(git_error)?;
    let changed = list_changed_files(git, &target.path, &base)
        .await
        .map_err(git_error)?;
    Ok(Json(
        changed
            .into_iter()
            .map(|f| {
                json!({
                    "path": f.path,
                    "status": f.status,
                    "additions": f.additions,
                    "deletions": f.deletions,
                })
            })
            .collect(),
    ))
}

/// The unified diff of one changed file, for a workspace diff tab.
async fn diff_route(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let path = query
        .get("path")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| ApiError::bad_request("path query parameter is required"))?
        .to_string();
    check_worktree_path(&path)?;
    // git takes `./.env` for `.env`, which the check below wouldn't match.
    if path.split('/').any(|s| s == ".") || path.contains("//") {
        return Err(ApiError::bad_request("path must be a plain relative path"));
    }
    let target = target(&state, &wr_id, query.get("worktree")).await?;
    let git = state.workspaces.git();
    // A filled env file is ignored by git when it is written, but the ignore
    // rule can go away afterwards.
    let (dir, name) = (target.path.clone(), path.clone());
    let filled = tokio::task::spawn_blocking(move || is_filled_env_file(&dir, &name))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    if filled {
        return Err(ApiError::bad_request(FILLED_SECRETS));
    }
    let base = worktree_diff_base(git, &target).await.map_err(git_error)?;
    let patch = file_diff(git, &target.path, &base, &path)
        .await
        .map_err(git_error)?;
    if patch_shows_filled_file(&patch) {
        return Err(ApiError::bad_request(FILLED_SECRETS));
    }
    Ok(Json(json!({ "path": path, "patch": patch })))
}

/// One file's contents. The editor reads the worktree as it is on disk rather
/// than through git: the same view the agent session working there has.
async fn read_route(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<WorktreeFile>> {
    // The same shape the save side holds a path to, so the two can't disagree
    // about what a path is. `resolve_in_worktree` is still the boundary.
    let path = query.get("path").unwrap_or("");
    check_worktree_path(path)?;
    let target = target(&state, &wr_id, query.get("worktree")).await?;
    Ok(Json(
        read_file_blocking(target.path, path.to_string()).await?,
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveBody {
    path: String,
    content: String,
    /// What the editor was handed when it opened the file. A mismatch means
    /// the agent, or anything else sharing the worktree, wrote since, and the
    /// save is refused rather than applied over it.
    expected_hash: String,
    worktree: Option<String>,
}

/// Saves an edit back into the worktree.
async fn save_route(
    State(state): State<AppState>,
    Path((_id, wr_id)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<WriteResult>> {
    let body: SaveBody = json_body(&body)?;
    check_worktree_path(&body.path)?;
    // A cheap bound in characters; `write_worktree_file` measures the bytes.
    if body.content.chars().count() as u64 > MAX_FILE_BYTES {
        return Err(ApiError::bad_request(format!(
            "content must be at most {MAX_FILE_BYTES} characters"
        )));
    }
    if body.expected_hash.chars().count() != 64 {
        return Err(ApiError::bad_request("expectedHash must be 64 characters"));
    }
    let target = target(&state, &wr_id, body.worktree.as_deref()).await?;
    let written = tokio::task::spawn_blocking(move || {
        write_worktree_file(&target.path, &body.path, &body.content, &body.expected_hash)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))??;
    Ok(Json(written))
}

/// File reads open and hash up to the size cap, so they run off the runtime.
async fn read_file_blocking(worktree: PathBuf, path: String) -> ApiResult<WorktreeFile> {
    Ok(
        tokio::task::spawn_blocking(move || read_worktree_file(FsPath::new(&worktree), &path))
            .await
            .map_err(|e| ApiError::internal(e.to_string()))??,
    )
}

/// The user closed the agent tab, which already killed its PTY. Ending its
/// registration here keeps that session from being resumed on the next start,
/// whether or not Claude reported its own end when the tab was killed.
async fn agent_stop_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = uuid_param(&id, "workspace id")?;
    end_workspace_agent_sessions(
        state.db.pool()?,
        id,
        STOPPED_END_REASON,
        Some(&agent_tab_session_key(id)),
    )
    .await?;
    Ok(Json(json!({ "ok": true })))
}
