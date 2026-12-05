//! Self-review comments on a workspace's own diffs.
//! Ported from `sidecar/src/workspaces/reviewComments.ts`.
//!
//! These are local notes a reviewer leaves on their own changed lines before
//! the work is published, so the feedback never lands on a PR for other people
//! to read and go stale. Every comment is scoped to a workspace repo, and the
//! workspace is the unit both the list and the teardown work in: a comment
//! outlives neither its repo (FK cascade) nor its workspace's archival.

use std::path::Path as FsPath;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_git::GitRunner;
use yarvis_git::repo::head_commit;

use super::files::has_control_characters;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::{json_body, parse_uuid};

/// Who wrote a comment. A `user` body goes to an agent unfenced, since the
/// user wrote it; anything else is fenced there and kept out of the event log.
pub const REVIEW_COMMENT_SOURCES: [&str; 2] = ["user", "verification"];

/// Longest comment body, like the other free text we persist.
const MAX_BODY_CHARS: usize = 16_384;

/// Longest path a comment can be filed under.
const MAX_PATH_CHARS: usize = 1_024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ReviewComment {
    pub id: Uuid,
    pub workspace_repo_id: Uuid,
    /// Relative to the comment's worktree.
    pub path: String,
    pub start_line: i32,
    pub end_line: i32,
    /// The worktree's HEAD when the comment was written; `None` before the
    /// branch's first commit or when git couldn't answer.
    pub commit_sha: Option<String>,
    pub body: String,
    pub resolved_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub source: String,
}

/// A review comment with the repo and worktree it was left in, for an agent
/// working from the workspace root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct LocatedReviewComment {
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub comment: ReviewComment,
    pub repo_name: String,
    pub worktree_path: String,
}

#[derive(Debug, Clone)]
pub struct CreateReviewCommentInput {
    pub workspace_repo_id: Uuid,
    pub path: String,
    pub start_line: i32,
    pub end_line: i32,
    pub body: String,
    /// `user` when `None`.
    pub source: Option<String>,
}

/// The columns of [`ReviewComment`], as a macro so the queries stay static strings.
macro_rules! columns {
    () => {
        "c.id, c.workspace_repo_id, c.path, c.start_line, c.end_line, \
         c.commit_sha, c.body, c.resolved_at, c.created_at, c.updated_at, c.source"
    };
}

/// Every review comment in a workspace, oldest first. Ordered by creation
/// rather than by file, so the list reads in the order the reviewer wrote it.
pub async fn list_review_comments(
    db: &PgPool,
    workspace_id: Uuid,
) -> sqlx::Result<Vec<ReviewComment>> {
    sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM workspace_review_comments c
         JOIN workspace_repos wr ON wr.id = c.workspace_repo_id
         WHERE wr.workspace_id = $1
         ORDER BY c.created_at, c.id"
    ))
    .bind(workspace_id)
    .fetch_all(db)
    .await
}

/// Every review comment in a workspace with where its file lives, oldest
/// first. A comment's `path` is relative to its worktree, so an agent working
/// from the workspace root needs the worktree to open the file.
pub async fn list_located_review_comments(
    db: &PgPool,
    workspace_id: Uuid,
) -> sqlx::Result<Vec<LocatedReviewComment>> {
    sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        ", r.name AS repo_name, wr.worktree_path
         FROM workspace_review_comments c
         JOIN workspace_repos wr ON wr.id = c.workspace_repo_id
         JOIN repos r ON r.id = wr.repo_id
         WHERE wr.workspace_id = $1
         ORDER BY c.created_at, c.id"
    ))
    .bind(workspace_id)
    .fetch_all(db)
    .await
}

