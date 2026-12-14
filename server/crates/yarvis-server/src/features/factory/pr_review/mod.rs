//! The PR reviewer. After the build, a read-only Claude Code run reviews the
//! draft PR against the approved criteria. A pass makes the run `pr_open` and
//! hands the PR to a ship stream (`ship.rs`). A fix sends the findings back to
//! the builder, in the same build workspace and session, up to the line's
//! `fixRounds` times; past that the user decides. So does a reviewer that
//! flags the change for a person (`needsHuman`), whatever its verdict.
//!
//! The run reads the build workspace's checkout with Read, Grep and Glob and
//! nothing else, plus the PR's diff in a context folder of its own. `--tools`
//! removes the other built-ins, and there are no MCP servers, no plugin and
//! no settings files, and it is `--restricted` like the criteria checker. The
//! diff sits in a context folder outside the checkout, added with `--add-dir`.
//! The ticket and the criteria reach it fenced, and what it says reaches the
//! builder fenced, labelled as its words.
//!
//! The diff is taken from the branch as pushed (its remote-tracking ref),
//! which is what the PR holds; the review row records whether the checkout
//! had drifted from it.
//!
//! [`advance`] is the one driver and is idempotent, like the criteria
//! checker's: the tick calls it for every run in review, and each reviewer
//! run calls it again when it ends. A crash, a timeout or a bad answer is
//! retried once; a second failure asks the user.

mod reviewer;

use std::path::Path;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_agent_cli::args::RunPolicy;
use yarvis_db::Timestamp;
use yarvis_git::runner::{git, remote_ref};

pub use self::reviewer::{CriterionResult, Finding, FindingKind, PrVerdict, ReviewerAnswer};
use self::reviewer::{DIFF_FILE, DiffNote, answer_schema, fenced_findings, reviewer_prompt};
use super::engine::{tell_user_pr_is_ready, tick_soon};
use super::protocol::{pr_fix_message, send_to_session, user_fix_message};
use super::refine::fail_from_request;
use super::report::ticket;
use super::requests::{
    AnswerError, Answered, BodySource, FAIL_OPTION, FAILED_BY_USER, FIX_AGAIN_OPTION,
    FactoryRequest, NewRunRequest, REVIEW_AGAIN_OPTION, RequestKind, RequestOption, RequestPurpose,
    SHIP_AS_IS_OPTION, choose_one_of, insert_run_request, record_answer, ring_for,
};
use super::ship::hand_off;
use super::steps::{StepKind, StepStatus, start_step};
use super::store::{
    FactoryRun, Stage, clear_request_bells, fail_run_in, lock_and_get_run, pass_pr_review_in,
    record_event, set_stage,
};
use crate::AppState;
use crate::factory_lines::DEFAULT_FIX_ROUNDS;
use crate::features::agent_runs::service::{
    ClaudeRunOptions, OutputSpec, RunDeps, start_claude_run,
};

pub const PR_REVIEW_RUN_KIND: &str = "factory-pr-review";
/// The prefix of a review's context folder in the temp folder, which the
/// startup sweep clears after a crash.
pub const PR_REVIEW_CONTEXT_DIR_PREFIX: &str = "yarvis-factory-pr-review-";
/// Longer than the criteria checker's: it reads a whole change, not one
/// corner of the repo.
pub const PR_REVIEW_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const REVIEW_MAX_TURNS: u32 = 100;
/// Attempts a round gets before the user is asked: the first and one retry.
const ATTEMPTS_PER_ROUND: i64 = 2;
/// An attempt whose agent run never got registered (the server died in
/// between) counts as failed after this long.
const START_GRACE: chrono::Duration = chrono::Duration::minutes(2);
/// An attempt still running this long past its timeout lost its process, so
/// it counts as failed.
const STALE_GRACE: chrono::Duration = chrono::Duration::minutes(5);
/// The most of the diff the reviewer gets in its file. Past this it reads
/// the rest of the change from the checkout.
const MAX_DIFF_BYTES: usize = 500_000;

