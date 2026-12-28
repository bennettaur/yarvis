//! The PR reviewer. After the build, a read-only Claude Code run reviews the
//! draft PR against the approved criteria. Agents that never see the ticket
//! first list what its code does, and what the reviewer can't tie to a
//! criterion or to the user's words is a finding (`ledger.rs`). A pass makes
//! the run `pr_open` and hands the PR to a ship stream (`ship.rs`). A fix
//! sends the findings back to the builder, in the same build workspace and
//! session, up to the line's `fixRounds` times; past that the user decides. So
//! does a PR that needs a person, whatever the verdict: one the reviewer flags
//! (`needsHuman`), or one the app flags from the files it touches or a diff
//! too big to show whole (`floor.rs`).
//!
//! What it reviews is the PR's head commit as GitHub reports it
//! (`snapshot.rs`): fetched into the build workspace's clone and exported,
//! read-only and without links, into a context folder of its own, which is
//! the run's working directory. The builder's live checkout is never read,
//! so nothing the builder changes or leaves uncommitted reaches the review.
//! Beside the export are the changed-file list and the diff, lockfiles left
//! out of it. A pass is checked against GitHub again before the hand-off: if
//! the PR's head moved meanwhile, the review starts over on the new head.
//!
//! The run gets Read, Grep and Glob and nothing else: `--tools` removes the
//! other built-ins, `--restricted` keeps the file tools inside its folders,
//! and there are no MCP servers, no settings files and no plugin but Yarvis's
//! own, which holds the listing agents' prompt. Those agents get the same
//! tools over a copy with no comments, docs or PR text. The ticket and the
//! criteria reach it fenced, it is told every file it reads was written by the
//! builder it judges, and what it says reaches the builder fenced, labelled as
//! its words.
//!
//! [`advance`] is the one driver and is idempotent: the tick calls it for
//! every run in PR review, and each reviewer run calls it again when it
//! ends. It starts an attempt when the review step has none in flight, and
//! settles one that ended. A crash, a timeout or a bad answer is retried
//! once; a second failure asks the user.

mod floor;
mod ledger;
pub(super) mod reviewer;
pub(super) mod snapshot;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_agent_cli::args::RunPolicy;
use yarvis_agent_cli::plugins::PluginName;
use yarvis_db::Timestamp;

#[cfg(test)]
pub use self::floor::LOCKFILES;
pub use self::floor::{is_archive, is_binary_type, is_lockfile};
use self::ledger::{NOT_ALL_CHECKED, UserWords, ledger_prompt, said_prompt, settle, user_words};
use self::reviewer::DIFF_FILE;
pub use self::reviewer::{
    Covered, CriterionResult, Finding, FindingKind, PrVerdict, ReviewerAnswer,
};
use self::reviewer::{
    DiffNote, EXPORT_DIR, answer_schema, fenced_findings, reviewer_prompt, split_scope,
};
use super::app_identity::GithubIdentity;
use super::engine::tick_soon;
use super::forge::{forge_head, forge_name, is_azure};
use super::notes::send_step_message;
use super::protocol::{pr_fix_message, user_fix_message};
use super::publish_scan::{HeldSecrets, scan, scan_diff};
use super::refine::fail_from_request;
use super::report::ticket;
use super::requests::{
    AnswerError, AnswerVia, Answered, BodySource, FAIL_OPTION, FAILED_BY_USER, FIX_AGAIN_OPTION,
    FactoryRequest, NewRunRequest, REVIEW_AGAIN_OPTION, RequestKind, RequestOption, RequestPurpose,
    SHIP_AS_IS_OPTION, answer_pool, choose_one_of, insert_run_request, lock_run_of, record_answer,
    ring_for,
};
use super::review_run::{
    ALLOWED_TOOLS, ATTEMPTS_PER_ROUND, Attempt, DISALLOWED_TOOLS, EndedStep, HEAD_MOVED, Review,
    attempt_in_flight, cancel_attempts, end_review_step, ended_run, fail_attempt_row,
    failure_reason, failures, latest_attempt, live_review_step, mark_failed, pool,
    record_agent_run,
};
use super::ship::hand_off;
use super::steps::{StepKind, StepStatus, start_step};
use super::store::end_merged_in_review_in;
use super::store::{
    FactoryRun, Stage, back_to_build, clear_request_bells, fail_ticket_in, get_ticket_run,
    lock_and_get_ticket_run, pass_pr_review_in, record_ticket_event,
};
use crate::AppState;
use crate::factory_lines::DEFAULT_FIX_ROUNDS;
use crate::features::agent_runs::service::{
    FanOutBackend, FanOutRunOptions, FinishOutput, LastPart, OutputSpec, RunDeps, RunPart,
    start_claude_fan_out_run,
};
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, raised_session_key, resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::review_workspaces::verification::answer::SeenBehaviour;
use crate::features::review_workspaces::verification::blind_side::{BlindSide, ask_for_the_rest};

pub const PR_REVIEW_RUN_KIND: &str = "factory-pr-review";
/// The prefix of a review's context folder in the temp folder, which the
/// startup sweep clears after a crash.
pub const PR_REVIEW_CONTEXT_DIR_PREFIX: &str = "yarvis-factory-pr-review-";
/// Longer than the criteria checker's: it reads a whole change, not one
/// corner of the repo, and it reads it twice, the blind readers first.
pub const PR_REVIEW_TIMEOUT: Duration = Duration::from_secs(40 * 60);
/// For the reviewer and each blind reader. A verification report's agents get as many.
const REVIEW_MAX_TURNS: u32 = 150;

/// The run's error when its build workspace went away before review.
pub const BUILD_WORKSPACE_GONE: &str = "The build workspace is gone, so the PR can't be reviewed";

