//! Checking out a coding session's own commit for a review before it has a
//! PR. It uses the review clone and a detached worktree like a PR does, so the
//! agents read a fixed copy while the session goes on editing. No row stands
//! for it: the ref in the clone and the folder are all there is to remove.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_git::{GitError, RemoveWorktree, git, remove_worktree};

use super::sync::{clone_lock, remove_pr_worktree, runners_for};
use super::{
    PR_READY, ReviewDeps, ReviewResult, ReviewWorkspacePr, WORKTREE_READY, review_clone_path,
    review_workspace_dir,
};
use crate::AppState;
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::git::{
    ReviewGit, ReviewGitOptions, checkout_worktree, drop_draft, ensure_review_clone, fetch_draft,
    prefetch_tree, register_worktree,
};
use crate::features::review_workspaces::verification::VERIFICATION_RUN_KIND;

/// A draft's worktree folder, inside a review workspace folder of its own.
const DRAFT_FOLDER: &str = "draft";
const DRAFT_REFS: &str = "refs/yarvis-review/draft-";

/// How old a checkout no run was recorded for has to be before a sweep takes
/// it, since another instance may still be starting its runs.
const ORPHAN_AGE: Duration = Duration::from_secs(60 * 60);

/// A commit to review, and where it is now.
#[derive(Debug, Clone)]
pub struct DraftCommit {
    /// The repo, as a PR ref numbered 0.
    pub pr_ref: PrRef,
    pub ref_key: String,
    pub title: String,
    pub head_ref: String,
    pub base_ref: String,
    pub head_sha: String,
    /// The clone the session's worktree belongs to.
    pub source_clone: PathBuf,
}

/// Checks the commit out under `id`, as the ready review PR its runs read.
/// Nothing is left behind when it fails.
pub async fn check_out_draft(
    state: &AppState,
    deps: &dyn ReviewDeps,
    id: Uuid,
    commit: &DraftCommit,
) -> ReviewResult<ReviewWorkspacePr> {
    let worktree = review_workspace_dir(state.workspaces.root(), id).join(DRAFT_FOLDER);
    let mut pr = ReviewWorkspacePr {
        id,
        workspace_id: id,
        ref_key: commit.ref_key.clone(),
        pr_ref: commit.pr_ref.clone(),
        title: commit.title.clone(),
        author: None,
        head_ref: Some(commit.head_ref.clone()),
        base_ref: Some(commit.base_ref.clone()),
        color_index: 0,
        position: 0,
        status: PR_READY.into(),
        error: None,
        worktree_path: worktree.to_string_lossy().into_owned(),
        worktree_status: WORKTREE_READY.into(),
        head_sha: Some(commit.head_sha.clone()),
        base_sha: None,
        merge_base_sha: None,
        setup_consent: None,
        setup_status: None,
        setup_log: None,
        added_at: Timestamp::now(),
        setup_head_sha: None,
    };
    match fetch_and_check_out(state, deps, id, commit, &worktree).await {
        Ok((base_sha, merge_base_sha)) => {
            pr.base_sha = Some(base_sha);
            pr.merge_base_sha = Some(merge_base_sha);
            Ok(pr)
        }
        Err(e) => {
            remove_draft(state, deps, &pr).await;
            Err(e)
        }
    }
}

async fn fetch_and_check_out(
    state: &AppState,
    deps: &dyn ReviewDeps,
    id: Uuid,
    commit: &DraftCommit,
    worktree: &Path,
) -> ReviewResult<(String, String)> {
    let clone_path = review_clone_path(state.workspaces.root(), &commit.pr_ref)?;
    let url = deps.remote_url_for(&commit.pr_ref).await?;
    let runners = runners_for(&commit.pr_ref, deps).await;
    let shas = {
        let _guard = clone_lock(state, &clone_path).await;
        ensure_review_clone(&runners, &url, &clone_path).await?;
        let shas = fetch_draft(
            &runners,
            &clone_path,
            &commit.source_clone,
            id,
            &commit.head_sha,
            &commit.base_ref,
        )
        .await?;
        register_worktree(
            runners.local.as_ref(),
            &clone_path,
            worktree,
            &shas.head_sha,
        )
        .await?;
        shas
    };
    prefetch_tree(&runners, &clone_path, &shas.head_sha).await?;
    checkout_worktree(runners.local.as_ref(), worktree, &shas.head_sha).await?;
    Ok((shas.base_sha, shas.merge_base_sha))
}