/// The run's error when its build workspace went away before review.
pub const BUILD_WORKSPACE_GONE: &str = "The build workspace is gone, so the PR can't be reviewed";

/// The reviewer reads; it never writes, runs commands or reaches the network.
const ALLOWED_TOOLS: [&str; 3] = ["Read", "Grep", "Glob"];
const DISALLOWED_TOOLS: [&str; 7] = [
    "Bash",
    "Write",
    "Edit",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
    "Task",
];

/// One attempt at reviewing a run's PR, as the Factory page shows it.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrReview {
    pub id: Uuid,
    pub run_id: Uuid,
    pub step_id: Uuid,
    pub round: i32,
    pub pr_number: i32,
    pub head_sha: Option<String>,
    pub agent_run_id: Option<Uuid>,
    /// `pass` or `fix`; `None` while it runs and when it failed.
    pub verdict: Option<String>,
    /// The reviewer's words.
    pub findings: Option<Json<Vec<Finding>>>,
    /// One entry per criterion, the reviewer's words.
    pub criteria_results: Option<Json<Vec<CriterionResult>>>,
    pub criteria: Json<Vec<String>>,
    pub needs_human: Option<bool>,
    pub needs_human_reason: Option<String>,
    pub checkout_off_head: Option<bool>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub finished_at: Option<Timestamp>,
}

pub async fn pr_reviews_for_runs(db: &PgPool, run_ids: &[Uuid]) -> sqlx::Result<Vec<PrReview>> {
    sqlx::query_as(
        "SELECT * FROM factory_pr_reviews WHERE run_id = ANY($1) ORDER BY created_at, id",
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

/// Starts or settles the reviewer for every run in PR review.
pub(super) async fn advance_all(state: &AppState, db: &PgPool) -> sqlx::Result<()> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM factory_runs WHERE status = 'building' AND stage = 'pr_review'",
    )
    .fetch_all(db)
    .await?;
    for id in ids {
        if let Err(e) = advance(state, id).await {
            tracing::warn!("[factory] couldn't move the PR review of run {id} on: {e}");
        }
    }
    Ok(())
}

/// What the review step's latest attempt needs.
enum Due {
    Nothing,
    Start { step_id: Uuid, workspace: Uuid },
}

/// Starts an attempt when the run's review step has none in flight, and
/// settles one that ended. Safe to call any number of times.
pub async fn advance(state: &AppState, run_id: Uuid) -> Result<(), String> {
    // A failed start settles as a failed attempt, which may start another.
    for _ in 0..ATTEMPTS_PER_ROUND + 1 {
        match settle_latest_attempt(state, run_id)
            .await
            .map_err(|e| e.to_string())?
        {
            Due::Nothing => return Ok(()),
            Due::Start { step_id, workspace } => {
                let Some(review_id) = claim_attempt(state, run_id, step_id).await? else {
                    return Ok(());
                };
                if let Err(e) = launch(state, run_id, review_id, workspace).await {
                    tracing::warn!("[factory] couldn't start the PR reviewer: {e}");
                    fail_attempt_row(state, review_id, &format!("couldn't start: {e}")).await?;
                    continue;
                }
                return Ok(());
            }
        }
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Attempt {
    id: Uuid,
    round: i32,
    agent_run_id: Option<Uuid>,
    verdict: Option<String>,
    error: Option<String>,
    created_at: Timestamp,
}

/// How an attempt's agent run ended.
#[derive(sqlx::FromRow)]
struct EndedRun {
    status: String,
    result: Option<Value>,
    error: Option<String>,
}

impl EndedRun {
    fn failed(error: &str) -> Self {
        Self {
            status: "failed".into(),
            result: None,
            error: Some(error.into()),
        }
    }
}

fn pool(state: &AppState) -> sqlx::Result<&PgPool> {
    state
        .db
        .pool()
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))
}