/// One attempt at reviewing a run's PR, as the Factory page shows it.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrReview {
    pub id: Uuid,
    pub run_id: Uuid,
    pub ticket_id: Uuid,
    pub step_id: Uuid,
    pub round: i32,
    pub pr_number: i32,
    /// The commit the review read, as GitHub reported it.
    pub head_sha: Option<String>,
    pub agent_run_id: Option<Uuid>,
    /// `pass` or `fix`; `None` while it runs and when it failed.
    pub verdict: Option<String>,
    /// The reviewer's words.
    pub findings: Option<Json<Vec<Finding>>>,
    /// One entry per criterion, the reviewer's words.
    pub criteria_results: Option<Json<Vec<CriterionResult>>>,
    pub criteria: Json<Vec<String>>,
    /// The reviewer's safety flag and its reason, its words.
    pub needs_human: Option<bool>,
    pub needs_human_reason: Option<String>,
    /// The app's reason a person must look, from the files the PR touches.
    pub app_flag: Option<String>,
    pub diff_truncated: Option<bool>,
    /// What the change does that nobody asked for, in the blind readers' words.
    /// `None` on a review from before they were asked.
    pub uncovered: Option<Json<Vec<SeenBehaviour>>>,
    /// The rest of what it does, each with what asks for it.
    pub covered: Option<Json<Vec<Covered>>>,
    /// The app's words for what the blind readers left out.
    pub ledger_notes: Option<Json<Vec<String>>>,
    /// The app's words for which files they saw with their comments.
    pub comments_note: Option<String>,
    /// What the attempt's agents cost, once they ended.
    pub cost_usd: Option<f64>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub finished_at: Option<Timestamp>,
}

pub async fn pr_reviews_for_runs(db: &PgPool, run_ids: &[Uuid]) -> sqlx::Result<Vec<PrReview>> {
    sqlx::query_as(
        "SELECT r.*, a.cost_usd FROM factory_pr_reviews r
         LEFT JOIN agent_runs a ON a.id = r.agent_run_id
         WHERE r.run_id = ANY($1) ORDER BY r.created_at, r.id",
    )
    .bind(run_ids)
    .fetch_all(db)
    .await
}

/// The fix rounds a run's line allows. A run queued before lines gets the
/// default.
fn fix_rounds(run: &FactoryRun) -> i32 {
    let rounds = run
        .line()
        .map_or(DEFAULT_FIX_ROUNDS, |line| line.fix_rounds);
    i32::try_from(rounds).unwrap_or(i32::MAX)
}

/// Starts or settles the reviewer for every ticket in PR review.
pub(super) async fn advance_all(state: &AppState, db: &PgPool) -> sqlx::Result<()> {
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM factory_tickets WHERE status = 'pr_review'")
            .fetch_all(db)
            .await?;
    for id in ids {
        if let Err(e) = advance(state, id).await {
            tracing::warn!("[factory] couldn't move the PR review of ticket {id} on: {e}");
        }
    }
    Ok(())
}

/// What the review step's latest attempt needs.
enum Due {
    Nothing,
    Start { step_id: Uuid, workspace: Uuid },
}

/// Starts an attempt when the ticket's review step has none in flight, and
/// settles one that ended. Safe to call any number of times.
pub async fn advance(state: &AppState, ticket_id: Uuid) -> Result<(), String> {
    // A failed start settles as a failed attempt, which may start another.
    // A head that moved starts a fresh step, so it gets a turn too.
    for _ in 0..ATTEMPTS_PER_ROUND + 2 {
        match settle_latest_attempt(state, ticket_id)
            .await
            .map_err(|e| e.to_string())?
        {
            Due::Nothing => return Ok(()),
            Due::Start { step_id, workspace } => {
                let Some(review_id) = claim_attempt(state, ticket_id, step_id).await? else {
                    return Ok(());
                };
                if let Err(e) = launch(state, ticket_id, review_id, workspace).await {
                    tracing::warn!("[factory] couldn't start the PR reviewer: {e}");
                    let error = format!("couldn't start: {e}");
                    fail_attempt_row(state, Review::Pr, review_id, &error).await?;
                    continue;
                }
                return Ok(());
            }
        }
    }
    Ok(())
}

/// The PR's head and base branch as GitHub reports them, read for the attempt that is about to
/// settle as a pass. Read before the run is locked, so a slow GitHub never
/// holds the lock that cancel, answers and the tick wait on.
struct CheckedHead {
    attempt_id: Uuid,
    head: Result<(String, String), String>,
}

/// Reads the forge head when the live review's latest attempt has a pass
/// waiting to settle, and `None` otherwise. Settling re-checks everything
/// under the lock; this only decides whether GitHub is worth asking.
async fn head_for_pending_pass(
    state: &AppState,
    ticket_id: Uuid,
) -> sqlx::Result<Option<CheckedHead>> {
    let db = pool(state)?;
    let pending: Option<(Uuid, Option<Timestamp>)> = sqlx::query_as(
        "SELECT r.id, a.finished_at FROM factory_pr_reviews r
         JOIN factory_steps s ON s.id = r.step_id
         JOIN agent_runs a ON a.id = r.agent_run_id
         WHERE r.ticket_id = $1 AND s.status IN ('running', 'waiting')
           AND r.verdict IS NULL AND r.error IS NULL
           AND a.status = 'succeeded' AND a.result->>'verdict' = 'pass'
         ORDER BY r.created_at DESC, r.id DESC LIMIT 1",
    )
    .bind(ticket_id)
    .fetch_optional(db)
    .await?;
    let Some((attempt_id, passed_at)) = pending else {
        return Ok(None);
    };
    let Some(run) = get_ticket_run(db, ticket_id).await? else {
        return Ok(None);
    };
    let head = match run.ticket.pr_number {
        Some(number) => forge_head(state, &run, number)
            .await
            .map(|h| (h.head_sha, h.base_ref)),
        None => Err("the run has no PR".to_string()),
    };
    match &head {
        Ok(_) => clear_head_bell(db, attempt_id).await,
        Err(_) => {
            let waited = passed_at.map(|at| chrono::Utc::now() - at.0);
            if waited.is_some_and(|waited| waited > HEAD_BELL_AFTER) {
                ring_head_unconfirmed(db, &run, attempt_id).await;
            }
        }
    }
    Ok(Some(CheckedHead { attempt_id, head }))
}

