//! Every worktree of a workspace repo's clone that sits inside the workspace
//! folder: the one provisioning cut, and any an agent added beside it.
//!
//! An agent building a stack of pull requests usually gives each branch its
//! own worktree, and the branch the workspace started on is not always a layer
//! of that stack. So the views that read a worktree (files, changes, the
//! stack) can be pointed at any worktree of the repo's clone that sits inside
//! the workspace folder, not only the one the workspace row records.
//!
//! A worktree a client names is only ever matched against a fresh listing,
//! never used as given: the path decides where git runs and where a file is
//! written, so it has to be one git itself reports for this repo, inside this
//! workspace.

use std::path::{Component, Path, PathBuf};

use axum::http::StatusCode;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::{
    GitError, GitRunner, canonical_path, git, list_worktrees, nearest_base_ref, remote_ref,
};
use yarvis_llm::error::redact_secrets;

use crate::error::ApiError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkspaceWorktree {
    pub path: PathBuf,
    /// The branch checked out there, or `None` on a detached HEAD.
    pub branch: Option<String>,
    /// True for the worktree provisioning created, which the workspace row
    /// names.
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRepoWorktrees {
    pub workspace_repo_id: Uuid,
    pub worktrees: Vec<WorkspaceWorktree>,
    /// Why only the primary worktree is listed, when git couldn't be asked.
    pub error: Option<String>,
}

/// What the listing needs from a workspace repo, its repo and its workspace.
#[derive(Debug, Clone, sqlx::FromRow)]
struct WorktreeSource {
    workspace_repo_id: Uuid,
    repo_id: Uuid,
    branch: String,
    base_branch: String,
    worktree_path: String,
    primary_clone_path: String,
    root_path: String,
}

/// Strictly below `root`, not `root` itself.
fn is_inside(path: &Path, root: &Path) -> bool {
    path != root && path.starts_with(root)
}

/// A worktree root inside a `.git` directory would let the editor routes reach
/// that repo's config and hooks, which `resolve_in_worktree` only refuses
/// below the root. The listing comes from `.git/worktrees/*` in the clone,
/// which an agent can write, so it is not trusted to have ruled this out.
fn under_git_dir(path: &Path, root: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|rel| {
        rel.components().any(|c| match c {
            Component::Normal(s) => s.to_string_lossy().eq_ignore_ascii_case(".git"),
            _ => false,
        })
    })
}

/// The repo's worktrees inside the workspace folder, primary first.
///
/// A worktree whose folder is gone is left out: git keeps listing it until
/// the next prune, but it has nothing left to show. A discovered worktree's
/// path is the canonical one its containment was checked on, so a folder
/// swapped for a symlink afterwards doesn't move where the caller ends up.
async fn discover_worktrees(
    runner: &dyn GitRunner,
    source: &WorktreeSource,
) -> Result<Vec<WorkspaceWorktree>, GitError> {
    let root = canonical_path(Path::new(&source.root_path));
    let primary_path = canonical_path(Path::new(&source.worktree_path));
    let entries = list_worktrees(runner, Path::new(&source.primary_clone_path)).await?;

    let canonical: Vec<_> = entries
        .into_iter()
        .map(|e| (canonical_path(&e.path), e.branch))
        .collect();
    let primary_entry = canonical.iter().find(|(path, _)| *path == primary_path);
    let mut found = vec![WorkspaceWorktree {
        path: PathBuf::from(&source.worktree_path),
        // Not "the entry's branch, else the row's": a `None` here is a
        // detached HEAD, which is worth showing, not a missing entry.
        branch: match primary_entry {
            Some((_, branch)) => branch.clone(),
            None => Some(source.branch.clone()),
        },
        primary: true,
    }];
    for (path, branch) in canonical {
        if path == primary_path || !is_inside(&path, &root) {
            continue;
        }
        if under_git_dir(&path, &root) || !path.exists() {
            continue;
        }
        found.push(WorkspaceWorktree {
            path,
            branch,
            primary: false,
        });
    }
    Ok(found)
}

/// The branch checked out in a repo's primary worktree, as git's worktree list
/// reports it. `None` on a detached HEAD, or when git lists no worktree there.
pub async fn checked_out_branch(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    worktree_path: &Path,
) -> Result<Option<String>, GitError> {
    let target = canonical_path(worktree_path);
    Ok(list_worktrees(runner, primary_clone_path)
        .await?
        .into_iter()
        .find(|e| canonical_path(&e.path) == target)
        .and_then(|e| e.branch))
}

