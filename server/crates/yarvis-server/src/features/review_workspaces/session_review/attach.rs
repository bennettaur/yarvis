//! Giving a newly linked PR the report its session already had, or starting
//! one when there is none.

use std::collections::HashSet;

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::target::draft_key;
use super::{fits_story, story_hash};
use crate::AppState;
use crate::features::pr::models::get_verification_run_config;
use crate::features::pr::types::{PrDetail, PrRef};
use crate::features::review_prep::config::get_review_prep_config;
use crate::features::review_workspaces::agent_context::VERIFICATION_RUN_TIMEOUT;
use crate::features::review_workspaces::checklist::{
    RunRow, STORY_OUTDATED_KEY, draft_run_rows, verification_run_rows,
};
use crate::features::review_workspaces::kickoff::{
    KickoffDeps, KickoffOptions, KickoffResult, kick_off_verification, notify_go_ahead,
};
use crate::features::review_workspaces::service::{ReviewResult, ReviewWorkspaceError};
use crate::features::review_workspaces::verification::{
    REPORT_SECTIONS, ReportSection, VERIFICATION_RUN_KIND, reads_story, run_sections,
};
use crate::features::workspaces::service::{
    WorkspaceDetail, find_ready_repo, get_workspace, workspace_pr_ref,
};
use crate::features::workspaces::worktrees::list_workspace_worktrees;

/// Follows up on a PR a session linked, in the background: the link is made
/// whether or not this works.
pub fn after_link(state: &AppState, workspace_id: Uuid, repo: String, number: i64) {
    let for_task = state.clone();
    state.review_workspaces.kickoffs.in_background(async move {
        if let Err(e) = attach_or_start(&for_task, workspace_id, &repo, number).await {
            tracing::error!("[session-review] could not give #{number} its report: {e}");
        }
    });
}

async fn attach_or_start(
    state: &AppState,
    workspace_id: Uuid,
    repo: &str,
    number: i64,
) -> ReviewResult<()> {
    let db = state.db.pool()?;
    let Some(workspace) = get_workspace(db, workspace_id).await? else {
        return Ok(());
    };
    let Some(pr_ref) =
        find_ready_repo(&workspace, repo).and_then(|r| workspace_pr_ref(&r.repo, number))
    else {
        return Ok(());
    };
    let deps = KickoffDeps::for_state(state);
    let detail = deps
        .verification
        .load_detail(&pr_ref)
        .await
        .map_err(ReviewWorkspaceError::internal)?;
    if !detail.state.eq_ignore_ascii_case("open") || detail.head_sha.is_empty() {
        return Ok(());
    }
    let has_report = {
        let key = draft_key(workspace_id, &pr_ref, &detail.head_ref);
        let _guard = state
            .review_workspaces
            .session_reviews
            .lock
            .lock(&key)
            .await;
        attach(db, &key, &pr_ref, &detail).await?
    };
    let starts = get_verification_run_config(&state.settings)
        .await
        .is_ok_and(|c| c.start_on_link);
    if !has_report && starts && is_workspace_branch(state, &workspace, repo, &detail).await? {
        start_report(state, &pr_ref).await?;
    }
    Ok(())
}

/// Whether the workspace has the PR's branch checked out. A session can link any
/// open PR of its repos, but only one it works on gets a report without asking.
async fn is_workspace_branch(
    state: &AppState,
    workspace: &WorkspaceDetail,
    repo: &str,
    detail: &PrDetail,
) -> ReviewResult<bool> {
    let Some(repo) = find_ready_repo(workspace, repo) else {
        return Ok(false);
    };
    if repo.row.branch == detail.head_ref {
        return Ok(true);
    }
    let db = state.db.pool()?;
    let git = state.workspaces.git();
    let listed = list_workspace_worktrees(db, workspace.workspace.id, git).await?;
    Ok(listed
        .iter()
        .filter(|r| r.workspace_repo_id == repo.row.id)
        .flat_map(|r| &r.worktrees)
        .any(|w| w.branch.as_ref() == Some(&detail.head_ref)))
}

fn may_answer(row: &RunRow) -> bool {
    matches!(row.status.as_str(), "running" | "succeeded")
}

/// Moves the session's runs for the PR's head to the PR. Whether the PR then
/// has a report there, from the session or its own. A section that read a
/// different description goes too, marked out of date.
async fn attach(
    db: &PgPool,
    draft_key: &str,
    pr_ref: &PrRef,
    detail: &PrDetail,
) -> sqlx::Result<bool> {
    let key = pr_ref.key();
    let story = story_hash(&detail.title, &detail.body);
    let ref_key = |row: &RunRow| {
        let key = row.meta.get("refKey").and_then(Value::as_str);
        key.unwrap_or_default().to_string()
    };
    // One already given to another PR of the branch stays there.
    let rows: Vec<RunRow> = draft_run_rows(db, draft_key, &detail.head_sha, &detail.base_ref)
        .await?
        .into_iter()
        .filter(|row| ref_key(row).starts_with("draft:") || ref_key(row) == key)
        .collect();
    let mut has_report = false;
    for section in REPORT_SECTIONS {
        let Some((row, outdated)) = run_to_attach(&rows, section, &story) else {
            continue;
        };
        has_report |= may_answer(row);
        sqlx::query(
            "UPDATE agent_runs SET meta = meta || $1::jsonb, target_key = $2 WHERE id = $3",
        )
        .bind(json!({ "refKey": key, STORY_OUTDATED_KEY: outdated }))
        .bind(format!("{key}@{}", detail.head_sha))
        .bind(row.id)
        .execute(db)
        .await?;
    }
    Ok(has_report
        || verification_run_rows(db, &key).await?.iter().any(|row| {
            may_answer(row)
                && row.meta.get("headSha").and_then(Value::as_str) == Some(&detail.head_sha)
        }))
}

