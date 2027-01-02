//! Cloning and refreshing a PR in the background, and removing its checkout.

use std::path::Path;
use std::sync::Arc;

use uuid::Uuid;
use yarvis_git::{RemoveWorktree, remove_worktree};

use super::reads::changed_files;
use super::{
    PrMeta, ReviewDeps, ReviewResult, ReviewWorkspacePr, assert_worktree_in_workspace, ref_dom_key,
    review_clone_path, review_workspace_dir, safe_message,
};
use crate::AppState;
use crate::features::pr::review_marks::recent_mark_shas;
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::git::{
    HeadSource, PrShas, ReviewGit, ReviewGitOptions, checkout_worktree, ensure_review_clone,
    fetch_pr, prefetch_tree, register_worktree,
};
use crate::features::review_workspaces::progress::{
    ReviewProgressEvent, ReviewRunPhase, RunHandle,
};
use crate::features::review_workspaces::since_review::{
    ensure_commit, pin_reviewed_commit, unpin_reviewed_commits,
};
use crate::features::workspaces::service::assert_safe_branch_name;

/// How many of a PR's latest reviewed commits a sync keeps pinned.
const PINNED_REVIEWS: i64 = 20;

/// The runners for a PR's clone, with the provider credentials as they are
/// now. Reads never need the remote URL (a blob fetch goes to the clone's
/// `origin`) so only a sync resolves it, and only credentials are rebuilt per
/// call.
pub async fn runners_for(pr_ref: &PrRef, deps: &dyn ReviewDeps) -> ReviewGit {
    deps.git(&ReviewGitOptions {
        credentials: deps.credentials_for(pr_ref).await,
        ..ReviewGitOptions::default()
    })
}

fn pr_number(pr_ref: &PrRef) -> i64 {
    match pr_ref {
        PrRef::Github { number, .. } => *number,
        PrRef::Azure { pr_id, .. } => *pr_id,
    }
}

/// Where a PR's head commit is fetched from.
pub fn head_source_for(pr_ref: &PrRef, head_ref: &str, from_fork: bool) -> HeadSource {
    match pr_ref {
        PrRef::Github { number, .. } => HeadSource::Ref(format!("refs/pull/{number}/head")),
        // Azure publishes no head ref for a PR, only the merge preview; the
        // source commit is its second parent. A same-repo branch is fetched
        // directly, since the merge preview is missing while the PR has
        // conflicts.
        PrRef::Azure { pr_id, .. } if from_fork => {
            HeadSource::MergeParent(format!("refs/pull/{pr_id}/merge"))
        }
        PrRef::Azure { .. } => HeadSource::Ref(format!("refs/heads/{head_ref}")),
    }
}

/// Makes sure a reviewed commit is in the clone (fetching it outside the
/// lock, since that is a network call) and pins it under the lock. False when
/// the remote doesn't have it either.
pub async fn keep_reviewed_commit(
    state: &AppState,
    runners: &ReviewGit,
    clone_path: &Path,
    pr_ref: &PrRef,
    sha: &str,
) -> ReviewResult<bool> {
    if !ensure_commit(runners, clone_path, sha).await? {
        return Ok(false);
    }
    let _guard = clone_lock(state, clone_path).await;
    Ok(pin_reviewed_commit(runners, clone_path, &ref_dom_key(pr_ref), sha).await?)
}

pub async fn clone_lock(
    state: &AppState,
    clone_path: &Path,
) -> crate::features::lib::keyed_lock::KeyedLockGuard {
    state
        .review_workspaces
        .clone_lock
        .lock(&clone_path.to_string_lossy())
        .await
}

async fn keep_reviewed_commits(
    state: &AppState,
    runners: &ReviewGit,
    clone_path: &Path,
    pr_ref: &PrRef,
) -> ReviewResult<()> {
    let db = state.db.pool()?;
    for sha in recent_mark_shas(db, pr_ref, PINNED_REVIEWS).await? {
        keep_reviewed_commit(state, runners, clone_path, pr_ref, &sha).await?;
    }
    Ok(())
}