/// Records a comment against a file's line range and the worktree's current
/// HEAD. `None` when the repo isn't part of this workspace, so a caller can't
/// reach another workspace's worktree by guessing an id. The range is taken as
/// given: the route is what rejects a backwards one.
pub async fn create_review_comment(
    db: &PgPool,
    workspace_id: Uuid,
    input: CreateReviewCommentInput,
    runner: &dyn GitRunner,
) -> sqlx::Result<Option<ReviewComment>> {
    let worktree: Option<String> = sqlx::query_scalar(
        "SELECT worktree_path FROM workspace_repos WHERE id = $1 AND workspace_id = $2",
    )
    .bind(input.workspace_repo_id)
    .bind(workspace_id)
    .fetch_optional(db)
    .await?;
    let Some(worktree) = worktree else {
        return Ok(None);
    };
    // The sha is provenance, not a requirement: a torn-down worktree or a git
    // that fails shouldn't cost the reviewer their note.
    let commit_sha = head_commit(runner, FsPath::new(&worktree))
        .await
        .ok()
        .flatten();
    let source = input.source.unwrap_or_else(|| "user".into());
    let comment: ReviewComment = sqlx::query_as(concat!(
        "INSERT INTO workspace_review_comments AS c
           (workspace_repo_id, path, start_line, end_line, commit_sha, body, source)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING ",
        columns!()
    ))
    .bind(input.workspace_repo_id)
    .bind(&input.path)
    .bind(input.start_line)
    .bind(input.end_line)
    .bind(commit_sha)
    .bind(&input.body)
    .bind(&source)
    .fetch_one(db)
    .await?;
    if comment.source == "user" {
        // The reviewer's own words about their in-flight work, so unlike a
        // session instruction it is safe to keep: it is what makes "what was I
        // worried about in this workspace" answerable later.
        emit_event(
            db,
            NewEvent {
                source: Some("workspaces"),
                payload: Some(json!({
                    "workspaceId": workspace_id,
                    "path": input.path,
                    "body": input.body,
                })),
                ..NewEvent::new(EventType::WorkspaceCommentAdded)
            },
        )
        .await;
    }
    Ok(Some(comment))
}

/// Marks a comment resolved or reopens it. `None` if it isn't this
/// workspace's comment.
pub async fn update_review_comment(
    db: &PgPool,
    workspace_id: Uuid,
    comment_id: Uuid,
    resolved: bool,
) -> sqlx::Result<Option<ReviewComment>> {
    sqlx::query_as(concat!(
        "UPDATE workspace_review_comments AS c
         SET resolved_at = CASE WHEN $3 THEN now() END, updated_at = now()
         FROM workspace_repos wr
         WHERE c.id = $1 AND wr.id = c.workspace_repo_id AND wr.workspace_id = $2
         RETURNING ",
        columns!()
    ))
    .bind(comment_id)
    .bind(workspace_id)
    .bind(resolved)
    .fetch_optional(db)
    .await
}

/// Deletes one comment. False if it isn't this workspace's comment.
pub async fn delete_review_comment(
    db: &PgPool,
    workspace_id: Uuid,
    comment_id: Uuid,
) -> sqlx::Result<bool> {
    let deleted = sqlx::query(
        "DELETE FROM workspace_review_comments c
         USING workspace_repos wr
         WHERE c.id = $1 AND wr.id = c.workspace_repo_id AND wr.workspace_id = $2",
    )
    .bind(comment_id)
    .bind(workspace_id)
    .execute(db)
    .await?;
    Ok(deleted.rows_affected() > 0)
}

/// Drops every review comment in a workspace. Called when the workspace is
/// archived: the notes were scaffolding for finished work, and the worktree
/// they point into is gone.
pub async fn delete_workspace_review_comments(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM workspace_review_comments c
         USING workspace_repos wr
         WHERE wr.id = c.workspace_repo_id AND wr.workspace_id = $1",
    )
    .bind(workspace_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Checks the path a comment is filed under. It is stored and later put into
/// the text the user copies for an agent, so it is held to a relative path on
/// one line: an absolute path or a `..` segment points outside the worktree,
/// and a control character could forge a line of that copied text.
pub fn check_worktree_path(path: &str) -> ApiResult<()> {
    let chars = path.chars().count();
    if chars == 0 || chars > MAX_PATH_CHARS {
        return Err(ApiError::bad_request(format!(
            "path must be 1 to {MAX_PATH_CHARS} characters"
        )));
    }
    if path.starts_with('/') {
        return Err(ApiError::bad_request(
            "path must be relative to the worktree",
        ));
    }
    if path.split('/').any(|s| s == "..") {
        return Err(ApiError::bad_request("path must not escape the worktree"));
    }
    if has_control_characters(path) {
        return Err(ApiError::bad_request(
            "path must not contain control characters",
        ));
    }
    Ok(())
}

/// Local self-review comments, under `/api/workspaces`. They stay on this
/// machine: nothing here talks to a PR provider.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/{id}/review-comments", get(list_route).post(create_route))
        .route(
            "/{id}/review-comments/{comment_id}",
            patch(update_route).delete(delete_route),
        )
}

