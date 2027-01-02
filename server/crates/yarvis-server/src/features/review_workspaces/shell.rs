//! The user's own terminal in one PR's checkout, for fixing its setup by hand.
//!
//! It is a plain shell with nothing confining it, in code the PR's author
//! wrote, so the clients warn before opening one and only they can:
//! `pty_start_review_shell` needs the `terminal` scope, and no agent tool or
//! `Core` method starts one or types into it. This module only says which
//! folder it opens in.

use uuid::Uuid;

use super::claude_session::real_folder;
use super::service::{
    ReviewResult, ReviewWorkspaceError, assert_worktree_in_workspace, get_review_pr,
    require_active_workspace,
};
use crate::AppState;
use crate::features::lib::keyed_lock::KeyedLockGuard;

/// A PR's checkout, kept from being removed until this is dropped.
pub struct LockedCheckout {
    pub path: String,
    _guard: KeyedLockGuard,
}

/// The PR's checkout as the server recorded it. Holds the workspace's lock, so
/// a terminal can't start between a removal ending the old one and deleting
/// the folder.
pub async fn lock_checkout(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
) -> ReviewResult<LockedCheckout> {
    let guard = state
        .review_workspaces
        .workspace_lock
        .lock(&workspace_id.to_string())
        .await;
    let db = state.db.pool()?;
    require_active_workspace(db, workspace_id).await?;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    if !pr.is_checked_out() {
        return Err(ReviewWorkspaceError::conflict(
            "this pull request isn't checked out yet",
        ));
    }
    // A refresh fetches before it marks the checkout as moving, and then
    // checks out by force, which would throw away edits made here meanwhile.
    if state
        .review_workspaces
        .progress
        .is_syncing(&pr.id.to_string())
    {
        return Err(ReviewWorkspaceError::conflict(
            "this pull request is still being updated",
        ));
    }
    assert_worktree_in_workspace(state.workspaces.root(), &pr)?;
    Ok(LockedCheckout {
        path: real_folder(std::path::Path::new(&pr.worktree_path))?,
        _guard: guard,
    })
}