/// Drops the reviewed-commit refs of a PR leaving review, unless another
/// active workspace still has it. Never fails the removal: refs left behind
/// cost a little disk, nothing else.
pub(super) async fn release_reviewed_commits(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    deps: &dyn ReviewDeps,
) {
    if let Err(e) = release(state, pr, deps).await {
        tracing::warn!("[review-workspaces] could not release the reviewed commits: {e}");
    }
}

async fn release(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    deps: &dyn ReviewDeps,
) -> ReviewResult<()> {
    let clone_path = review_clone_path(state.workspaces.root(), &pr.pr_ref)?;
    if !clone_path.join(".git").exists() {
        return Ok(());
    }
    let db = state.db.pool()?;
    let still_reviewed: Option<(Uuid,)> = sqlx::query_as(
        "SELECT p.id FROM review_workspace_prs p \
         JOIN review_workspaces w ON w.id = p.workspace_id \
         WHERE p.ref_key = $1 AND p.id <> $2 AND w.status = 'active' LIMIT 1",
    )
    .bind(&pr.ref_key)
    .bind(pr.id)
    .fetch_optional(db)
    .await?;
    if still_reviewed.is_some() {
        return Ok(());
    }
    let runners = deps.git(&ReviewGitOptions::default());
    let _guard = clone_lock(state, &clone_path).await;
    unpin_reviewed_commits(&runners, &clone_path, &ref_dom_key(&pr.pr_ref)).await?;
    Ok(())
}

/// Starts a clone or refresh of one PR in the background. False when a run
/// for that PR is already in flight (the caller can follow it instead).
pub(super) fn start_sync(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    phase: ReviewRunPhase,
    deps: Arc<dyn ReviewDeps>,
) -> bool {
    let state_for_run = state.clone();
    let pr_for_run = pr.clone();
    state
        .review_workspaces
        .progress
        .start_sync(&pr.id.to_string(), move |run| async move {
            sync_pr(&state_for_run, &pr_for_run, phase, deps.as_ref(), &run).await;
        })
}

async fn set_pr_error(state: &AppState, pr_id: Uuid, status: &str, message: &str) {
    let result = async {
        sqlx::query("UPDATE review_workspace_prs SET status = $2, error = $3 WHERE id = $1")
            .bind(pr_id)
            .bind(status)
            .bind(message)
            .execute(state.db.pool()?)
            .await?;
        Ok::<_, super::ReviewWorkspaceError>(())
    }
    .await;
    if let Err(e) = result {
        tracing::error!("[review-workspaces] failed to record error: {e}");
    }
}

