//! Creating, listing and archiving review workspaces, and adding, refreshing
//! and removing their PRs.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use sqlx::PgPool;
use uuid::Uuid;

use super::sync::{release_reviewed_commits, remove_pr_worktree, start_sync};
use super::{
    PR_CLONING, PR_PENDING, PR_READY, PrWithoutLog, ReviewDeps, ReviewResult, ReviewWorkspace,
    ReviewWorkspaceDetail, ReviewWorkspaceError, ReviewWorkspacePr, ReviewWorkspaceSummary,
    WORKSPACE_ACTIVE, assert_worktree_in_workspace, ref_dom_key, review_clone_path,
    review_session_files_dir, review_session_folder, review_workspace_dir, safe_message,
};
use crate::AppState;
use crate::features::core::Core;
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::progress::ReviewRunPhase;
use crate::features::workspaces::service::is_unique_violation;

/// Spliced into queries with `AssertSqlSafe`: only this constant ever is.
pub(super) const PR_COLUMNS: &str = "id, workspace_id, ref_key, ref, title, author, head_ref, base_ref, \
     color_index, position, status, error, worktree_path, worktree_status, head_sha, base_sha, \
     merge_base_sha, setup_consent, setup_status, setup_log, added_at, setup_head_sha";

async fn prs_for(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<Vec<ReviewWorkspacePr>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {PR_COLUMNS} FROM review_workspace_prs WHERE workspace_id = $1 ORDER BY position"
    )))
    .bind(workspace_id)
    .fetch_all(db)
    .await
}

pub async fn list_review_workspaces(
    db: &PgPool,
    include_archived: bool,
) -> sqlx::Result<Vec<ReviewWorkspaceSummary>> {
    let rows: Vec<ReviewWorkspace> = sqlx::query_as(
        "SELECT * FROM review_workspaces WHERE $1 OR status <> 'archived' \
         ORDER BY last_opened_at DESC NULLS FIRST, created_at DESC",
    )
    .bind(include_archived)
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = rows.iter().map(|ws| ws.id).collect();
    // The setup log is left out: the list never shows it, and it can be long.
    let columns = PR_COLUMNS.replace("setup_log", "NULL::text AS setup_log");
    let prs: Vec<ReviewWorkspacePr> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {columns} FROM review_workspace_prs WHERE workspace_id = ANY($1) ORDER BY position"
    )))
    .bind(&ids)
    .fetch_all(db)
    .await?;
    let mut by_workspace: HashMap<Uuid, Vec<PrWithoutLog>> = HashMap::new();
    for pr in prs {
        by_workspace
            .entry(pr.workspace_id)
            .or_default()
            .push(PrWithoutLog(pr));
    }
    Ok(rows
        .into_iter()
        .map(|workspace| ReviewWorkspaceSummary {
            prs: by_workspace.remove(&workspace.id).unwrap_or_default(),
            workspace,
        })
        .collect())
}