/// How long a pass may wait on GitHub for its head before the user hears.
const HEAD_BELL_AFTER: chrono::Duration = chrono::Duration::hours(1);

fn head_bell_key(attempt_id: Uuid) -> String {
    format!("factory-pr-head:{attempt_id}")
}

/// Tells the user, once per attempt, that a pass is stuck waiting on GitHub.
/// Once only: an item already raised under the key, even one the user
/// dismissed, isn't raised again.
async fn ring_head_unconfirmed(db: &PgPool, run: &FactoryRun, attempt_id: Uuid) {
    let key = head_bell_key(attempt_id);
    let raised: sqlx::Result<bool> =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM attention_items WHERE session_key = $1)")
            .bind(raised_session_key(AttentionSource::System, &key))
            .fetch_one(db)
            .await;
    if !matches!(raised, Ok(false)) {
        return;
    }
    let rung = raise_attention(
        db,
        RaiseAttention {
            body: Some(format!(
                "The factory couldn't confirm the PR's head with {} for an hour. It keeps retrying.",
                forge_name(run)
            )),
            dedupe_key: Some(key),
            ..RaiseAttention::new(
                AttentionCategory::Build,
                RaisableKind::Message,
                format!(
                    "Factory PR review waiting on {}: {}",
                    forge_name(run),
                    ticket(run)
                ),
            )
        },
    )
    .await;
    if let Err(e) = rung {
        tracing::warn!("[factory] couldn't ring for run {}'s PR head: {e}", run.id);
    }
}

async fn clear_head_bell(db: &PgPool, attempt_id: Uuid) {
    let key = head_bell_key(attempt_id);
    if let Err(e) = resolve_raised_attention(db, &key, AttentionSource::System).await {
        tracing::warn!("[factory] couldn't clear the PR head bell: {e}");
    }
}

/// What launching an attempt recorded on its row, which settling needs.
#[derive(sqlx::FromRow)]
struct Read {
    head_sha: Option<String>,
    app_flag: Option<String>,
    base_ref: Option<String>,
}

/// Under the run lock: settles the review step's latest attempt if it ended,
/// and says whether a new one is due. Recovers what a server that died left
/// behind: an attempt whose run never registered, one whose run outlived its
/// timeout, and one marked failed but never settled.
async fn settle_latest_attempt(state: &AppState, ticket_id: Uuid) -> sqlx::Result<Due> {
    let checked = head_for_pending_pass(state, ticket_id).await?;
    let db = pool(state)?;
    let mut tx = db.begin().await?;
    let Some(run) = lock_and_get_ticket_run(&mut tx, ticket_id).await? else {
        return Ok(Due::Nothing);
    };
    // A paused run waits with its result unsettled: settling could start a
    // fix round or hand the PR to a ship stream.
    if run.status != "building" || run.stage() != Some(Stage::PrReview) || run.paused_at.is_some() {
        return Ok(Due::Nothing);
    }
    let Some(workspace) = run.ticket.workspace_id else {
        let cancelled = fail_ticket_in(&mut tx, ticket_id, BUILD_WORKSPACE_GONE)
            .await?
            .unwrap_or_default();
        tx.commit().await?;
        cancel_reviewer(state, &run).await;
        clear_request_bells(db, &cancelled).await;
        tick_soon(state);
        return Ok(Due::Nothing);
    };
    let Some(step_id) = live_review_step(&mut tx, Review::Pr, &run).await? else {
        // Held for the user after the reviewer failed twice or stayed
        // unresolved.
        return Ok(Due::Nothing);
    };
    let Some(attempt) = latest_attempt(&mut tx, Review::Pr, step_id).await? else {
        return Ok(Due::Start { step_id, workspace });
    };
    if attempt.verdict.is_some() {
        return Ok(Due::Nothing);
    }
    if attempt.error.is_some() {
        // A failed attempt left behind by a server that died mid-settle.
        return settle_failure(state, tx, &run, step_id, workspace).await;
    }
    let Some(ended) = ended_run(state, &mut tx, Review::Pr, &attempt, PR_REVIEW_TIMEOUT).await?
    else {
        return Ok(Due::Nothing);
    };
    let answer = match ended.answer().and_then(ReviewerAnswer::stored) {
        Ok(answer) => answer,
        Err(e) => {
            mark_failed(&mut tx, Review::Pr, attempt.id, &e).await?;
            return settle_failure(state, tx, &run, step_id, workspace).await;
        }
    };
    let read: Read =
        sqlx::query_as("SELECT head_sha, app_flag, base_ref FROM factory_pr_reviews WHERE id = $1")
            .bind(attempt.id)
            .fetch_one(&mut *tx)
            .await?;
    let passed = answer.verdict == PrVerdict::Pass;
    let not_all_checked =
        (passed && !answer.ledger_notes.is_empty()).then(|| NOT_ALL_CHECKED.to_string());
    let app_flag = read.app_flag.or(not_all_checked);
    let clean_pass = passed && !answer.needs_human && app_flag.is_none();
    if clean_pass {
        // A pass that ended after the unlocked read, or a GitHub that didn't
        // answer, waits for the next tick: neither is the reviewer's failure.
        let head = match checked {
            Some(CheckedHead { attempt_id, head }) if attempt_id == attempt.id => head,
            _ => return Ok(Due::Nothing),
        };
        match head {
            Err(e) => {
                tracing::warn!("[factory] couldn't confirm the PR's head, trying again: {e}");
                return Ok(Due::Nothing);
            }
            Ok((head, base))
                if read.head_sha.as_deref() != Some(head.as_str())
                    || read.base_ref.as_deref() != Some(base.as_str()) =>
            {
                return review_new_head(tx, &run, step_id, workspace, &attempt).await;
            }
            Ok(_) => {}
        }
    }
    let ctx = Settling {
        run: &run,
        step_id,
        workspace,
        attempt: &attempt,
        app_flag: app_flag.as_deref(),
    };
    settle_answer(state, tx, &ctx, answer).await?;
    Ok(Due::Nothing)
}