/// Gives runs started for a commit whose review a PR already has to that PR,
/// as [`attach`] gave it the others. `rows` are the review's, all about one description.
pub(super) async fn follow_link(
    db: &PgPool,
    rows: &[RunRow],
    started: &[Uuid],
) -> sqlx::Result<()> {
    let key = |row: &RunRow| {
        row.meta
            .get("refKey")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let is_linked = |row: &&RunRow| key(row).is_some_and(|k| !k.starts_with("draft:"));
    let tells_story = |row: &RunRow| run_sections(&row.meta).into_iter().any(reads_story);
    for row in rows.iter().filter(|r| started.contains(&r.id)) {
        // Whether the PR has this description is known from another run that read it.
        let like = rows
            .iter()
            .filter(is_linked)
            .find(|linked| tells_story(linked) || !tells_story(row));
        let Some(like) = like.filter(|_| !is_linked(&row)) else {
            continue;
        };
        let outdated = tells_story(row) && like.meta.get(STORY_OUTDATED_KEY) == Some(&json!(true));
        sqlx::query(
            "UPDATE agent_runs run SET meta = run.meta || $1::jsonb, target_key = linked.target_key \
             FROM agent_runs linked WHERE run.id = $2 AND linked.id = $3",
        )
        .bind(json!({ "refKey": key(like), STORY_OUTDATED_KEY: outdated }))
        .bind(row.id)
        .bind(like.id)
        .execute(db)
        .await?;
    }
    Ok(())
}

/// The run that answers best for `section`, and whether the description it
/// read is out of date.
fn run_to_attach<'a>(
    rows: &'a [RunRow],
    section: ReportSection,
    story: &str,
) -> Option<(&'a RunRow, bool)> {
    let writes = || rows.iter().filter(|r| r.writes(section));
    let fits = |row: &&RunRow| fits_story(row, section, story);
    let row = writes()
        .find(|r| may_answer(r) && fits(r))
        .or_else(|| writes().find(|r| may_answer(r)))
        .or_else(|| writes().next())?;
    Some((row, reads_story(section) && !fits(&row)))
}

/// Starts a linked PR's report as the assistant would, one at a time and
/// within the limit on PRs verified at once. A PR that needs the user's
/// go-ahead waits for it in the attention bell.
async fn start_report(state: &AppState, pr_ref: &PrRef) -> ReviewResult<()> {
    let _turn = state
        .review_workspaces
        .session_reviews
        .auto_start
        .lock()
        .await;
    let poll = state.review_workspaces.kickoff_timing.poll;
    let max = get_review_prep_config(&state.settings)
        .await
        .max_concurrent_verifications;
    let key = pr_ref.key();
    loop {
        let mut running = verifying(state.db.pool()?).await?;
        running.remove(&key);
        if running.len() < max {
            break;
        }
        tokio::time::sleep(poll).await;
    }
    match kick_off_verification(state, pr_ref, KickoffOptions::default()).await? {
        KickoffResult::NeedsConfirmation {
            reason,
            workspace_id: Some(workspace_id),
            pr_id: Some(pr_id),
            size,
        } => notify_go_ahead(state, workspace_id, pr_id, reason, size.as_ref()).await,
        // Its runs aren't on record until the checkout is done, so the next
        // PR in line would count too few.
        KickoffResult::WaitingForCheckout { .. } => {
            while state.review_workspaces.kickoffs.is_waiting(&key) {
                tokio::time::sleep(poll).await;
            }
            Ok(())
        }
        KickoffResult::Error { error } => Err(ReviewWorkspaceError::internal(error)),
        _ => Ok(()),
    }
}

/// The PRs, and commits without one, whose reports are being written. A run past
/// its time limit belongs to a server that stopped.
async fn verifying(db: &PgPool) -> sqlx::Result<HashSet<String>> {
    let keys: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT DISTINCT meta->>'refKey' FROM agent_runs WHERE kind = $1 AND status = 'running' \
         AND started_at > now() - make_interval(secs => $2)",
    )
    .bind(VERIFICATION_RUN_KIND)
    .bind(VERIFICATION_RUN_TIMEOUT.as_secs_f64())
    .fetch_all(db)
    .await?;
    Ok(keys.into_iter().flatten().collect())
}