/// Fetches the PR and makes it reviewable, then readies everything behind it.
///
/// A failed clone leaves the row in `error`. A failed refresh leaves it
/// `ready` on the commits it already had, with the reason in `error`: the old
/// checkout is still a coherent thing to review.
async fn sync_pr(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    phase: ReviewRunPhase,
    deps: &dyn ReviewDeps,
    run: &RunHandle,
) {
    run.emit(ReviewProgressEvent::Start { phase });
    let runners = runners_for(&pr.pr_ref, deps).await;
    let fetched = fetch_for_review(state, pr, phase, deps, &runners, run).await;
    let (clone_path, shas) = match fetched {
        Ok(found) => found,
        Err(e) => {
            let message = safe_message(&e);
            let status = if phase == ReviewRunPhase::Refresh {
                super::PR_READY
            } else {
                super::PR_ERROR
            };
            // Emitted before writing: a failing database is a likely way to
            // get here, and the event is what tells a watching view the run
            // is over.
            run.emit(ReviewProgressEvent::Done {
                phase,
                status: status.into(),
                error: Some(message.clone()),
            });
            set_pr_error(state, pr.id, status, &message).await;
            return;
        }
    };

    // Not needed for correctness (a read computes the same thing on demand),
    // so a failure here is only logged. Doing it now is what makes the first
    // files the reviewer opens instant instead of a fetch each.
    run.log("Downloading the changed files");
    if let Err(e) = changed_files(
        state,
        &runners,
        &clone_path,
        &shas.merge_base_sha,
        &shas.head_sha,
    )
    .await
    {
        run.log(format!(
            "Could not prefetch the changed files: {}",
            safe_message(&e)
        ));
    }

    // Where the reviews were is kept now rather than when "since last
    // review" is read, so that read neither fetches nor writes a ref.
    if let Err(e) = keep_reviewed_commits(state, &runners, &clone_path, &pr.pr_ref).await {
        run.log(format!(
            "Could not keep the reviewed commits: {}",
            safe_message(&e)
        ));
    }

    let checkout_error = match check_out(state, pr, &runners, &clone_path, &shas, run).await {
        Ok(()) => {
            let marked = async {
                sqlx::query(
                    "UPDATE review_workspace_prs SET worktree_status = 'ready' WHERE id = $1",
                )
                .bind(pr.id)
                .execute(state.db.pool()?)
                .await?;
                Ok::<_, super::ReviewWorkspaceError>(())
            }
            .await;
            marked
                .err()
                .map(|e| format!("checkout failed: {}", safe_message(&e)))
        }
        Err(e) => Some(format!("checkout failed: {}", safe_message(&e))),
    };
    if let Some(error) = &checkout_error {
        let result = async {
            sqlx::query(
                "UPDATE review_workspace_prs SET worktree_status = 'error', error = $2 WHERE id = $1",
            )
            .bind(pr.id)
            .bind(error)
            .execute(state.db.pool()?)
            .await?;
            Ok::<_, super::ReviewWorkspaceError>(())
        }
        .await;
        if let Err(e) = result {
            tracing::error!("[review-workspaces] failed to record error: {e}");
        }
    }
    run.emit(ReviewProgressEvent::Done {
        phase,
        status: super::PR_READY.into(),
        error: checkout_error,
    });
}

/// Loads the PR, fetches its commits into the clone and marks it ready.
async fn fetch_for_review(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    phase: ReviewRunPhase,
    deps: &dyn ReviewDeps,
    runners: &ReviewGit,
    run: &RunHandle,
) -> ReviewResult<(std::path::PathBuf, PrShas)> {
    let db = state.db.pool()?;
    if phase == ReviewRunPhase::Clone {
        sqlx::query(
            "UPDATE review_workspace_prs SET status = 'cloning', error = NULL WHERE id = $1",
        )
        .bind(pr.id)
        .execute(db)
        .await?;
    }
    let root = state.workspaces.root();
    assert_worktree_in_workspace(root, pr)?;
    let meta: PrMeta = deps.load_pr(&pr.pr_ref).await?;
    // The head branch is checked even for a fork, where it isn't fetched: it
    // is still shown, logged and stored.
    assert_safe_branch_name(&meta.base_ref).map_err(super::ReviewWorkspaceError::internal)?;
    assert_safe_branch_name(&meta.head_ref).map_err(super::ReviewWorkspaceError::internal)?;
    let url = deps.remote_url_for(&pr.pr_ref).await?;
    let clone_path = review_clone_path(root, &pr.pr_ref)?;

    let shas = {
        let _guard = clone_lock(state, &clone_path).await;
        run.log(if clone_path.join(".git").exists() {
            "Using existing clone"
        } else {
            "Cloning (blobless)"
        });
        ensure_review_clone(runners, &url, &clone_path).await?;
        run.log(format!("Fetching {} and {}", meta.head_ref, meta.base_ref));
        fetch_pr(
            runners,
            &clone_path,
            pr_number(&pr.pr_ref),
            &head_source_for(&pr.pr_ref, &meta.head_ref, meta.from_fork),
            &meta.base_ref,
        )
        .await?
    };

    sqlx::query(
        "UPDATE review_workspace_prs SET status = 'ready', error = NULL, title = $2, author = $3, \
           head_ref = $4, base_ref = $5, worktree_status = 'checking-out', head_sha = $6, \
           base_sha = $7, merge_base_sha = $8 \
         WHERE id = $1",
    )
    .bind(pr.id)
    .bind(&meta.title)
    .bind(&meta.author)
    .bind(&meta.head_ref)
    .bind(&meta.base_ref)
    .bind(&shas.head_sha)
    .bind(&shas.base_sha)
    .bind(&shas.merge_base_sha)
    .execute(db)
    .await?;
    run.log(format!(
        "Ready to review at {}",
        shas.head_sha.get(..12).unwrap_or(&shas.head_sha)
    ));
    Ok((clone_path, shas))
}

