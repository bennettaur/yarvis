//! What the review UI and agent runs read from a PR's clone, cached by sha.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use uuid::Uuid;

use super::sync::runners_for;
use super::{
    PR_READY, ReviewDeps, ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr, get_review_pr,
    review_clone_path,
};
use crate::AppState;
use crate::features::review_workspaces::cache::strings_size;
use crate::features::review_workspaces::git::{
    ChangedFileWithSizes, FileAtSide, ReviewGit, assert_safe_repo_path, changed_files_between,
    file_diff_between, read_file_at, tree_paths,
};
use crate::features::workspaces::files::MAX_FILE_BYTES;

/// A PR that has been fetched, with what every read of it needs.
#[derive(Clone)]
pub struct ReadyPr {
    pub pr: ReviewWorkspacePr,
    pub clone_path: PathBuf,
    pub runners: ReviewGit,
    pub head_sha: String,
    pub merge_base_sha: String,
}

/// The PR's changed files, `from..to`, cached. Run on the network runner,
/// since on a blobless clone that one diff is what downloads every changed
/// blob.
pub async fn changed_files(
    state: &AppState,
    runners: &ReviewGit,
    clone_path: &Path,
    merge_base_sha: &str,
    head_sha: &str,
) -> ReviewResult<Arc<Vec<ChangedFileWithSizes>>> {
    let key = format!(
        "changed:{}:{merge_base_sha}..{head_sha}",
        clone_path.display()
    );
    Ok(state
        .review_workspaces
        .cache
        .get(
            &key,
            || changed_files_between(runners, clone_path, merge_base_sha, head_sha),
            |files: &Vec<ChangedFileWithSizes>| {
                strings_size(files.iter().map(|f| f.path.as_str())) + files.len() * 64
            },
        )
        .await?)
}

pub async fn require_ready_pr(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
) -> ReviewResult<ReadyPr> {
    let pr = get_review_pr(state.db.pool()?, workspace_id, pr_id).await?;
    ready_from(state, pr, deps).await
}

pub async fn ready_from(
    state: &AppState,
    pr: ReviewWorkspacePr,
    deps: &dyn ReviewDeps,
) -> ReviewResult<ReadyPr> {
    let (Some(head_sha), Some(merge_base_sha)) = (pr.head_sha.clone(), pr.merge_base_sha.clone())
    else {
        return Err(not_ready(&pr));
    };
    if pr.status != PR_READY {
        return Err(not_ready(&pr));
    }
    Ok(ReadyPr {
        clone_path: review_clone_path(state.workspaces.root(), &pr.pr_ref)?,
        runners: runners_for(&pr.pr_ref, deps).await,
        head_sha,
        merge_base_sha,
        pr,
    })
}

fn not_ready(pr: &ReviewWorkspacePr) -> ReviewWorkspaceError {
    ReviewWorkspaceError::conflict(format!("pull request is {}, not ready", pr.status))
}

/// The commits a read answered from, so the client can cache by them too.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFilesRead {
    pub head_sha: String,
    pub merge_base_sha: String,
    pub files: Vec<ChangedFile>,
}

/// A changed file as the list shows it: without the blob sizes.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: crate::features::review_workspaces::git::ChangeStatus,
    pub additions: u64,
    pub deletions: u64,
    pub binary: bool,
}

impl From<&ChangedFileWithSizes> for ChangedFile {
    fn from(f: &ChangedFileWithSizes) -> Self {
        Self {
            path: f.path.clone(),
            old_path: f.old_path.clone(),
            status: f.status,
            additions: f.additions,
            deletions: f.deletions,
            binary: f.binary,
        }
    }
}