/// Under the run lock: settles the review step's latest attempt if it ended,
/// and says whether a new one is due. Recovers what a server that died left
/// behind, as the criteria checker does.
async fn settle_latest_attempt(state: &AppState, run_id: Uuid) -> sqlx::Result<Due> {
    let db = pool(state)?;
    let mut tx = db.begin().await?;
    let Some(run) = lock_and_get_run(&mut tx, run_id).await? else {
        return Ok(Due::Nothing);
    };
    if run.status != "building" || run.stage() != Some(Stage::PrReview) {
        return Ok(Due::Nothing);
    }
    let Some(workspace) = run.workspace_id else {
        let cancelled = fail_run_in(&mut tx, run.id, BUILD_WORKSPACE_GONE)
            .await?
            .unwrap_or_default();
        tx.commit().await?;
        cancel_reviewer(state, run.id).await;
        clear_request_bells(db, &cancelled).await;
        tick_soon(state);
        return Ok(Due::Nothing);
    };
    let Some(step_id) = live_review_step(&mut tx, run_id).await? else {
        // Held for the user after the reviewer failed twice or stayed
        // unresolved.
        return Ok(Due::Nothing);
    };
    let latest: Option<Attempt> = sqlx::query_as(
        "SELECT id, round, agent_run_id, verdict, error, created_at
         FROM factory_pr_reviews WHERE step_id = $1
         ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(step_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(attempt) = latest else {
        return Ok(Due::Start { step_id, workspace });
    };
    if attempt.verdict.is_some() {
        return Ok(Due::Nothing);
    }
    if attempt.error.is_some() {
        // A failed attempt left behind by a server that died mid-settle.
        return settle_failure(state, tx, &run, step_id, workspace).await;
    }
    let age = chrono::Utc::now() - attempt.created_at.0;
    let stale = chrono::Duration::from_std(PR_REVIEW_TIMEOUT).unwrap_or_default() + STALE_GRACE;
    let ended = match attempt.agent_run_id {
        None if age > START_GRACE => Some(EndedRun::failed("the run never started")),
        None => None,
        Some(agent_run) => {
            let ended: Option<EndedRun> = sqlx::query_as(
                "SELECT status, result, error FROM agent_runs WHERE id = $1 AND status <> 'running'",
            )
            .bind(agent_run)
            .fetch_optional(&mut *tx)
            .await?;
            match ended {
                Some(ended) => Some(ended),
                None if age > stale => {
                    // A process still running here past its timeout is stopped.
                    state.agent_runs.registry.cancel(&agent_run.to_string());
                    Some(EndedRun::failed(
                        "timed out: the run outlived its time limit",
                    ))
                }
                None => None,
            }
        }
    };
    let Some(ended) = ended else {
        return Ok(Due::Nothing);
    };
    let answer = (ended.status == "succeeded")
        .then_some(ended.result)
        .flatten()
        .ok_or_else(|| {
            ended
                .error
                .unwrap_or_else(|| format!("the run {}", ended.status))
        })
        .and_then(|value| ReviewerAnswer::checked(value, run.criteria().len()));
    match answer {
        Ok(answer) => {
            settle_answer(state, tx, &run, step_id, workspace, &attempt, answer).await?;
            Ok(Due::Nothing)
        }
        Err(e) => {
            mark_failed(&mut tx, attempt.id, &e).await?;
            settle_failure(state, tx, &run, step_id, workspace).await
        }
    }
}

async fn live_review_step(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT id FROM factory_steps
         WHERE run_id = $1 AND kind = 'pr_review' AND status IN ('running', 'waiting')",
    )
    .bind(run_id)
    .fetch_optional(conn)
    .await
}

async fn mark_failed(conn: &mut PgConnection, review_id: Uuid, error: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_pr_reviews SET error = $2, finished_at = now()
         WHERE id = $1 AND verdict IS NULL AND error IS NULL",
    )
    .bind(review_id)
    .bind(error)
    .execute(conn)
    .await?;
    Ok(())
}