async fn workspace_row(db: &PgPool, id: Uuid) -> sqlx::Result<Option<ReviewWorkspace>> {
    sqlx::query_as("SELECT * FROM review_workspaces WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

pub async fn get_review_workspace(
    db: &PgPool,
    id: Uuid,
) -> sqlx::Result<Option<ReviewWorkspaceDetail>> {
    let Some(workspace) = workspace_row(db, id).await? else {
        return Ok(None);
    };
    Ok(Some(ReviewWorkspaceDetail {
        prs: prs_for(db, id).await?,
        workspace,
    }))
}

async fn require_workspace(db: &PgPool, id: Uuid) -> ReviewResult<ReviewWorkspaceDetail> {
    get_review_workspace(db, id)
        .await?
        .ok_or_else(|| ReviewWorkspaceError::not_found("review workspace not found"))
}

/// Creates a workspace and starts cloning any PRs it was created with.
pub async fn create_review_workspace(
    state: &AppState,
    name: &str,
    refs: &[PrRef],
    opened_by: Option<&str>,
    deps: &std::sync::Arc<dyn ReviewDeps>,
) -> ReviewResult<ReviewWorkspaceDetail> {
    let db = state.db.pool()?;
    let root = state.workspaces.root();
    // Path checks first, so a bad ref refuses the whole request instead of
    // leaving a workspace holding half of what was asked for.
    for pr_ref in refs {
        review_clone_path(root, pr_ref)?;
    }
    let (id,): (Uuid,) = sqlx::query_as(
        "INSERT INTO review_workspaces (name, opened_by) VALUES ($1, $2) RETURNING id",
    )
    .bind(name)
    .bind(opened_by.unwrap_or("user"))
    .fetch_one(db)
    .await?;
    let mut seen = HashSet::new();
    for pr_ref in refs {
        if !seen.insert(pr_ref.key()) {
            continue;
        }
        add_review_pr(state, id, pr_ref, deps).await?;
    }
    require_workspace(db, id).await
}

pub async fn rename_review_workspace(
    db: &PgPool,
    id: Uuid,
    name: &str,
) -> sqlx::Result<Option<ReviewWorkspaceDetail>> {
    let updated =
        sqlx::query("UPDATE review_workspaces SET name = $2, updated_at = now() WHERE id = $1")
            .bind(id)
            .bind(name)
            .execute(db)
            .await?;
    if updated.rows_affected() == 0 {
        return Ok(None);
    }
    get_review_workspace(db, id).await
}

/// Records that the workspace was opened, which orders the list.
pub async fn touch_review_workspace(
    db: &PgPool,
    id: Uuid,
) -> sqlx::Result<Option<ReviewWorkspaceDetail>> {
    let updated = sqlx::query("UPDATE review_workspaces SET last_opened_at = now() WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    if updated.rows_affected() == 0 {
        return Ok(None);
    }
    get_review_workspace(db, id).await
}

pub async fn require_active_workspace(db: &PgPool, id: Uuid) -> ReviewResult<ReviewWorkspace> {
    let ws = workspace_row(db, id)
        .await?
        .ok_or_else(|| ReviewWorkspaceError::not_found("review workspace not found"))?;
    if ws.status != WORKSPACE_ACTIVE {
        return Err(ReviewWorkspaceError::conflict(format!(
            "review workspace is {}",
            ws.status
        )));
    }
    Ok(ws)
}

/// The lowest colour index not already taken, so a removed PR's colour is reused.
fn lowest_unused_color_index(taken: impl IntoIterator<Item = i32>) -> i32 {
    let used: HashSet<i32> = taken.into_iter().collect();
    (0..).find(|i| !used.contains(i)).unwrap_or(0)
}

/// Adds a PR to a workspace and starts cloning it in the background. Answers
/// with the row as soon as it exists; `GET …/progress` follows the clone.
pub async fn add_review_pr(
    state: &AppState,
    workspace_id: Uuid,
    pr_ref: &PrRef,
    deps: &std::sync::Arc<dyn ReviewDeps>,
) -> ReviewResult<ReviewWorkspacePr> {
    let db = state.db.pool()?;
    require_active_workspace(db, workspace_id).await?;
    let root = state.workspaces.root();
    review_clone_path(root, pr_ref)?;
    let existing = prs_for(db, workspace_id).await?;
    let key = pr_ref.key();
    let duplicate =
        || ReviewWorkspaceError::conflict("this pull request is already in the workspace");
    if existing.iter().any(|pr| pr.ref_key == key) {
        return Err(duplicate());
    }

    let id = Uuid::new_v4();
    // Two refs can flatten to the same folder name (`a-b/c` and `a/b-c`); the
    // second one gets the row id on the end rather than sharing a checkout.
    let mut worktree_path = review_workspace_dir(root, workspace_id)
        .join(ref_dom_key(pr_ref))
        .to_string_lossy()
        .into_owned();
    if existing.iter().any(|pr| pr.worktree_path == worktree_path) {
        worktree_path = format!("{worktree_path}-{}", &id.to_string()[..8]);
    }
    let color = lowest_unused_color_index(existing.iter().map(|pr| pr.color_index));
    let position = existing.iter().map(|pr| pr.position + 1).max().unwrap_or(0);

    let inserted = sqlx::query_as::<_, ReviewWorkspacePr>(sqlx::AssertSqlSafe(format!(
        "INSERT INTO review_workspace_prs \
           (id, workspace_id, ref_key, ref, color_index, position, worktree_path) \
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING {PR_COLUMNS}"
    )))
    .bind(id)
    .bind(workspace_id)
    .bind(&key)
    .bind(sqlx::types::Json(pr_ref))
    .bind(color)
    .bind(position)
    .bind(&worktree_path)
    .fetch_one(db)
    .await;
    let row = match inserted {
        Ok(row) => row,
        Err(e) if is_unique_violation(&e) => return Err(duplicate()),
        Err(e) => return Err(e.into()),
    };
    start_sync(state, &row, ReviewRunPhase::Clone, deps.clone());
    Ok(row)
}

pub async fn get_review_pr(
    db: &PgPool,
    workspace_id: Uuid,
    pr_id: Uuid,
) -> ReviewResult<ReviewWorkspacePr> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {PR_COLUMNS} FROM review_workspace_prs WHERE id = $1 AND workspace_id = $2"
    )))
    .bind(pr_id)
    .bind(workspace_id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| ReviewWorkspaceError::not_found("pull request not found"))
}