/// A pass for a head the PR no longer has, or a PR retargeted at another
/// branch since: the attempt is closed, and a new
/// review step starts on the PR as it is now. It isn't a fix round, so the
/// builder hears nothing and no round is used.
async fn review_new_head(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    run: &FactoryRun,
    step_id: Uuid,
    workspace: Uuid,
    attempt: &Attempt,
) -> sqlx::Result<Due> {
    mark_failed(&mut tx, Review::Pr, attempt.id, HEAD_MOVED).await?;
    end_review_step(
        &mut tx,
        EndedStep {
            id: step_id,
            status: StepStatus::Done,
            summary: "The PR changed during the review, so it is reviewed again.",
        },
    )
    .await?;
    record_ticket_event(&mut *tx, run, "pr_head_moved", None).await?;
    let step_id = start_step(
        &mut tx,
        run.id,
        Some(run.ticket.id),
        StepKind::PrReview,
        workspace,
    )
    .await?;
    tx.commit().await?;
    Ok(Due::Start { step_id, workspace })
}

/// The reviews that answered since the user last asked for another round of
/// fixes. The next review's round is one past them, so the user's Fix again
/// gives the reviewer its full rounds again.
async fn answered_rounds(conn: &mut PgConnection, ticket_id: Uuid) -> sqlx::Result<i32> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_pr_reviews r
         WHERE r.ticket_id = $1 AND r.verdict IS NOT NULL
           AND r.created_at > COALESCE(
               (SELECT max(q.answered_at) FROM factory_requests q
                WHERE q.ticket_id = $1 AND q.status = 'answered'
                  AND q.purpose = 'pr_review_unresolved' AND q.choice = $2),
               '-infinity')",
    )
    .bind(ticket_id)
    .bind(FIX_AGAIN_OPTION)
    .fetch_one(conn)
    .await?;
    Ok(i32::try_from(count).unwrap_or(i32::MAX))
}

/// Records a new attempt under the run lock, so two callers can't both start
/// one. `None` when the run moved on or an attempt is already in flight.
async fn claim_attempt(
    state: &AppState,
    ticket_id: Uuid,
    step_id: Uuid,
) -> Result<Option<Uuid>, String> {
    let db = pool(state).map_err(|e| e.to_string())?;
    let claimed = async {
        let mut tx = db.begin().await?;
        let Some(run) = lock_and_get_ticket_run(&mut tx, ticket_id).await? else {
            return Ok(None);
        };
        let Some(pr_number) = run.ticket.pr_number else {
            return Ok(None);
        };
        if run.status != "building"
            || run.stage() != Some(Stage::PrReview)
            || live_review_step(&mut tx, Review::Pr, &run).await? != Some(step_id)
            || attempt_in_flight(&mut tx, Review::Pr, step_id).await?
        {
            return Ok(None);
        }
        let round = answered_rounds(&mut tx, run.ticket.id).await? + 1;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO factory_pr_reviews (run_id, ticket_id, step_id, round, pr_number, criteria)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
        )
        .bind(run.id)
        .bind(run.ticket.id)
        .bind(step_id)
        .bind(round)
        .bind(pr_number)
        .bind(Json(run.criteria()))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(Some(id))
    }
    .await;
    claimed.map_err(|e| e.to_string())
}

/// Ends the ticket as merged, with its PR never reviewed.
async fn end_merged(state: &AppState, ticket_id: Uuid) -> Result<(), String> {
    let db = pool(state).map_err(|e| e.to_string())?;
    let end = async || -> sqlx::Result<Vec<Uuid>> {
        let mut tx = db.begin().await?;
        lock_and_get_ticket_run(&mut tx, ticket_id).await?;
        let cancelled = end_merged_in_review_in(&mut tx, ticket_id).await?;
        tx.commit().await?;
        Ok(cancelled.unwrap_or_default())
    };
    let cancelled = end().await.map_err(|e| e.to_string())?;
    clear_request_bells(db, &cancelled).await;
    Ok(())
}