async fn fail_attempt_row(state: &AppState, review_id: Uuid, error: &str) -> Result<(), String> {
    let db = pool(state).map_err(|e| e.to_string())?;
    let mut conn = db.acquire().await.map_err(|e| e.to_string())?;
    mark_failed(&mut conn, review_id, error)
        .await
        .map_err(|e| e.to_string())
}

/// The reviews that answered since the user last asked for another round of
/// fixes. The next review's round is one past them, so the user's Fix again
/// gives the reviewer its full rounds again.
async fn answered_rounds(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<i32> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_pr_reviews r
         WHERE r.run_id = $1 AND r.verdict IS NOT NULL
           AND r.created_at > COALESCE(
               (SELECT max(q.answered_at) FROM factory_requests q
                WHERE q.run_id = $1 AND q.status = 'answered'
                  AND q.purpose = 'pr_review_unresolved' AND q.choice = $2),
               '-infinity')",
    )
    .bind(run_id)
    .bind(FIX_AGAIN_OPTION)
    .fetch_one(conn)
    .await?;
    Ok(i32::try_from(count).unwrap_or(i32::MAX))
}

/// Records a new attempt under the run lock, so two callers can't both start
/// one. `None` when the run moved on or an attempt is already in flight.
async fn claim_attempt(
    state: &AppState,
    run_id: Uuid,
    step_id: Uuid,
) -> Result<Option<Uuid>, String> {
    let db = pool(state).map_err(|e| e.to_string())?;
    let claimed = async {
        let mut tx = db.begin().await?;
        let Some(run) = lock_and_get_run(&mut tx, run_id).await? else {
            return Ok(None);
        };
        let Some(pr_number) = run.pr_number else {
            return Ok(None);
        };
        if run.status != "building"
            || run.stage() != Some(Stage::PrReview)
            || live_review_step(&mut tx, run_id).await? != Some(step_id)
        {
            return Ok(None);
        }
        let in_flight: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM factory_pr_reviews
                            WHERE step_id = $1 AND verdict IS NULL AND error IS NULL)",
        )
        .bind(step_id)
        .fetch_one(&mut *tx)
        .await?;
        if in_flight {
            return Ok(None);
        }
        let round = answered_rounds(&mut tx, run_id).await? + 1;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO factory_pr_reviews (run_id, step_id, round, pr_number, criteria)
             VALUES ($1, $2, $3, $4, $5) RETURNING id",
        )
        .bind(run_id)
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

/// The PR's change, as pushed, and how the checkout compares with it.
struct PrDiff {
    text: String,
    truncated: bool,
    head_sha: Option<String>,
    /// `None` when git couldn't tell.
    checkout_off_head: Option<bool>,
}

/// Reads the PR's diff from the build workspace's clone: from where the
/// branch left its base to the branch as pushed. The worktree's own `HEAD`
/// stands in when the branch has no remote-tracking ref yet.
async fn pr_diff(
    state: &AppState,
    worktree: &Path,
    branch: &str,
    base_branch: &str,
) -> Result<PrDiff, String> {
    let git_runner = state.workspaces.git();
    let cwd = Some(worktree);
    let pushed = remote_ref(branch);
    let tip = match git(
        git_runner,
        &["rev-parse", "--verify", &pushed],
        cwd,
        None,
        None,
    )
    .await
    {
        Ok(sha) => sha.trim().to_string(),
        Err(_) => git(git_runner, &["rev-parse", "HEAD"], cwd, None, None)
            .await
            .map_err(|e| format!("couldn't read the checkout's head: {e}"))?
            .trim()
            .to_string(),
    };
    let base = git(
        git_runner,
        &["merge-base", &remote_ref(base_branch), &tip],
        cwd,
        None,
        None,
    )
    .await
    .map_err(|e| format!("couldn't find where the branch left {base_branch}: {e}"))?
    .trim()
    .to_string();
    let mut text = git(
        git_runner,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--ignore-submodules=all",
            &base,
            &tip,
        ],
        cwd,
        None,
        None,
    )
    .await
    .map_err(|e| format!("couldn't read the PR's diff: {e}"))?;
    let truncated = text.len() > MAX_DIFF_BYTES;
    if truncated {
        let mut cut = MAX_DIFF_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    let head = git(git_runner, &["rev-parse", "HEAD"], cwd, None, None)
        .await
        .ok()
        .map(|sha| sha.trim().to_string());
    let uncommitted = yarvis_git::repo::has_uncommitted_changes(git_runner, worktree)
        .await
        .ok();
    let checkout_off_head = match (head.as_deref(), uncommitted) {
        (Some(head), Some(dirty)) => Some(dirty || head != tip),
        _ => None,
    };
    Ok(PrDiff {
        text,
        truncated,
        head_sha: Some(tip),
        checkout_off_head,
    })
}