pub(super) async fn pr_by_id(db: &PgPool, pr_id: Uuid) -> sqlx::Result<Option<ReviewWorkspacePr>> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {PR_COLUMNS} FROM review_workspace_prs WHERE id = $1"
    )))
    .bind(pr_id)
    .fetch_optional(db)
    .await
}

fn is_syncing_status(status: &str) -> bool {
    status == PR_PENDING || status == PR_CLONING
}

/// Restarts a clone that a server restart interrupted. A row left `pending`
/// or `cloning` with no run in flight has nobody working on it; following its
/// progress is what notices. Never for a workspace being archived or
/// archived: that would recreate the worktree the archive is removing.
pub async fn resume_if_stalled(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    deps: &std::sync::Arc<dyn ReviewDeps>,
) -> ReviewResult<()> {
    let progress = &state.review_workspaces.progress;
    if !is_syncing_status(&pr.status) || progress.is_running(&pr.id.to_string()) {
        return Ok(());
    }
    // Checked again under the lock removals take, so a PR removed in the
    // meantime isn't cloned again.
    let _guard = state
        .review_workspaces
        .workspace_lock
        .lock(&pr.workspace_id.to_string())
        .await;
    let db = state.db.pool()?;
    let Some(row) = pr_by_id(db, pr.id).await? else {
        return Ok(());
    };
    if !is_syncing_status(&row.status) || progress.is_running(&row.id.to_string()) {
        return Ok(());
    }
    let active = workspace_row(db, row.workspace_id)
        .await?
        .is_some_and(|ws| ws.status == WORKSPACE_ACTIVE);
    if active {
        start_sync(state, &row, ReviewRunPhase::Clone, deps.clone());
    }
    Ok(())
}

/// Fetches the PR's current head and moves its worktree there. Started under
/// the workspace's lock, so a removal either sees the run and refuses, or has
/// deleted the PR before it can start.
pub async fn refresh_review_pr(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &std::sync::Arc<dyn ReviewDeps>,
) -> ReviewResult<ReviewWorkspacePr> {
    let _guard = state
        .review_workspaces
        .workspace_lock
        .lock(&workspace_id.to_string())
        .await;
    start_refresh(state, workspace_id, pr_id, deps).await
}

/// [`refresh_review_pr`] when the user didn't ask for it: refused while they
/// have a terminal open in the checkout, since the checkout is by force and
/// would throw away their edits. Checked under the lock a terminal opens
/// under, so one can't open in between.
pub async fn refresh_review_pr_unasked(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &std::sync::Arc<dyn ReviewDeps>,
) -> ReviewResult<ReviewWorkspacePr> {
    let _guard = state
        .review_workspaces
        .workspace_lock
        .lock(&workspace_id.to_string())
        .await;
    if Core::new(state).review_shell_is_running(pr_id) {
        return Err(ReviewWorkspaceError::conflict(
            "a terminal is open in this pull request's checkout",
        ));
    }
    start_refresh(state, workspace_id, pr_id, deps).await
}

/// The caller holds the workspace's lock.
async fn start_refresh(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &std::sync::Arc<dyn ReviewDeps>,
) -> ReviewResult<ReviewWorkspacePr> {
    let db = state.db.pool()?;
    require_active_workspace(db, workspace_id).await?;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    let phase = if pr.status == PR_READY {
        ReviewRunPhase::Refresh
    } else {
        ReviewRunPhase::Clone
    };
    if !start_sync(state, &pr, phase, deps.clone()) {
        return Err(ReviewWorkspaceError::conflict(
            "this pull request is already being updated",
        ));
    }
    Ok(pr)
}

/// Ends the workspace's Ask Claude session before a checkout it reads goes.
/// A failure is logged, not returned: the removal the user asked for still
/// happens, and the session just loses the folder. True when the session is
/// known to be over: ended, or there was none to end.
async fn end_claude_session_quietly(deps: &dyn ReviewDeps, workspace_id: Uuid) -> bool {
    match deps.end_claude_session(workspace_id).await {
        Ok(()) => true,
        Err(e) => {
            tracing::error!("[review-workspaces] could not end the Claude Code session: {e}");
            false
        }
    }
}

/// Ends the user's terminal in the PR's checkout before the checkout goes. A
/// failure is logged, not returned, as for the Ask Claude session.
async fn end_shell_quietly(state: &AppState, pr_id: Uuid) {
    if let Err(e) = Core::new(state).kill_review_shell(pr_id).await {
        tracing::error!("[review-workspaces] could not end the checkout's terminal: {e}");
    }
}

