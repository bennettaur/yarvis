//! Setup consent: what the prompt shows, and running the script on a yes.

use std::path::PathBuf;

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::exec::run_setup_script;

use super::lifecycle::PR_COLUMNS;
use super::sync::clone_lock;
use super::{
    ReviewDeps, ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr, WORKTREE_READY,
    assert_worktree_in_workspace, get_review_pr, require_active_workspace, review_clone_path,
    safe_message,
};
use crate::AppState;
use crate::features::review_workspaces::progress::{
    ReviewProgressEvent, ReviewRunPhase, RunHandle,
};
use crate::features::review_workspaces::setup_guard::{restore_git_state, snapshot_git_state};

/// Allowlisted variables a review's setup script doesn't get, on top of the
/// provider secrets every spawned command is denied. The SSH agent would let a
/// PR's own code authenticate as the user to any host their keys open. Named
/// in the consent prompt, so the user knows a script needing them will fail.
pub const SETUP_WITHHELD_ENV: [&str; 4] = [
    "SSH_AUTH_SOCK",
    "SSH_AGENT_PID",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
];

/// Said in the consent prompt: agreeing runs the PR's code, and only
/// what runs after setup gets a sandbox.
pub const SETUP_SANDBOX_NOTES: &str = "Agreeing runs this pull request's code on your machine as you. The setup script runs without \
     a sandbox, with no provider secrets or SSH agent. Mutation testing and repo verification later run theirs in a \
     macOS sandbox (loopback-only network, writes only to a scratch copy, no reads of your \
     credentials); that is a second line of defence, not a reason to run code you don't trust.";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupInfo {
    pub script: Option<String>,
    pub author: Option<String>,
    pub branch: Option<String>,
    /// The commit the script would run against; sent back with the answer.
    pub head_sha: Option<String>,
    /// Environment variables the script will not be given.
    pub withheld_env: &'static [&'static str],
    /// What runs sandboxed and what doesn't, for the consent prompt to say plainly.
    pub sandbox_notes: &'static str,
    pub consent: Option<String>,
    /// The head commit `consent` was given for; consent for another head no
    /// longer applies.
    pub consent_head_sha: Option<String>,
    pub status: Option<String>,
    pub log: Option<String>,
}

/// What the consent prompt shows: who wrote the PR, its branch and commit,
/// and the exact script.
pub async fn review_setup_info(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
) -> ReviewResult<SetupInfo> {
    let pr = get_review_pr(state.db.pool()?, workspace_id, pr_id).await?;
    Ok(SetupInfo {
        script: deps.setup_script_for(&pr.pr_ref).await?,
        author: pr.author,
        branch: pr.head_ref,
        head_sha: pr.head_sha,
        withheld_env: &SETUP_WITHHELD_ENV,
        sandbox_notes: SETUP_SANDBOX_NOTES,
        consent: pr.setup_consent,
        consent_head_sha: pr.setup_head_sha,
        status: pr.setup_status,
        log: pr.setup_log,
    })
}

/// The user's answer to the consent prompt, with the script and head they
/// were shown.
#[derive(Debug, Clone)]
pub struct SetupAnswer {
    pub grant: bool,
    pub script: Option<String>,
    pub head_sha: Option<String>,
}

/// Records consent for the PR's head. `status` is left as it is when `None`,
/// and the log is cleared when `clear_log` is set.
async fn record_consent(
    db: &PgPool,
    id: Uuid,
    consent: &str,
    head_sha: Option<&str>,
    status: Option<&str>,
    clear_log: bool,
) -> ReviewResult<ReviewWorkspacePr> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE review_workspace_prs SET setup_consent = $2, setup_head_sha = $3, \
         setup_status = COALESCE($4, setup_status), \
         setup_log = CASE WHEN $5 THEN NULL ELSE setup_log END \
         WHERE id = $1 RETURNING {PR_COLUMNS}"
    )))
    .bind(id)
    .bind(consent)
    .bind(head_sha)
    .bind(status)
    .bind(clear_log)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| ReviewWorkspaceError::not_found("pull request not found"))
}