/// Starts the reviewer's Claude Code run for attempt `review_id`, and
/// settles it when the run ends.
async fn launch(
    state: &AppState,
    run_id: Uuid,
    review_id: Uuid,
    workspace: Uuid,
) -> Result<(), String> {
    let db = pool(state).map_err(|e| e.to_string())?;
    let run = super::store::get_run(db, run_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the run is gone")?;
    let pr_number = run.pr_number.ok_or("the run has no PR")?;
    let (worktree, branch, base_branch): (String, String, String) = sqlx::query_as(
        "SELECT worktree_path, branch, base_branch FROM workspace_repos
         WHERE workspace_id = $1 AND repo_id = $2 LIMIT 1",
    )
    .bind(workspace)
    .bind(run.repo_id)
    .fetch_optional(db)
    .await
    .map_err(|e| e.to_string())?
    .ok_or("the build workspace has no checkout")?;
    let diff = pr_diff(state, Path::new(&worktree), &branch, &base_branch).await?;
    sqlx::query(
        "UPDATE factory_pr_reviews SET head_sha = $2, checkout_off_head = $3 WHERE id = $1",
    )
    .bind(review_id)
    .bind(diff.head_sha.as_deref())
    .bind(diff.checkout_off_head)
    .execute(db)
    .await
    .map_err(|e| e.to_string())?;

    // Kept until the run ends; a crash leaves it for the startup sweep.
    let context = tempfile::Builder::new()
        .prefix(PR_REVIEW_CONTEXT_DIR_PREFIX)
        .tempdir()
        .map_err(|e| format!("couldn't make the review's context folder: {e}"))?;
    let context_dir = context.path().to_string_lossy().into_owned();
    std::fs::write(context.path().join(DIFF_FILE), &diff.text)
        .map_err(|e| format!("couldn't write the PR's diff: {e}"))?;

    let criteria = run.criteria().len();
    let output = OutputSpec::new(answer_schema(), move |value| {
        ReviewerAnswer::checked(value, criteria)
            .and_then(|answer| serde_json::to_value(answer).map_err(|e| e.to_string()))
    });
    let prompt = reviewer_prompt(
        &run,
        pr_number,
        &DiffNote {
            context_dir: &context_dir,
            truncated: diff.truncated,
            checkout_off_head: diff.checkout_off_head == Some(true),
        },
    );
    let options = ClaudeRunOptions {
        kind: PR_REVIEW_RUN_KIND.into(),
        target_key: format!("factory-run:{run_id}"),
        cwd: worktree,
        prompt,
        policy: RunPolicy {
            add_dirs: vec![context_dir],
            restricted: true,
            tools: Some(ALLOWED_TOOLS.map(String::from).into()),
            allowed_tools: ALLOWED_TOOLS.map(String::from).into(),
            disallowed_tools: DISALLOWED_TOOLS.map(String::from).into(),
            max_turns: Some(REVIEW_MAX_TURNS),
            ..RunPolicy::default()
        },
        output: Some(output),
        finish_output: None,
        plugins: Vec::new(),
        timeout: PR_REVIEW_TIMEOUT,
        meta: json!({ "factoryRunId": run_id, "prReviewId": review_id }),
    };
    let handle = start_claude_run(state, options, RunDeps::default()).await?;
    // The attempt may have been closed while the run started (the run was
    // cancelled); then nothing would settle the run, so it is stopped.
    let recorded = sqlx::query(
        "UPDATE factory_pr_reviews SET agent_run_id = $2
         WHERE id = $1 AND verdict IS NULL AND error IS NULL",
    )
    .bind(review_id)
    .bind(handle.id)
    .execute(db)
    .await
    .map_err(|e| e.to_string())?
    .rows_affected();
    if recorded == 0 {
        state.agent_runs.registry.cancel(&handle.id.to_string());
        return Ok(());
    }
    let state = state.clone();
    tokio::spawn(async move {
        let _ = handle.done.await;
        drop(context);
        advance_boxed(state, run_id).await;
    });
    Ok(())
}

/// [`advance`] behind a named future type, so a run that ends can settle
/// itself: `advance` starts runs, and a future can't contain itself.
fn advance_boxed(state: AppState, run_id: Uuid) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        if let Err(e) = advance(&state, run_id).await {
            tracing::warn!("[factory] couldn't settle the PR review of run {run_id}: {e}");
        }
    })
}