/// Removes a draft's checkout and lets its commit go. A failure is only
/// logged: the next start's sweep tries again.
pub async fn remove_draft(state: &AppState, deps: &dyn ReviewDeps, pr: &ReviewWorkspacePr) {
    if let Err(e) = remove_pr_worktree(state, pr, deps).await {
        tracing::error!("[session-review] could not remove a checkout: {e}");
        return;
    }
    let _ = tokio::fs::remove_dir(review_workspace_dir(
        state.workspaces.root(),
        pr.workspace_id,
    ))
    .await;
    let Ok(clone_path) = review_clone_path(state.workspaces.root(), &pr.pr_ref) else {
        return;
    };
    if !clone_path.join(".git").exists() {
        return;
    }
    let runners = deps.git(&ReviewGitOptions::default());
    let _guard = clone_lock(state, &clone_path).await;
    if let Err(e) = drop_draft(&runners, &clone_path, pr.workspace_id).await {
        tracing::error!("[session-review] could not drop a draft's ref: {e}");
    }
}

/// Removes the checkouts no review is using any more, which a server that
/// stopped partway left behind. Each has a ref in its clone, so the clones are
/// asked rather than the folders. Runs after interrupted runs are marked
/// failed; another instance's live runs still count as running.
pub async fn sweep_drafts(state: &AppState) -> Result<usize, String> {
    let deps = super::review_deps(state);
    let runners = deps.git(&ReviewGitOptions::default());
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let root = state.workspaces.root();
    let mut removed = 0;
    for clone_path in review_clones(&root.join(".review-repos")) {
        let drafts = drafts_in(&runners, &clone_path)
            .await
            .map_err(|e| e.to_string())?;
        for id in drafts {
            if state.review_workspaces.session_reviews.has_checkout(id) {
                continue;
            }
            let runs: Vec<(String,)> = sqlx::query_as(
                "SELECT DISTINCT status FROM agent_runs WHERE kind = $1 AND meta->>'workspaceId' = $2",
            )
            .bind(VERIFICATION_RUN_KIND)
            .bind(id.to_string())
            .fetch_all(db)
            .await
            .map_err(|e| e.to_string())?;
            let folder = review_workspace_dir(root, id);
            if runs.iter().any(|(status,)| status == "running")
                || (runs.is_empty() && is_recent(&folder))
            {
                continue;
            }
            let _guard = clone_lock(state, &clone_path).await;
            let outcome = async {
                remove_worktree(
                    runners.local.as_ref(),
                    &clone_path,
                    &folder.join(DRAFT_FOLDER),
                    RemoveWorktree {
                        force: true,
                        workspace_root: &folder,
                    },
                )
                .await?;
                let _ = tokio::fs::remove_dir(&folder).await;
                drop_draft(&runners, &clone_path, id).await
            }
            .await;
            match outcome {
                Ok(()) => removed += 1,
                Err(e) => tracing::error!("[session-review] could not remove a checkout: {e}"),
            }
        }
    }
    Ok(removed)
}

fn is_recent(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder)
        .and_then(|m| m.modified())
        .is_ok_and(|at| SystemTime::now().duration_since(at).unwrap_or_default() < ORPHAN_AGE)
}

/// Every review clone, at `<provider>/<owner…>/<repo>` under `folder`.
fn review_clones(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![(folder.to_path_buf(), 0)];
    while let Some((dir, depth)) = pending.pop() {
        if dir.join(".git").exists() {
            found.push(dir);
            continue;
        }
        if depth == 4 {
            continue;
        }
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                pending.push((entry.path(), depth + 1));
            }
        }
    }
    found
}

async fn drafts_in(runners: &ReviewGit, clone_path: &Path) -> Result<Vec<Uuid>, GitError> {
    let refs = git(
        runners.local.as_ref(),
        &["for-each-ref", "--format=%(refname)", "refs/yarvis-review/"],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    Ok(refs
        .lines()
        .filter_map(|name| {
            name.strip_prefix(DRAFT_REFS)?
                .strip_suffix("/head")?
                .parse()
                .ok()
        })
        .collect())
}