/// Both ids land in a uuid column, so a malformed one is a 400 here rather
/// than a database type error.
fn uuid_param(raw: &str, what: &str) -> ApiResult<Uuid> {
    parse_uuid(raw).ok_or_else(|| ApiError::bad_request(format!("invalid {what}")))
}

async fn list_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<ReviewComment>>> {
    let id = uuid_param(&id, "workspace id")?;
    Ok(Json(list_review_comments(state.db.pool()?, id).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    workspace_repo_id: String,
    path: String,
    start_line: i64,
    end_line: i64,
    body: String,
    source: Option<String>,
}

impl CreateBody {
    fn into_input(self) -> ApiResult<CreateReviewCommentInput> {
        let workspace_repo_id = uuid_param(&self.workspace_repo_id, "workspaceRepoId")?;
        check_worktree_path(&self.path)?;
        // 1-based right-hand (new file) line numbers, as the diff renders them.
        let line = |n: i64| {
            i32::try_from(n)
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| ApiError::bad_request("line numbers must be positive integers"))
        };
        let (start_line, end_line) = (line(self.start_line)?, line(self.end_line)?);
        if start_line > end_line {
            return Err(ApiError::bad_request("startLine must not be after endLine"));
        }
        let chars = self.body.chars().count();
        if chars == 0 || chars > MAX_BODY_CHARS {
            return Err(ApiError::bad_request(format!(
                "body must be 1 to {MAX_BODY_CHARS} characters"
            )));
        }
        if let Some(source) = &self.source
            && !REVIEW_COMMENT_SOURCES.contains(&source.as_str())
        {
            return Err(ApiError::bad_request(format!("unknown source: {source}")));
        }
        Ok(CreateReviewCommentInput {
            workspace_repo_id,
            path: self.path,
            start_line,
            end_line,
            body: self.body,
            source: self.source,
        })
    }
}

async fn create_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<ReviewComment>)> {
    let id = uuid_param(&id, "workspace id")?;
    let input = json_body::<CreateBody>(&body)?.into_input()?;
    let comment = create_review_comment(state.db.pool()?, id, input, state.workspaces.git())
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "workspace repo not found"))?;
    Ok((StatusCode::CREATED, Json(comment)))
}

/// Only the resolved flag: a note is short enough to delete and rewrite, and
/// an editable body would have to answer what happens to the commit it was
/// stamped against.
#[derive(Deserialize)]
struct UpdateBody {
    resolved: bool,
}

async fn update_route(
    State(state): State<AppState>,
    Path((id, comment_id)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<ReviewComment>> {
    let (id, comment_id) = (uuid_param(&id, "id")?, uuid_param(&comment_id, "id")?);
    let UpdateBody { resolved } = json_body(&body)?;
    update_review_comment(state.db.pool()?, id, comment_id, resolved)
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not found"))
}

async fn delete_route(
    State(state): State<AppState>,
    Path((id, comment_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (id, comment_id) = (uuid_param(&id, "id")?, uuid_param(&comment_id, "id")?);
    if !delete_review_comment(state.db.pool()?, id, comment_id).await? {
        return Err(ApiError::new(StatusCode::NOT_FOUND, "not found"));
    }
    Ok(Json(json!({ "ok": true })))
}