pub async fn review_changed_files(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
) -> ReviewResult<ChangedFilesRead> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    let files = changed_files(
        state,
        &ready.runners,
        &ready.clone_path,
        &ready.merge_base_sha,
        &ready.head_sha,
    )
    .await?;
    Ok(ChangedFilesRead {
        files: files.iter().map(ChangedFile::from).collect(),
        head_sha: ready.head_sha,
        merge_base_sha: ready.merge_base_sha,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeRead {
    pub head_sha: String,
    pub paths: Arc<Vec<String>>,
}

pub async fn review_tree(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
) -> ReviewResult<TreeRead> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    let key = format!("tree:{}:{}", ready.clone_path.display(), ready.head_sha);
    let paths = state
        .review_workspaces
        .cache
        .get(
            &key,
            || {
                tree_paths(
                    ready.runners.local.as_ref(),
                    &ready.clone_path,
                    &ready.head_sha,
                )
            },
            |paths: &Vec<String>| strings_size(paths),
        )
        .await?;
    Ok(TreeRead {
        head_sha: ready.head_sha,
        paths,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct FileRead {
    #[serde(flatten)]
    pub file: FileAtSide,
    pub sha: String,
}

/// A file at the PR's head (`head`) or at the merge-base; 404 when that side
/// has no such file.
pub async fn review_file(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    path: &str,
    head_side: bool,
    deps: &dyn ReviewDeps,
) -> ReviewResult<FileRead> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    let sha = if head_side {
        ready.head_sha.clone()
    } else {
        ready.merge_base_sha.clone()
    };
    let Some(file) = cached_file_at(state, &ready, &sha, path, true).await? else {
        let side = if head_side { "head" } else { "base" };
        return Err(ReviewWorkspaceError::not_found(format!(
            "no file at {path} on the {side} side"
        )));
    };
    Ok(FileRead {
        file: file.as_ref().clone(),
        sha,
    })
}

/// A file at `sha`, cached under one key for every reader. With
/// `fetch_missing` off it reads only what the clone already has: a blob it
/// lacks reads as no file, and that answer isn't cached, since a fetching
/// read could still find it.
pub async fn cached_file_at(
    state: &AppState,
    ready: &ReadyPr,
    sha: &str,
    path: &str,
    fetch_missing: bool,
) -> ReviewResult<Option<Arc<FileAtSide>>> {
    assert_safe_repo_path(path)?;
    let key = format!("file:{}:{sha}:{path}", ready.clone_path.display());
    let cache = &state.review_workspaces.cache;
    let read = || {
        read_file_at(
            &ready.runners,
            &ready.clone_path,
            sha,
            path,
            MAX_FILE_BYTES,
            fetch_missing,
        )
    };
    if !fetch_missing && !cache.has(&key) {
        return Ok(read().await?.map(Arc::new));
    }
    let file = cache
        .get(&key, read, |f: &Option<FileAtSide>| {
            f.as_ref().map_or(0, |f| f.content.len()) + 64
        })
        .await?;
    Ok(file.as_ref().clone().map(Arc::new))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFileDiff {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub head_sha: String,
    pub merge_base_sha: String,
    pub patch: String,
    /// Either side is over the size cap, so no patch was computed.
    pub too_large: bool,
}

/// The patch for one changed file. The path has to be one the PR changes,
/// checked against the cached changed-file list, which also says where a
/// renamed file came from and whether either side is too big to diff.
pub async fn review_diff(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    path: &str,
    deps: &dyn ReviewDeps,
) -> ReviewResult<ReviewFileDiff> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    let files = changed_files(
        state,
        &ready.runners,
        &ready.clone_path,
        &ready.merge_base_sha,
        &ready.head_sha,
    )
    .await?;
    let Some(file) = files.iter().find(|f| f.path == path) else {
        return Err(ReviewWorkspaceError::not_found(format!(
            "{path} is not changed in this pull request"
        )));
    };
    let mut diff = ReviewFileDiff {
        path: path.to_string(),
        old_path: file.old_path.clone(),
        head_sha: ready.head_sha.clone(),
        merge_base_sha: ready.merge_base_sha.clone(),
        patch: String::new(),
        too_large: false,
    };
    if file.old_size > MAX_FILE_BYTES || file.new_size > MAX_FILE_BYTES {
        diff.too_large = true;
        return Ok(diff);
    }
    let key = format!(
        "diff:{}:{}..{}:{path}",
        ready.clone_path.display(),
        ready.merge_base_sha,
        ready.head_sha
    );
    let patch = state
        .review_workspaces
        .cache
        .get(
            &key,
            || {
                file_diff_between(
                    ready.runners.local.as_ref(),
                    &ready.clone_path,
                    &ready.merge_base_sha,
                    &ready.head_sha,
                    path,
                    file.old_path.as_deref(),
                )
            },
            |p: &String| p.len() + 64,
        )
        .await?;
    diff.patch = patch.as_ref().clone();
    Ok(diff)
}