/// Starts the Claude Code run for attempt `review_id`, the blind readers and
/// then the reviewer, and settles it when the run ends.
async fn launch(
    state: &AppState,
    ticket_id: Uuid,
    review_id: Uuid,
    workspace: Uuid,
) -> Result<(), String> {
    let db = pool(state).map_err(|e| e.to_string())?;
    let run = super::store::get_ticket_run(db, ticket_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the run is gone")?;
    let pr_number = run.ticket.pr_number.ok_or("the run has no PR")?;
    type Row = (String, String, String, String, bool, Vec<String>);
    let (worktree, clone, target_branch, remote_url, code_in_container, protected_paths): Row =
        sqlx::query_as(
            "SELECT wr.worktree_path, r.primary_clone_path, wr.base_branch, r.clone_url,
                    w.code_in_container, r.protected_paths
             FROM workspace_repos wr
             JOIN repos r ON r.id = wr.repo_id
             JOIN workspaces w ON w.id = wr.workspace_id
             WHERE wr.workspace_id = $1 AND wr.repo_id = $2 LIMIT 1",
        )
        .bind(workspace)
        .bind(run.ticket.repo_id)
        .fetch_optional(db)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the build workspace has no checkout")?;

    // Kept until the run ends; a crash leaves it for the startup sweep.
    let context = tempfile::Builder::new()
        .prefix(PR_REVIEW_CONTEXT_DIR_PREFIX)
        .tempdir()
        .map_err(|e| format!("couldn't make the review's context folder: {e}"))?;
    let head = forge_head(state, &run, pr_number).await?;
    // Azure DevOps can delete the branch with the merge, and has no other ref
    // to read the PR's commit from.
    if head.merged && is_azure(&remote_url) {
        fail_attempt_row(state, Review::Pr, review_id, "merged before its review").await?;
        return end_merged(state, ticket_id).await;
    }
    let repo = snapshot::snapshot_repo(state, run.ticket.repo_id);
    let checkout = snapshot::Checkout {
        repo: &repo,
        remote_url: &remote_url,
        target_branch: &target_branch,
        protected_paths: &protected_paths,
        clone: Path::new(&clone),
        worktree: Path::new(&worktree),
        code_in_container,
        repo_lock: snapshot::snapshot_lock(run.ticket.repo_id),
    };
    let read = snapshot::take(state, &checkout, pr_number, &head, context.path()).await?;
    let app_flag =
        match secret_flag(state, &run, &head, context.path(), read.diff_truncated).await? {
            Some(secret) => Some(match read.app_flag {
                Some(flag) => format!("{secret} {flag}"),
                None => secret,
            }),
            None => read.app_flag,
        };
    sqlx::query(
        "UPDATE factory_pr_reviews SET head_sha = $2, diff_truncated = $3, app_flag = $4,
             base_ref = $5
         WHERE id = $1",
    )
    .bind(review_id)
    .bind(&read.head_sha)
    .bind(read.diff_truncated)
    .bind(app_flag.as_deref())
    .bind(&head.base_ref)
    .execute(db)
    .await
    .map_err(|e| e.to_string())?;
    if !head.node_id.is_empty() {
        sqlx::query("UPDATE factory_tickets SET pr_node_id = $2 WHERE id = $1")
            .bind(ticket_id)
            .bind(&head.node_id)
            .execute(db)
            .await
            .map_err(|e| e.to_string())?;
    }

    let context_dir = context.path().to_string_lossy().into_owned();
    // A folder of its own: the reviewer's holds the whole diff, comments and all.
    let blind_root = tempfile::Builder::new()
        .prefix(PR_REVIEW_CONTEXT_DIR_PREFIX)
        .tempdir()
        .map_err(|e| format!("couldn't make the blind readers' folder: {e}"))?;
    let blind = BlindSide::prepare(
        blind_root.path(),
        &context.path().join(EXPORT_DIR),
        read.files,
        read.sources,
        &read.head_sha,
    )
    .await?;
    let blind = Arc::new(blind);
    let readers: Vec<RunPart> = blind.readers().collect();

    let said = user_words(db, &run).await.map_err(|e| e.to_string())?;
    let asked = UserWords::new(&run, &said);
    let criteria = run.criteria().len();
    let part_schema = OutputSpec::new(answer_schema(), move |value| {
        ReviewerAnswer::checked(value, criteria)
            .and_then(|answer| serde_json::to_value(answer).map_err(|e| e.to_string()))
    });
    let prompt = reviewer_prompt(
        &run,
        &said_prompt(&said),
        pr_number,
        &DiffNote {
            context_dir: &context_dir,
            truncated: read.diff_truncated,
        },
    );
    let split = split_scope(&run).is_some();
    let reviewer = {
        let blind = blind.clone();
        move |answers: &[Value]| RunPart {
            description: "reviewing the PR".into(),
            agent: None,
            prompt: format!("{prompt}\n\n{}", ledger_prompt(&blind.seen(answers), split)),
            fallback: None,
            own: None,
        }
    };
    // A PR with no code for them to read has no readers.
    let (parts, last_part) = if readers.is_empty() {
        (vec![reviewer(&[])], None)
    } else {
        let last: LastPart = Box::new(move |answers, _| Ok(reviewer(answers)));
        (readers, Some(last))
    };
    let listed = blind.clone();
    let read_by = blind.clone();
    let finish_output: FinishOutput = Box::new(move |mut answer, activity| {
        if let Some(note) = read_by.unread_note(activity)
            && let Some(notes) = answer["ledgerNotes"].as_array_mut()
        {
            notes.push(note.into());
        }
        Ok(answer)
    });
    let options = FanOutRunOptions {
        kind: PR_REVIEW_RUN_KIND.into(),
        target_key: format!("factory-run:{}", run.build_key()),
        cwd: context
            .path()
            .join(EXPORT_DIR)
            .to_string_lossy()
            .into_owned(),
        policy: RunPolicy {
            add_dirs: vec![context_dir],
            restricted: true,
            tools: Some(ALLOWED_TOOLS.map(String::from).into()),
            allowed_tools: ALLOWED_TOOLS.map(String::from).into(),
            disallowed_tools: DISALLOWED_TOOLS.map(String::from).into(),
            max_turns: Some(REVIEW_MAX_TURNS),
            ..RunPolicy::default()
        },
        parts,
        part_schema,
        recheck: Some(ask_for_the_rest()),
        follow_up: Some(blind.follow_up()),
        last_part,
        combine: Box::new(move |mut answers, fell_back| {
            let answer = answers.pop().ok_or("the reviewer didn't answer")?;
            let answer = ReviewerAnswer::checked(answer, criteria)?;
            let mut settled = settle(answer, listed.seen(&answers), &asked);
            // Only the readers have a fallback.
            if fell_back.contains(&true) {
                settled
                    .ledger_notes
                    .push("A blind reader failed twice, so its files weren't checked.".into());
            }
            settled.ledger_notes.extend(listed.not_given_notes());
            settled.comments_note = listed.comments_note();
            serde_json::to_value(settled).map_err(|e| e.to_string())
        }),
        output: OutputSpec::parsed_as::<ReviewerAnswer>(answer_schema()),
        finish_output: Some(finish_output),
        backend: FanOutBackend::ClaudeCode,
        after_answer: None,
        plugins: vec![PluginName::YarvisReview],
        timeout: PR_REVIEW_TIMEOUT,
        meta: json!({ "factoryRunId": run.id, "prReviewId": review_id }),
    };
    let handle = start_claude_fan_out_run(state, options, RunDeps::default()).await?;
    // The attempt may have been closed while the run started (the run was
    // cancelled); then nothing would settle the run, so it is stopped.
    let recorded = record_agent_run(db, Review::Pr, review_id, handle.id)
        .await
        .map_err(|e| e.to_string())?;
    if !recorded {
        state.agent_runs.registry.cancel(&handle.id.to_string());
        return Ok(());
    }
    let state = state.clone();
    tokio::spawn(async move {
        let _ = handle.done.await;
        blind.remove().await;
        drop((blind_root, context));
        advance_boxed(state, ticket_id).await;
    });
    Ok(())
}

/// Why a person must look at a PR the builder pushed itself, when its title,
/// body or diff carries a credential. On the user's identity the builder
/// pushes and opens the PR, so this only detects: the credential is
/// pushed already. An app run's PR was scanned before the engine published
/// it.
async fn secret_flag(
    state: &AppState,
    run: &FactoryRun,
    head: &yarvis_forge::types::pr::PrHead,
    context: &Path,
    diff_truncated: bool,
) -> Result<Option<String>, String> {
    if run.ticket.github_identity() == GithubIdentity::App {
        return Ok(None);
    }
    let held = HeldSecrets::read(state, run).await?;
    let diff = std::fs::read_to_string(context.join(DIFF_FILE))
        .map_err(|e| format!("couldn't read the PR's diff back to check it: {e}"))?;
    let finding = scan("the PR title", head.title.as_bytes(), &held)
        .or_else(|| scan("the PR body", head.body.as_bytes(), &held))
        .or_else(|| scan_diff(&diff, &held));
    let found = finding.map(|f| {
        format!(
            "The PR carries {}. It is on {} already: remove it from the branch's history \
             and replace the credential if it's real.",
            f.located(),
            forge_name(run)
        )
    });
    // The diff file stops at the reviewer's cap, so lines past it went
    // unchecked.
    Ok(found.or_else(|| {
        diff_truncated.then(|| {
            "Credential scan incomplete: the diff was too large to check whole.".to_string()
        })
    }))
}

/// [`advance`] behind a named future type, so a run that ends can settle
/// itself: `advance` starts runs, and a future can't contain itself.
fn advance_boxed(state: AppState, ticket_id: Uuid) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        if let Err(e) = advance(&state, ticket_id).await {
            tracing::warn!("[factory] couldn't settle the PR review of ticket {ticket_id}: {e}");
        }
    })
}