/// The clone's worktrees inside `workspace_root` other than the workspace's
/// own, for an archive to remove. Held to the same containment rules as the
/// views' listing, since an agent can write the listing git reads.
pub async fn extra_worktrees(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    workspace_root: &Path,
    primary_worktree_path: &Path,
) -> Result<Vec<PathBuf>, GitError> {
    git(
        runner,
        &["worktree", "prune"],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    let root = canonical_path(workspace_root);
    let primary_path = canonical_path(primary_worktree_path);
    Ok(list_worktrees(runner, primary_clone_path)
        .await?
        .into_iter()
        .map(|e| canonical_path(&e.path))
        .filter(|path| {
            *path != primary_path && is_inside(path, &root) && !under_git_dir(path, &root)
        })
        .collect())
}

fn primary_only(source: &WorktreeSource) -> Vec<WorkspaceWorktree> {
    vec![WorkspaceWorktree {
        path: PathBuf::from(&source.worktree_path),
        branch: Some(source.branch.clone()),
        primary: true,
    }]
}

/// The columns of [`WorktreeSource`], as a macro so the queries stay static strings.
macro_rules! source_columns {
    () => {
        "wr.id AS workspace_repo_id, wr.repo_id, wr.branch, wr.base_branch,
     wr.worktree_path, r.primary_clone_path, w.root_path"
    };
}

/// Every ready repo's worktrees in one workspace, for the right column's
/// picker. One repo's clone failing to answer lists that repo's primary
/// worktree alone rather than failing the rest.
pub async fn list_workspace_worktrees(
    db: &PgPool,
    workspace_id: Uuid,
    runner: &dyn GitRunner,
) -> sqlx::Result<Vec<WorkspaceRepoWorktrees>> {
    let sources: Vec<WorktreeSource> = sqlx::query_as(concat!(
        "SELECT ",
        source_columns!(),
        "
         FROM workspace_repos wr
         JOIN repos r ON r.id = wr.repo_id
         JOIN workspaces w ON w.id = wr.workspace_id
         WHERE wr.workspace_id = $1 AND wr.status = 'ready'
           -- A container build has no worktree on the host.
           AND NOT w.code_in_container
         ORDER BY wr.created_at"
    ))
    .bind(workspace_id)
    .fetch_all(db)
    .await?;

    Ok(
        futures_util::future::join_all(sources.iter().map(|source| async move {
            match discover_worktrees(runner, source).await {
                Ok(worktrees) => WorkspaceRepoWorktrees {
                    workspace_repo_id: source.workspace_repo_id,
                    worktrees,
                    error: None,
                },
                Err(e) => WorkspaceRepoWorktrees {
                    workspace_repo_id: source.workspace_repo_id,
                    worktrees: primary_only(source),
                    error: Some(redact_secrets(&e.to_string())),
                },
            }
        }))
        .await,
    )
}

/// A worktree a request asked for, checked against what git reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorktree {
    pub workspace_repo_id: Uuid,
    pub repo_id: Uuid,
    /// The workspace repo's base branch, which changes are measured from.
    pub base_branch: String,
    pub primary_clone_path: PathBuf,
    /// Git's path, never the caller's.
    pub path: PathBuf,
    pub branch: Option<String>,
    pub primary: bool,
    /// Every worktree of the repo in this workspace, this one included.
    pub all: Vec<WorkspaceWorktree>,
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveWorktreeError {
    #[error("workspace repo not found")]
    RepoNotFound,
    #[error("workspace is being archived")]
    BeingArchived,
    #[error("this build's code lives in its container, not on this Mac")]
    InContainer,
    #[error("worktree not found in this workspace")]
    WorktreeNotFound,
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

impl From<ResolveWorktreeError> for ApiError {
    /// Maps the messages to a status: "not found" is 404, an
    /// archive in progress 409, anything else from git 400.
    fn from(e: ResolveWorktreeError) -> Self {
        match e {
            ResolveWorktreeError::Db(e) => e.into(),
            ResolveWorktreeError::RepoNotFound | ResolveWorktreeError::WorktreeNotFound => {
                ApiError::new(StatusCode::NOT_FOUND, e.to_string())
            }
            ResolveWorktreeError::BeingArchived | ResolveWorktreeError::InContainer => {
                ApiError::conflict(e.to_string())
            }
            ResolveWorktreeError::Git(e) => {
                let message = redact_secrets(&e.to_string());
                let status = if message.contains("not found") {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::BAD_REQUEST
                };
                ApiError::new(status, message)
            }
        }
    }
}

#[derive(sqlx::FromRow)]
struct ResolveRow {
    #[sqlx(flatten)]
    source: WorktreeSource,
    archiving_without_error: bool,
    code_in_container: bool,
}

/// Resolves which worktree of a workspace repo a request means.
///
/// With no `requested` path this is the primary worktree, returned even when
/// the clone can't be listed, so the default views don't depend on
/// `git worktree list` succeeding. A requested path must match a discovered
/// worktree; the path returned is git's, not the caller's.
///
/// A torn-down repo or an archived workspace doesn't resolve: an archived
/// workspace's folder name can be reused by a new one, and its stale repo id
/// must not reach the new workspace's worktrees. A repo whose setup failed
/// still does, since "Ignore and use anyway" leaves it in `error` with a
/// usable worktree.
///
/// A workspace whose archive is still running (`archiving` with no error)
/// doesn't resolve either. Git deletes the worktree file by file, so a diff
/// taken mid-removal lists every removed file as deleted, and once
/// `.gitignore` is gone, everything under `node_modules` as untracked.
/// Computing that can pin the CPU, and the result is stale as soon as the
/// removal finishes. An archive stopped on a dirty worktree still resolves, so
/// the user can see what's dirty.
pub async fn resolve_worktree(
    db: &PgPool,
    workspace_repo_id: Uuid,
    requested: Option<&Path>,
    runner: &dyn GitRunner,
) -> Result<ResolvedWorktree, ResolveWorktreeError> {
    let row: Option<ResolveRow> = sqlx::query_as(concat!(
        "SELECT ",
        source_columns!(),
        ",
                (w.status = 'archiving' AND w.error IS NULL) AS archiving_without_error,
                w.code_in_container
         FROM workspace_repos wr
         JOIN repos r ON r.id = wr.repo_id
         JOIN workspaces w ON w.id = wr.workspace_id
         WHERE wr.id = $1 AND wr.status <> 'removed' AND w.status <> 'archived'"
    ))
    .bind(workspace_repo_id)
    .fetch_optional(db)
    .await?;
    let row = row.ok_or(ResolveWorktreeError::RepoNotFound)?;
    if row.archiving_without_error {
        return Err(ResolveWorktreeError::BeingArchived);
    }
    if row.code_in_container {
        return Err(ResolveWorktreeError::InContainer);
    }
    let source = row.source;

    let all = match discover_worktrees(runner, &source).await {
        Ok(all) => all,
        Err(e) if requested.is_some() => return Err(e.into()),
        Err(_) => primary_only(&source),
    };

    let found = match requested {
        Some(requested) => {
            let target = canonical_path(requested);
            all.iter().find(|w| canonical_path(&w.path) == target)
        }
        None => all.iter().find(|w| w.primary),
    };
    let found = found
        .cloned()
        .ok_or(ResolveWorktreeError::WorktreeNotFound)?;
    Ok(ResolvedWorktree {
        workspace_repo_id: source.workspace_repo_id,
        repo_id: source.repo_id,
        base_branch: source.base_branch,
        primary_clone_path: PathBuf::from(source.primary_clone_path),
        path: found.path,
        branch: found.branch,
        primary: found.primary,
        all,
    })
}

/// The ref a worktree's changes are measured from: the branch of another
/// worktree in this workspace it is stacked on, or the repo's base branch.
pub async fn worktree_diff_base(
    runner: &dyn GitRunner,
    worktree: &ResolvedWorktree,
) -> Result<String, GitError> {
    let candidates: Vec<String> = worktree
        .all
        .iter()
        .filter(|w| w.path != worktree.path && w.branch.is_some() && w.branch != worktree.branch)
        .filter_map(|w| w.branch.as_ref().map(|b| format!("refs/heads/{b}")))
        .collect();
    nearest_base_ref(
        runner,
        &worktree.path,
        &remote_ref(&worktree.base_branch),
        &candidates,
    )
    .await
}