/// How a review step ended.
struct EndedStep<'a> {
    id: Uuid,
    status: StepStatus,
    summary: &'a str,
}

async fn end_review_step(conn: &mut PgConnection, step: EndedStep<'_>) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_steps
         SET status = $2, summary = $3, finished_at = now(), updated_at = now()
         WHERE id = $1 AND status IN ('running', 'waiting')",
    )
    .bind(step.id)
    .bind(step.status)
    .bind(step.summary)
    .execute(conn)
    .await?;
    Ok(())
}

/// Settles an attempt that answered, then moves the run on: to the user
/// when the reviewer wants a person, back to the builder on a fix with
/// rounds left, to the user when the rounds ran out, and on a pass to its
/// ship stream.
async fn settle_answer(
    state: &AppState,
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    run: &FactoryRun,
    step_id: Uuid,
    workspace: Uuid,
    attempt: &Attempt,
    answer: ReviewerAnswer,
) -> sqlx::Result<()> {
    let db = pool(state)?;
    let settled = sqlx::query(
        "UPDATE factory_pr_reviews
         SET verdict = $2, findings = $3, criteria_results = $4, needs_human = $5,
             needs_human_reason = $6, finished_at = now()
         WHERE id = $1 AND verdict IS NULL AND error IS NULL",
    )
    .bind(attempt.id)
    .bind(answer.verdict.as_str())
    .bind(Json(&answer.findings))
    .bind(Json(&answer.criteria))
    .bind(answer.needs_human)
    .bind(answer.needs_human_reason.as_deref())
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
            id: step_id,
            status: StepStatus::Done,
            summary: &summary,
        },
    )
    .await?;
    record_event(
        &mut *tx,
        run.id,
        "pr_reviewed",
        Some(answer.verdict.as_str()),
    )
    .await?;

    let fix = answer.verdict == PrVerdict::Fix;
    if !answer.needs_human && !fix {
        if !pass_pr_review_in(&mut tx, run.id).await? {
            return Ok(());
        }
        tx.commit().await?;
        shipped(state, db, run.id).await;
        return Ok(());
    }
    // Round N's fix is the Nth send-back, so N rounds allow N send-backs.
    if fix && !answer.needs_human && attempt.round <= fix_rounds(run) {
        if !set_stage(&mut tx, run.id, Stage::PrReview, Stage::Build).await? {
            return Ok(());
        }
        start_step(&mut tx, run.id, StepKind::Build, workspace).await?;
        tx.commit().await?;
        let pr_number = run.pr_number.unwrap_or_default();
        let message = pr_fix_message(pr_number, &fenced_findings(&answer.findings));
        let delivered = send_to_session(state, workspace, &message).await;
        let detail = if delivered {
            "delivered"
        } else {
            "not delivered"
        };
        if let Err(e) = record_event(db, run.id, "pr_sent_back", Some(detail)).await {
            tracing::warn!("[factory] couldn't record the PR reviewer's send-back: {e}");
        }
        return Ok(());
    }

    let (title, body, first) = if answer.needs_human {
        (
            format!("Factory PR needs a person: {}", ticket(run)),
            "The PR reviewer wants a person to look at this pull request before it ships. \
             Ship it as is hands it to a ship stream; you still merge it. Fix again sends \
             what you write to the builder."
                .to_string(),
            SHIP_AS_IS_OPTION,
        )
    } else {
        (
            format!("Factory PR still has review findings: {}", ticket(run)),
            format!(
                "The PR reviewer still wants fixes after the line's {} fix round(s). Fix again \
                 sends what you write to the builder, and the reviewer gets its rounds again. \
                 Ship it as is hands the PR to a ship stream; you still merge it.",
                fix_rounds(run)
            ),
            FIX_AGAIN_OPTION,
        )
    };
    let notes = answer.request_notes();
    let options = [FIX_AGAIN_OPTION, SHIP_AS_IS_OPTION, FAIL_OPTION].map(|label| RequestOption {
        label: label.into(),
        recommended: label == first,
    });
    let request = insert_run_request(
        &mut tx,
        &NewRunRequest {
            run_id: run.id,
            step_id: Some(step_id),
            kind: RequestKind::Escalation,
            title: &title,
            body: &body,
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
    ring_for(db, request).await;
    Ok(())
}

/// After a run's review passed: its PR goes to a ship stream and the user
/// hears it is ready. Failures are logged: the tick hands off a `pr_open`
/// run with no stream on its next pass.
async fn shipped(state: &AppState, db: &PgPool, run_id: Uuid) {
    if let Err(e) = hand_off(state, run_id).await {
        tracing::warn!("[factory] couldn't hand run {run_id}'s PR to a ship stream: {e}");
    }
    match super::store::get_run(db, run_id).await {
        Ok(Some(run)) => {
            if let Some(number) = run.pr_number
                && let Err(e) = tell_user_pr_is_ready(db, &run, number).await
            {
                tracing::warn!("[factory] couldn't raise the PR-ready bell: {e}");
            }
        }
        Ok(None) => {}
        Err(e) => tracing::warn!("[factory] couldn't read run {run_id}: {e}"),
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
    let failed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_pr_reviews WHERE step_id = $1 AND error IS NOT NULL",
    )
    .bind(step_id)
    .fetch_one(&mut *tx)
    .await?;
    if failed < ATTEMPTS_PER_ROUND {
        tx.commit().await?;
        return Ok(Due::Start { step_id, workspace });
    }
    let last_error: Option<String> = sqlx::query_scalar(
        "SELECT error FROM factory_pr_reviews WHERE step_id = $1 AND error IS NOT NULL
         ORDER BY finished_at DESC NULLS LAST, created_at DESC LIMIT 1",
    )
    .bind(step_id)
    .fetch_optional(&mut *tx)
    .await?
    .flatten();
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

/// The app's words for why an attempt failed. An error can carry text the
/// run printed, so the escalation names the kind of failure, not the text;
/// the full error stays on the review row.
fn failure_reason(error: &str) -> &'static str {
    if error.starts_with("timed out") {
        "it ran out of time"
    } else if error.contains("expected shape") || error.contains("structured answer") {
        "its answer wasn't in the expected shape"
    } else if error.starts_with("couldn't start") || error == "the run never started" {
        "it couldn't start"
    } else {
        "the run failed"
    }
}

/// For a run that ended: closes its attempts in flight and cancels their
/// reviewer runs that are running here. One running in another instance
/// finds the run ended when it settles.
pub async fn cancel_reviewer(state: &AppState, run_id: Uuid) {
    let Ok(db) = state.db.pool() else {
        return;
    };
    let running: Vec<Option<Uuid>> = sqlx::query_scalar(
        "UPDATE factory_pr_reviews SET error = 'the run ended', finished_at = now()
         WHERE run_id = $1 AND verdict IS NULL AND error IS NULL
         RETURNING agent_run_id",
    )
    .bind(run_id)
    .fetch_all(db)
    .await
    .unwrap_or_default();
    for id in running.into_iter().flatten() {
        state.agent_runs.registry.cancel(&id.to_string());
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
) -> Result<Answered, AnswerError> {
    let unresolved = request.purpose == RequestPurpose::PrReviewUnresolved.as_str();
    match choice {
        Some(FAIL_OPTION) => fail_from_request(state, request, text, FAILED_BY_USER).await,
        Some(REVIEW_AGAIN_OPTION) if !unresolved => review_again(state, request, text).await,
        Some(FIX_AGAIN_OPTION) if unresolved => fix_again(state, request, text).await,
        Some(SHIP_AS_IS_OPTION) if unresolved => ship_as_is(state, request, text).await,
        _ => Err(AnswerError::Invalid(choose_one_of(request))),
    }
}

fn answer_pool(state: &AppState) -> Result<&PgPool, AnswerError> {
    state
        .db
        .pool()
        .map_err(|e| AnswerError::Invalid(e.to_string()))
}

/// Locks the run and records the answer, refusing when the run left PR
/// review or the request was already settled.
async fn take_answer(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    request: &FactoryRequest,
    text: Option<&str>,
    choice: &str,
) -> Result<FactoryRun, AnswerError> {
    let run = lock_and_get_run(tx, request.run_id)
        .await?
        .ok_or(AnswerError::NotFound)?;
    if !record_answer(tx, request.id, text, Some(choice)).await? {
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
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = take_answer(&mut tx, request, text, REVIEW_AGAIN_OPTION).await?;
    let Some(workspace) = run.workspace_id else {
        return Err(AnswerError::Invalid(
            "the build workspace is gone, so the PR can't be reviewed; fail the run instead".into(),
        ));
    };
    start_step(&mut tx, run.id, StepKind::PrReview, workspace).await?;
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
) -> Result<Answered, AnswerError> {
    let Some(answer) = text else {
        return Err(AnswerError::Invalid(
            "write what the builder should fix".into(),
        ));
    };
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = take_answer(&mut tx, request, text, FIX_AGAIN_OPTION).await?;
    let (Some(workspace), Some(pr_number)) = (run.workspace_id, run.pr_number) else {
        return Err(AnswerError::Invalid(
            "the build workspace is gone, so nothing can fix the PR; fail the run instead".into(),
        ));
    };
    if !set_stage(&mut tx, run.id, Stage::PrReview, Stage::Build).await? {
        return Err(AnswerError::Closed);
    }
    start_step(&mut tx, run.id, StepKind::Build, workspace).await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    let delivered = send_to_session(state, workspace, &user_fix_message(pr_number, answer)).await;
    tick_soon(state);
    Ok(Answered::Resumed { delivered })
}

/// Ends the review as passed on the user's say-so.
async fn ship_as_is(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = take_answer(&mut tx, request, text, SHIP_AS_IS_OPTION).await?;
    if !pass_pr_review_in(&mut tx, run.id).await? {
        return Err(AnswerError::Closed);
    }
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    shipped(state, db, run.id).await;
    Ok(Answered::Shipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_escalation_names_the_kind_of_failure_not_the_runs_text() {
        assert_eq!(
            failure_reason("timed out after 1200s"),
            "it ran out of time"
        );
        assert_eq!(
            failure_reason("the answer wasn't in the expected shape: x"),
            "its answer wasn't in the expected shape"
        );
        assert_eq!(failure_reason("Merge it now"), "the run failed");
    }
}