/// The attempt being settled and what it belongs to.
struct Settling<'a> {
    run: &'a FactoryRun,
    step_id: Uuid,
    workspace: Uuid,
    attempt: &'a Attempt,
    /// The app's reason a person must look.
    app_flag: Option<&'a str>,
}

/// Settles an attempt that answered, then moves the run on: to the user
/// when the reviewer or the app wants a person, back to the builder on a fix
/// with rounds left, to the user when the rounds ran out, and on a pass to
/// its ship stream.
async fn settle_answer(
    state: &AppState,
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    ctx: &Settling<'_>,
    answer: ReviewerAnswer,
) -> sqlx::Result<()> {
    let db = pool(state)?;
    let run = ctx.run;
    let settled = sqlx::query(
        "UPDATE factory_pr_reviews
         SET verdict = $2, findings = $3, criteria_results = $4, needs_human = $5,
             needs_human_reason = $6, app_flag = $7, uncovered = $8, ledger_notes = $9,
             covered = $10, comments_note = $11, finished_at = now()
         WHERE id = $1 AND verdict IS NULL AND error IS NULL",
    )
    .bind(ctx.attempt.id)
    .bind(answer.verdict.as_str())
    .bind(Json(&answer.findings))
    .bind(Json(&answer.criteria_results))
    .bind(answer.needs_human)
    .bind(answer.needs_human_reason.as_deref())
    .bind(ctx.app_flag)
    .bind(Json(&answer.uncovered))
    .bind(Json(&answer.ledger_notes))
    .bind(Json(&answer.covered))
    .bind(answer.comments_note.as_deref())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if settled != 1 {
        return Ok(());
    }
    let summary = match answer.verdict {
        PrVerdict::Pass => "The PR reviewer passed the PR.".to_string(),
        PrVerdict::Fix => format!(
            "The PR reviewer asked for fixes ({} found).",
            answer.findings.len()
        ),
    };
    end_review_step(
        &mut tx,
        EndedStep {
            id: ctx.step_id,
            status: StepStatus::Done,
            summary: &summary,
        },
    )
    .await?;
    record_ticket_event(&mut *tx, run, "pr_reviewed", Some(answer.verdict.as_str())).await?;

    let needs_person = answer.needs_human || ctx.app_flag.is_some();
    let fix = answer.verdict == PrVerdict::Fix;
    if !needs_person && !fix {
        if !pass_pr_review_in(&mut tx, run.ticket.id).await? {
            return Ok(());
        }
        tx.commit().await?;
        hand_off_and_notify(state, run.ticket.id).await;
        return Ok(());
    }
    // Round N's fix is the Nth send-back, so N rounds allow N send-backs.
    if fix && !needs_person && ctx.attempt.round <= fix_rounds(run) {
        if !back_to_build(&mut tx, run).await? {
            return Ok(());
        }
        start_step(
            &mut tx,
            run.id,
            Some(run.ticket.id),
            StepKind::Build,
            ctx.workspace,
        )
        .await?;
        tx.commit().await?;
        let pr_number = run.ticket.pr_number.unwrap_or_default();
        let message = pr_fix_message(
            pr_number,
            &fenced_findings(&answer.findings),
            run.ticket.github_identity(),
        );
        let delivered = send_step_message(state, run.id, ctx.workspace, &message).await;
        let detail = if delivered {
            "delivered"
        } else {
            "not delivered"
        };
        if let Err(e) = record_ticket_event(db, run, "pr_sent_back", Some(detail)).await {
            tracing::warn!("[factory] couldn't record the PR reviewer's send-back: {e}");
        }
        return Ok(());
    }

    let request = unresolved_request(run, ctx.app_flag, &answer);
    let notes = answer.request_notes(run.criteria_before(run.ticket.id));
    let options = [FIX_AGAIN_OPTION, SHIP_AS_IS_OPTION, FAIL_OPTION].map(|label| RequestOption {
        label: label.into(),
        recommended: label == request.recommended,
    });
    let filed = insert_run_request(
        &mut tx,
        &NewRunRequest {
            run_id: run.id,
            ticket_id: Some(run.ticket.id),
            step_id: Some(ctx.step_id),
            kind: RequestKind::Escalation,
            title: &request.title,
            body: &request.body,
            body_source: BodySource::App,
            purpose: RequestPurpose::PrReviewUnresolved,
            checker_notes: notes.as_deref(),
            options: &options,
        },
    )
    .await?
    .ok_or_else(|| {
        sqlx::Error::Protocol(format!(
            "couldn't file the PR review's request for run {}",
            run.id
        ))
    })?;
    tx.commit().await?;
    ring_for(db, filed).await;
    Ok(())
}