async fn check_out(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    runners: &ReviewGit,
    clone_path: &Path,
    shas: &PrShas,
    run: &RunHandle,
) -> ReviewResult<()> {
    run.log("Checking out the worktree");
    check_out_at(
        state,
        runners,
        clone_path,
        Path::new(&pr.worktree_path),
        &shas.head_sha,
    )
    .await
}

/// Checks `sha` out in a worktree of its own at `worktree`.
pub async fn check_out_at(
    state: &AppState,
    runners: &ReviewGit,
    clone_path: &Path,
    worktree: &Path,
    sha: &str,
) -> ReviewResult<()> {
    {
        let _guard = clone_lock(state, clone_path).await;
        register_worktree(runners.local.as_ref(), clone_path, worktree, sha).await?;
    }
    // The checkout itself runs without credentials, so whatever the tree
    // needs is downloaded first, in one batch.
    prefetch_tree(runners, clone_path, sha).await?;
    let checkouts = &state.review_workspaces.checkouts;
    checkouts.add(&worktree.to_string_lossy());
    let checked_out = checkout_worktree(runners.local.as_ref(), worktree, sha).await;
    checkouts.add(&worktree.to_string_lossy());
    checked_out?;
    Ok(())
}

/// Removes a PR's worktree. Only ever deletes inside the review workspace's
/// own folder: the row's path is checked to be there, and `remove_worktree`
/// refuses to delete a leftover folder anywhere but directly under the root
/// it is given.
pub async fn remove_pr_worktree(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    deps: &dyn ReviewDeps,
) -> ReviewResult<()> {
    let root = state.workspaces.root();
    assert_worktree_in_workspace(root, pr)?;
    let clone_path = review_clone_path(root, &pr.pr_ref)?;
    let worktree = Path::new(&pr.worktree_path);
    if !clone_path.join(".git").exists() {
        if worktree.exists() {
            return Err(super::ReviewWorkspaceError::internal(format!(
                "{} has no clone to belong to; left in place",
                pr.worktree_path
            )));
        }
        return Ok(());
    }
    let runners = deps.git(&ReviewGitOptions::default());
    let workspace_root = review_workspace_dir(root, pr.workspace_id);
    let _guard = clone_lock(state, &clone_path).await;
    remove_worktree(
        runners.local.as_ref(),
        &clone_path,
        worktree,
        RemoveWorktree {
            force: true,
            workspace_root: &workspace_root,
        },
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_githubs_pull_ref_azures_branch_in_the_same_repo_and_azures_merge_preview_for_a_fork() {
        let github = PrRef::Github {
            owner: "o".into(),
            repo: "r".into(),
            number: 3,
        };
        let azure = PrRef::Azure {
            org: "Org".into(),
            project: "My Project".into(),
            repo: "R&D".into(),
            pr_id: 7,
        };
        assert_eq!(
            head_source_for(&github, "feature", false),
            HeadSource::Ref("refs/pull/3/head".into())
        );
        assert_eq!(
            head_source_for(&azure, "feature/x", false),
            HeadSource::Ref("refs/heads/feature/x".into())
        );
        assert_eq!(
            head_source_for(&azure, "feature/x", true),
            HeadSource::MergeParent("refs/pull/7/merge".into())
        );
    }
}