pub async fn remove_review_pr(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &std::sync::Arc<dyn ReviewDeps>,
) -> ReviewResult<()> {
    let root = state.workspaces.root();
    let progress = &state.review_workspaces.progress;
    // Read and checked under the lock refreshes start under, so a refresh is
    // either running here and refused, or starts after the PR is gone.
    let pr = {
        let _guard = state
            .review_workspaces
            .workspace_lock
            .lock(&workspace_id.to_string())
            .await;
        let db = state.db.pool()?;
        let pr = get_review_pr(db, workspace_id, pr_id).await?;
        if progress.is_running(&pr.id.to_string()) {
            return Err(ReviewWorkspaceError::conflict(
                "this pull request is still being updated",
            ));
        }
        // Refused before the session is ended, so a refusal leaves it running.
        assert_worktree_in_workspace(root, &pr)?;
        end_claude_session_quietly(deps.as_ref(), workspace_id).await;
        end_shell_quietly(state, pr.id).await;
        remove_pr_worktree(state, &pr, deps.as_ref()).await?;
        release_reviewed_commits(state, &pr, deps.as_ref()).await;
        sqlx::query("DELETE FROM review_workspace_prs WHERE id = $1")
            .bind(pr.id)
            .execute(db)
            .await?;
        pr
    };
    progress.forget_runs(&pr.id.to_string());
    Ok(())
}

/// Marks the workspace archiving and removes its worktrees in the background,
/// after any run in flight for each PR has finished. Clones stay for the next
/// review of the same repo. Anything that couldn't be removed is recorded in
/// `error` and the workspace still ends `archived`.
pub async fn archive_review_workspace(
    state: &AppState,
    id: Uuid,
    deps: &std::sync::Arc<dyn ReviewDeps>,
) -> ReviewResult<ReviewWorkspaceDetail> {
    let db = state.db.pool()?.clone();
    // Conditional, so of two archives racing only one gets the row back and
    // goes on to remove anything. Under the workspace's lock, so a start
    // either finishes before the claim, and the session it started is ended
    // below, or runs after it and sees the workspace archiving.
    let (claimed, session_ended) = {
        let _guard = state
            .review_workspaces
            .workspace_lock
            .lock(&id.to_string())
            .await;
        let claimed = sqlx::query(
            "UPDATE review_workspaces SET status = 'archiving', updated_at = now() \
             WHERE id = $1 AND status = 'active'",
        )
        .bind(id)
        .execute(&db)
        .await?
        .rows_affected()
            > 0;
        let ended = claimed && end_claude_session_quietly(deps.as_ref(), id).await;
        (claimed, ended)
    };
    if !claimed {
        let ws = require_workspace(&db, id).await?;
        return Err(ReviewWorkspaceError::conflict(format!(
            "review workspace is already {}",
            ws.workspace.status
        )));
    }
    let ws = require_workspace(&db, id).await?;

    let state = state.clone();
    let deps = deps.clone();
    let prs = ws.prs.clone();
    tokio::spawn(async move {
        let root = state.workspaces.root().to_path_buf();
        let progress = state.review_workspaces.progress.clone();
        let mut failures = Vec::new();
        for pr in &prs {
            let key = pr.id.to_string();
            progress.when_idle(&key).await;
            progress.forget_runs(&key);
            end_shell_quietly(&state, pr.id).await;
            match remove_pr_worktree(&state, pr, deps.as_ref()).await {
                Ok(()) => release_reviewed_commits(&state, pr, deps.as_ref()).await,
                Err(e) => failures.push(safe_message(&e)),
            }
        }
        if session_ended {
            // The session ended above, and its sandbox couldn't write to either folder.
            for dir in [
                review_session_files_dir(&root, id),
                review_session_folder(&root, id),
            ] {
                if let Err(e) = remove_dir_all_if_present(&dir) {
                    failures.push(safe_message(&e));
                }
            }
        } else {
            // A session that may still be running keeps the settings file it reads.
            failures
                .push("the Claude Code session couldn't be ended, so its folders were kept".into());
        }
        // Only removes an empty folder; anything left in it is what a failure
        // above kept, and is already reported.
        let _ = std::fs::remove_dir(review_workspace_dir(&root, id));
        let error = (!failures.is_empty()).then(|| failures.join("; "));
        let result = sqlx::query(
            "UPDATE review_workspaces SET status = 'archived', error = $2, updated_at = now() \
             WHERE id = $1",
        )
        .bind(id)
        .bind(error)
        .execute(&db)
        .await;
        if let Err(e) = result {
            tracing::error!("[review-workspaces] archive failed: {e}");
        }
    });

    Ok(ws)
}

fn remove_dir_all_if_present(dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}