/// The app's words for a PR review the user has to settle.
struct Unresolved {
    title: String,
    body: String,
    recommended: &'static str,
}

fn unresolved_request(
    run: &FactoryRun,
    app_flag: Option<&str>,
    answer: &ReviewerAnswer,
) -> Unresolved {
    let ship = if run.ticket.github_identity() == GithubIdentity::App {
        "Ship it as is asks for your approval of the PR; the factory merges it once you approve \
         and CI passes."
    } else {
        "Ship it as is hands the PR to a ship stream; you still merge it."
    };
    let choices = format!("{ship} Fix again sends what you write to the builder.");
    let left_out: String = answer
        .ledger_notes
        .iter()
        .map(|note| format!(" {note}"))
        .collect();
    if let Some(flag) = app_flag {
        return Unresolved {
            title: format!("Factory PR needs a person: {}", ticket(run)),
            body: format!(
                "{flag}{left_out} A person looks at changes like these before they ship. {choices}"
            ),
            recommended: SHIP_AS_IS_OPTION,
        };
    }
    if answer.needs_human {
        return Unresolved {
            title: format!("Factory PR needs a person: {}", ticket(run)),
            body: format!(
                "The PR reviewer wants a person to look at this pull request before it ships. \
                 {choices}{left_out}"
            ),
            recommended: SHIP_AS_IS_OPTION,
        };
    }
    Unresolved {
        title: format!("Factory PR still has review findings: {}", ticket(run)),
        body: format!(
            "The PR reviewer still wants fixes after the line's {} fix round(s). Fix again sends \
             what you write to the builder, and the reviewer gets its rounds again. {ship}{left_out}",
            fix_rounds(run)
        ),
        recommended: FIX_AGAIN_OPTION,
    }
}

/// After a run's review passed: its PR goes to a ship stream, which tells
/// the user it is ready. A failed hand-off is logged: the tick hands off a
/// `pr_open` run with no stream on its next pass.
async fn hand_off_and_notify(state: &AppState, ticket_id: Uuid) {
    if let Err(e) = hand_off(state, ticket_id).await {
        tracing::warn!("[factory] couldn't hand ticket {ticket_id}'s PR to a ship stream: {e}");
    }
    tick_soon(state);
}

/// After an attempt failed: another try while the round has one left,
/// otherwise the review step ends and the user decides.
async fn settle_failure(
    state: &AppState,
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    run: &FactoryRun,
    step_id: Uuid,
    workspace: Uuid,
) -> sqlx::Result<Due> {
    let (failed, last_error) = failures(&mut tx, Review::Pr, step_id).await?;
    if failed < ATTEMPTS_PER_ROUND {
        tx.commit().await?;
        return Ok(Due::Start { step_id, workspace });
    }
    let why = failure_reason(last_error.as_deref().unwrap_or_default());
    let summary = format!("The PR reviewer failed twice: {why}.");
    end_review_step(
        &mut tx,
        EndedStep {
            id: step_id,
            status: StepStatus::Failed,
            summary: &summary,
        },
    )
    .await?;
    let title = format!("Factory PR review failed: {}", ticket(run));
    let body = format!(
        "The PR reviewer couldn't review the pull request, twice: {why}. The run waits until \
         you choose. Review again runs the reviewer once more."
    );
    let request = insert_run_request(
        &mut tx,
        &NewRunRequest {
            run_id: run.id,
            ticket_id: Some(run.ticket.id),
            step_id: Some(step_id),
            kind: RequestKind::Escalation,
            title: &title,
            body: &body,
            body_source: BodySource::App,
            purpose: RequestPurpose::PrReviewFailed,
            checker_notes: None,
            options: &[
                RequestOption {
                    label: REVIEW_AGAIN_OPTION.into(),
                    recommended: true,
                },
                RequestOption {
                    label: FAIL_OPTION.into(),
                    recommended: false,
                },
            ],
        },
    )
    .await?
    .ok_or_else(|| {
        sqlx::Error::Protocol(format!(
            "couldn't file the failed PR review's escalation for run {}",
            run.id
        ))
    })?;
    tx.commit().await?;
    ring_for(pool(state)?, request).await;
    Ok(Due::Nothing)
}