/// Records the user's answer and, on a yes, runs the setup script in the PR's
/// worktree in the background (output on the PR's progress stream).
///
/// Nothing runs unless the script and head commit in the answer still match:
/// consent is to *that* script against *that* code. An edit to the registered
/// repo's setup, or a push a refresh picked up, between the prompt and the
/// answer is refused rather than run on the strength of a yes to something
/// else.
pub async fn answer_review_setup(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    answer: SetupAnswer,
    deps: &dyn ReviewDeps,
) -> ReviewResult<ReviewWorkspacePr> {
    let db = state.db.pool()?;
    require_active_workspace(db, workspace_id).await?;
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    if !answer.grant {
        return record_consent(db, pr.id, "declined", pr.head_sha.as_deref(), None, false).await;
    }

    if pr.worktree_status != WORKTREE_READY {
        return Err(ReviewWorkspaceError::conflict(format!(
            "the checkout is {}, not ready",
            pr.worktree_status
        )));
    }
    if answer.head_sha.is_none() || answer.head_sha != pr.head_sha {
        return Err(ReviewWorkspaceError::conflict(
            "the pull request has moved since setup was offered; review it again",
        ));
    }
    let script = deps.setup_script_for(&pr.pr_ref).await?;
    if answer.script != script {
        return Err(ReviewWorkspaceError::conflict(
            "the setup script changed since it was shown; review it again",
        ));
    }
    let Some(script) = script else {
        return record_consent(
            db,
            pr.id,
            "granted",
            pr.head_sha.as_deref(),
            Some("skipped"),
            false,
        )
        .await;
    };

    // Claimed before anything is written, so a request that loses the race to
    // a sync (or another yes) is refused without leaving `running` on the row.
    let Some(run) = state
        .review_workspaces
        .progress
        .claim_run(&pr.id.to_string())
    else {
        return Err(ReviewWorkspaceError::conflict(
            "this pull request is still being updated",
        ));
    };
    let row = match record_consent(
        db,
        pr.id,
        "granted",
        pr.head_sha.as_deref(),
        Some("running"),
        true,
    )
    .await
    {
        Ok(row) => row,
        Err(e) => {
            run.finish();
            return Err(e);
        }
    };
    let state = state.clone();
    tokio::spawn(async move { run_setup(&state, &pr, &script, run).await });
    Ok(row)
}

async fn run_setup(state: &AppState, pr: &ReviewWorkspacePr, script: &str, run: RunHandle) {
    run.emit(ReviewProgressEvent::Start {
        phase: ReviewRunPhase::Setup,
    });
    // The row keeps the tail `run_setup_script` returns; the progress stream
    // has the whole output while the run is followable.
    let outcome = run_script(state, pr, script, &run).await;
    let (status, error, log_tail) = match outcome {
        Ok((0, tail)) => ("succeeded", None, tail),
        Ok((code, tail)) => ("failed", Some(format!("setup script exited {code}")), tail),
        Err(message) => ("failed", Some(message), String::new()),
    };
    run.emit(ReviewProgressEvent::Done {
        phase: ReviewRunPhase::Setup,
        status: status.into(),
        error,
    });
    let recorded = match state.db.pool() {
        Ok(db) => sqlx::query(
            "UPDATE review_workspace_prs SET setup_status = $2, setup_log = $3 WHERE id = $1",
        )
        .bind(pr.id)
        .bind(status)
        .bind(&log_tail)
        .execute(db)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    if let Err(e) = recorded {
        tracing::error!("[review-workspaces] failed to record setup: {e}");
    }
    run.finish();
}

/// Runs the script with the clone's git state snapshotted around it, and puts
/// back what the script changed. Returns the exit code and the log's tail.
async fn run_script(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    script: &str,
    run: &RunHandle,
) -> Result<(i32, String), String> {
    let root = state.workspaces.root();
    assert_worktree_in_workspace(root, pr).map_err(|e| safe_message(&e))?;
    let clone_path = review_clone_path(root, &pr.pr_ref).map_err(|e| safe_message(&e))?;
    let worktree = PathBuf::from(&pr.worktree_path);
    let snapshot = snapshot_git_state(&clone_path, &worktree).map_err(|e| safe_message(&e))?;
    let mut on_chunk = |text: &str| {
        run.emit(ReviewProgressEvent::Log {
            text: text.to_string(),
        })
    };
    // The scrubbed environment minus the SSH agent: no provider secrets, no
    // git credentials, no way to borrow the user's keys.
    let result = run_setup_script(
        worktree,
        script,
        &mut on_chunk,
        SETUP_WITHHELD_ENV.iter().map(|s| s.to_string()).collect(),
    )
    .await;
    let restored = {
        let _guard = clone_lock(state, &clone_path).await;
        restore_git_state(&snapshot)
    };
    match restored {
        Ok(paths) if !paths.is_empty() => {
            let names: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
            run.emit(ReviewProgressEvent::Log {
                text: format!(
                    "\nPut back git files the setup script changed: {}\n",
                    names.join(", ")
                ),
            });
        }
        Ok(_) => {}
        Err(e) => {
            tracing::error!("[review-workspaces] could not restore git state: {e}");
            return Err(safe_message(&e));
        }
    }
    let result = result.map_err(|e| safe_message(&e))?;
    Ok((result.exit_code, result.log_tail))
}