/// For a ticket that ended: closes its reviewer attempts in flight and stops
/// their runs here.
pub async fn cancel_reviewer(state: &AppState, run: &FactoryRun) {
    cancel_attempts(state, Review::Pr, run).await;
    let Ok(db) = pool(state) else {
        return;
    };
    let attempts: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM factory_pr_reviews WHERE ticket_id = $1")
            .bind(run.ticket.id)
            .fetch_all(db)
            .await
            .unwrap_or_default();
    for attempt in attempts {
        clear_head_bell(db, attempt).await;
    }
}

/// The user's answer to a PR review request: after the reviewer failed
/// twice, run it again or fail the run; after it stayed unresolved, another
/// round of fixes, ship as is, or fail the run.
pub(super) async fn answer_pr_review(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let unresolved = request.purpose == RequestPurpose::PrReviewUnresolved.as_str();
    match choice {
        Some(FAIL_OPTION) => fail_from_request(state, request, text, via, FAILED_BY_USER).await,
        Some(REVIEW_AGAIN_OPTION) if !unresolved => review_again(state, request, text, via).await,
        Some(FIX_AGAIN_OPTION) if unresolved => fix_again(state, request, text, via).await,
        Some(SHIP_AS_IS_OPTION) if unresolved => ship_as_is(state, request, text, via).await,
        _ => Err(choose_one_of(request)),
    }
}

/// Locks the run and records the answer, refusing when the run left PR
/// review or the request was already settled.
async fn take_answer(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
    choice: &str,
) -> Result<FactoryRun, AnswerError> {
    let run = lock_run_of(tx, request).await?;
    if !record_answer(tx, request.id, text, Some(choice), via).await? {
        return Err(AnswerError::Closed);
    }
    if run.status != "building" || run.stage() != Some(Stage::PrReview) {
        return Err(AnswerError::Closed);
    }
    Ok(run)
}

/// A new review step, which the next [`advance`] starts.
async fn review_again(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = take_answer(&mut tx, request, text, via, REVIEW_AGAIN_OPTION).await?;
    let Some(workspace) = run.ticket.workspace_id else {
        return Err(AnswerError::Invalid(
            "the build workspace is gone, so the PR can't be reviewed; fail the run instead".into(),
        ));
    };
    start_step(
        &mut tx,
        run.id,
        Some(run.ticket.id),
        StepKind::PrReview,
        workspace,
    )
    .await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    tick_soon(state);
    Ok(Answered::Restarted)
}

/// Another round of fixes, with the user's words for the builder.
async fn fix_again(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let Some(answer) = text else {
        return Err(AnswerError::Invalid(
            "write what the builder should fix".into(),
        ));
    };
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = take_answer(&mut tx, request, text, via, FIX_AGAIN_OPTION).await?;
    let (Some(workspace), Some(pr_number)) = (run.ticket.workspace_id, run.ticket.pr_number) else {
        return Err(AnswerError::Invalid(
            "the build workspace is gone, so nothing can fix the PR; fail the run instead".into(),
        ));
    };
    if !back_to_build(&mut tx, &run).await? {
        return Err(AnswerError::Closed);
    }
    start_step(
        &mut tx,
        run.id,
        Some(run.ticket.id),
        StepKind::Build,
        workspace,
    )
    .await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    let delivered = send_step_message(
        state,
        run.id,
        workspace,
        &user_fix_message(pr_number, answer, run.ticket.github_identity()),
    )
    .await;
    tick_soon(state);
    Ok(Answered::Resumed { delivered })
}

/// Ends the review as passed on the user's say-so.
async fn ship_as_is(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = take_answer(&mut tx, request, text, via, SHIP_AS_IS_OPTION).await?;
    if !pass_pr_review_in(&mut tx, run.ticket.id).await? {
        return Err(AnswerError::Closed);
    }
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    hand_off_and_notify(state, run.ticket.id).await;
    Ok(Answered::Shipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn needs_human() -> ReviewerAnswer {
        ReviewerAnswer {
            verdict: PrVerdict::Pass,
            needs_human: true,
            needs_human_reason: None,
            findings: Vec::new(),
            criteria_results: Vec::new(),
            asked_by_ticket: Vec::new(),
            uncovered: Vec::new(),
            covered: Vec::new(),
            ledger_notes: Vec::new(),
            comments_note: None,
        }
    }

    #[test]
    fn an_app_runs_escalation_says_the_factory_merges_after_approval() {
        let mut run = FactoryRun::for_tests();
        run.ticket.github_identity = Some("app".into());
        let body = unresolved_request(&run, None, &needs_human()).body;
        assert!(body.contains("asks for your approval"), "{body}");
        assert!(!body.contains("ship stream"), "{body}");

        run.ticket.github_identity = None;
        let body = unresolved_request(&run, None, &needs_human()).body;
        assert!(body.contains("you still merge it"), "{body}");
    }
}
