//! The criteria checker. After refine, a read-only Claude Code run in the
//! planner's checkout judges the criteria against the ticket and the repo.
//! After breakdown, another judges the tickets against the criteria.
//!
//! A pass goes on to the review's gate (A for criteria, B for tickets) or past
//! it, as the line says. A revise sends the work back to the planner, up to
//! the line's `criteriaReviewRounds` times, and then the user decides at the
//! gate whatever the line says. So does a checker that flags something a
//! person must look at (`needsHuman`), whatever its verdict.
//!
//! The run gets Read, Grep and Glob and nothing else: `--tools` removes the
//! other built-ins, `--restricted` keeps the file tools in the checkout, and
//! there are no MCP servers (so no Yarvis memory), no plugin and no settings
//! files. The ticket and the criteria reach it fenced. What it says is
//! labelled as the checker's words wherever it shows, and reaches the planner
//! fenced.
//!
//! The planner's checkout is the one it read the repo in, so the checker is
//! told to judge the committed code, and the review row records whether the
//! checkout had uncommitted changes or local commits when it started.
//!
//! [`advance`] is the one driver and is idempotent: the tick calls it for
//! every run in review, and each checker run calls it again when it ends.
//! It starts an attempt when the review step has none in flight, and settles
//! one that ended. A crash, a timeout or a bad answer is retried once; a
//! second failure asks the user.

mod checker;

use std::time::Duration;

use futures_util::future::BoxFuture;
use serde::Serialize;
use serde_json::json;
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_agent_cli::args::RunPolicy;
use yarvis_db::Timestamp;

pub use self::checker::{CheckerAnswer, Evidence, Problem, ProblemKind, ReviewVerdict};
use self::checker::{
    Checkout, Subject, answer_schema, breakdown_prompt, checker_prompt, fenced_problems,
};
use super::breakdown::gate_b_or_build;
use super::engine::tick_soon;
use super::notes::send_step_message;
use super::protocol::{checker_breakdown_message, checker_send_back_message};
use super::refine::{GateReason, RefineSettings, fail_from_request, gate_or_build};
use super::requests::{
    AnswerError, AnswerVia, Answered, BodySource, FAIL_OPTION, FAILED_BY_USER, FactoryRequest,
    NewRunRequest, REFINE_AGAIN_OPTION, REVIEW_AGAIN_OPTION, RequestKind, RequestOption,
    RequestPurpose, SEND_BACK_OPTION, answer_pool, choose_one_of, insert_run_request,
    record_answer, ring_for,
};
use super::review_run::{
    ALLOWED_TOOLS, ATTEMPTS_PER_ROUND, Attempt, DISALLOWED_TOOLS, EndedStep, Review,
    attempt_in_flight, cancel_attempts, end_review_step, ended_run, fail_attempt_row,
    failure_reason, failures, latest_attempt, live_review_step, mark_failed, record_agent_run,
};
use super::steps::{StepKind, StepStatus, start_step};
use super::store::{
    FactoryRun, RefineResult, Stage, clear_request_bells, fail_run_in, lock_and_get_run,
    record_event, set_stage,
};
use crate::AppState;
use crate::features::agent_runs::service::{
    ClaudeRunOptions, OutputSpec, RunDeps, start_claude_run,
};

pub const CRITERIA_REVIEW_RUN_KIND: &str = "factory-criteria-review";
const REVIEW_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Enough to read the ticket's corner of the repo; the timeout bounds the rest.
const REVIEW_MAX_TURNS: u32 = 60;

/// The run's error when its planning workspace went away mid-review.
pub const PLANNING_GONE: &str =
    "The planning workspace is gone, so the run's plan can't be reviewed";

/// One attempt at reviewing a run's criteria, as the Factory page shows it.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CriteriaReview {
    pub id: Uuid,
    pub run_id: Uuid,
    pub step_id: Uuid,
    /// `criteria`, `breakdown` for a review of the run's tickets, whose
    /// `problems` and `evidence` are numbered by ticket, or `integration` for
    /// the final check, whose are numbered by its own `criteria`.
    pub subject: String,
    pub round: i32,
    pub agent_run_id: Option<Uuid>,
    /// `pass` or `revise`; `None` while it runs and when it failed.
    pub verdict: Option<String>,
    /// The checker's words.
    pub problems: Option<Json<Vec<Problem>>>,
    /// The criteria it reviewed, or the tickets' titles. For the final check,
    /// the criteria and then the planner's checks.
    pub criteria: Json<Vec<String>>,
    pub checkout_dirty: Option<bool>,
    pub error: Option<String>,
    /// The checker's safety flag and its reason, its words.
    pub needs_human: Option<bool>,
    pub needs_human_reason: Option<String>,
    /// One entry per criterion, the checker's words.
    pub evidence: Option<Json<Vec<Evidence>>>,
    pub created_at: Timestamp,
    pub finished_at: Option<Timestamp>,
}

pub async fn reviews_for_runs(db: &PgPool, run_ids: &[Uuid]) -> sqlx::Result<Vec<CriteriaReview>> {
    sqlx::query_as(
        "SELECT * FROM factory_criteria_reviews WHERE run_id = ANY($1) ORDER BY created_at, id",
    )
    .bind(run_ids)
    .fetch_all(db)
    .await
}

/// Starts or settles the checker for every run in review.
pub(super) async fn advance_all(state: &AppState, db: &PgPool) -> sqlx::Result<()> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM factory_runs WHERE status = 'building' AND stage IN ('criteria_review', 'breakdown_review')",
    )
    .fetch_all(db)
    .await?;
    for id in ids {
        if let Err(e) = advance(state, id).await {
            tracing::warn!("[factory] couldn't move the criteria review of run {id} on: {e}");
        }
    }
    Ok(())
}

/// What the review step's latest attempt needs.
enum Due {
    Nothing,
    Start {
        plan: PlanReview,
        step_id: Uuid,
        planning: Uuid,
    },
}

/// Which part of a run's plan is in review, and the stages around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlanReview {
    subject: Subject,
    review: Review,
    stage: Stage,
    /// Where a revise sends the planner back to.
    planning_stage: Stage,
    planning_step: StepKind,
    /// The gate whose send-back gives the checker its rounds again.
    gate: RequestPurpose,
}

const OF_CRITERIA: PlanReview = PlanReview {
    subject: Subject::Criteria,
    review: Review::Criteria,
    stage: Stage::CriteriaReview,
    planning_stage: Stage::Refine,
    planning_step: StepKind::Refine,
    gate: RequestPurpose::Gate,
};

const OF_BREAKDOWN: PlanReview = PlanReview {
    subject: Subject::Breakdown,
    review: Review::Breakdown,
    stage: Stage::BreakdownReview,
    planning_stage: Stage::Breakdown,
    planning_step: StepKind::Breakdown,
    gate: RequestPurpose::GateB,
};

impl PlanReview {
    /// The review a building run is in, if it is in one.
    fn of(run: &FactoryRun) -> Option<Self> {
        [OF_CRITERIA, OF_BREAKDOWN]
            .into_iter()
            .find(|plan| run.status == "building" && run.stage() == Some(plan.stage))
    }

    /// The numbered things the checker judges: the criteria, in the order its
    /// prompt numbers them, or the tickets by title.
    fn items(self, run: &FactoryRun) -> Vec<String> {
        match (self.subject, &run.breakdown) {
            (Subject::Criteria, _) => flat_criteria(run),
            (Subject::Breakdown, Some(split)) => {
                split.tickets.iter().map(|t| t.title.clone()).collect()
            }
            (Subject::Breakdown, None) => Vec::new(),
        }
    }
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
            Due::Start {
                plan,
                step_id,
                planning,
            } => {
                let Some(review_id) = claim_attempt(state, run_id, plan, step_id).await? else {
                    return Ok(());
                };
                if let Err(e) = launch(state, run_id, plan, review_id, planning).await {
                    tracing::warn!("[factory] couldn't start the criteria checker: {e}");
                    fail_attempt_row(
                        state,
                        plan.review,
                        review_id,
                        &format!("couldn't start: {e}"),
                    )
                    .await?;
                    continue;
                }
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Under the run lock: settles the review step's latest attempt if it ended,
/// and says whether a new one is due. Recovers what a server that died left
/// behind: an attempt whose run never registered, one whose run outlived its
/// timeout, and one marked failed but never settled.
async fn settle_latest_attempt(state: &AppState, run_id: Uuid) -> sqlx::Result<Due> {
    let db = state
        .db
        .pool()
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    let mut tx = db.begin().await?;
    let Some(run) = lock_and_get_run(&mut tx, run_id).await? else {
        return Ok(Due::Nothing);
    };
    // A paused run waits with its result unsettled: settling could start the
    // planner again or let the criteria through.
    let Some(plan) = PlanReview::of(&run).filter(|_| run.paused_at.is_none()) else {
        return Ok(Due::Nothing);
    };
    let Some(step_id) = live_review_step(&mut tx, plan.review, &run).await? else {
        // Held for the user after the checker failed twice.
        return Ok(Due::Nothing);
    };
    let Some(planning) = run.planning_workspace_id else {
        let cancelled = fail_run_in(&mut tx, run.id, PLANNING_GONE)
            .await?
            .unwrap_or_default();
        tx.commit().await?;
        cancel_checker(state, &run).await;
        clear_request_bells(db, &cancelled).await;
        tick_soon(state);
        return Ok(Due::Nothing);
    };
    let Some(attempt) = latest_attempt(&mut tx, plan.review, step_id).await? else {
        return Ok(Due::Start {
            plan,
            step_id,
            planning,
        });
    };
    if attempt.verdict.is_some() {
        return Ok(Due::Nothing);
    }
    if attempt.error.is_some() {
        // A failed attempt left behind by a server that died mid-settle.
        return settle_failure(state, tx, &run, plan, step_id, planning).await;
    }
    let Some(ended) = ended_run(state, &mut tx, plan.review, &attempt, REVIEW_TIMEOUT).await?
    else {
        return Ok(Due::Nothing);
    };
    let answer = ended
        .answer()
        .and_then(|value| CheckerAnswer::checked(value, plan.items(&run).len()));
    match answer {
        Ok(answer) => {
            settle_answer(state, tx, &run, plan, step_id, planning, &attempt, answer).await?;
            Ok(Due::Nothing)
        }
        Err(e) => {
            mark_failed(&mut tx, plan.review, attempt.id, &e).await?;
            settle_failure(state, tx, &run, plan, step_id, planning).await
        }
    }
}

/// The reviews that answered since the user last sent the planner back (from
/// the gate, or with the details for a vague ticket). The next
/// review's round is one past them, so a user's send-back gives the checker
/// its full rounds again.
async fn answered_rounds(
    conn: &mut PgConnection,
    run_id: Uuid,
    plan: PlanReview,
) -> sqlx::Result<i32> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_criteria_reviews c
         WHERE c.run_id = $1 AND c.subject = $4 AND c.verdict IS NOT NULL
           AND c.created_at > COALESCE(
               (SELECT max(q.answered_at) FROM factory_requests q
                WHERE q.run_id = $1 AND q.status = 'answered'
                  AND ((q.purpose = $5 AND q.choice = $2)
                    OR (q.purpose = 'vague_refine' AND q.choice = $3))),
               '-infinity')",
    )
    .bind(run_id)
    .bind(SEND_BACK_OPTION)
    .bind(REFINE_AGAIN_OPTION)
    .bind(plan.subject.as_str())
    .bind(plan.gate.as_str())
    .fetch_one(conn)
    .await?;
    Ok(i32::try_from(count).unwrap_or(i32::MAX))
}

/// Records a new attempt under the run lock, so two callers can't both start
/// one. `None` when the run moved on or an attempt is already in flight.
async fn claim_attempt(
    state: &AppState,
    run_id: Uuid,
    plan: PlanReview,
    step_id: Uuid,
) -> Result<Option<Uuid>, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let claimed = async {
        let mut tx = db.begin().await?;
        let Some(run) = lock_and_get_run(&mut tx, run_id).await? else {
            return Ok(None);
        };
        if PlanReview::of(&run) != Some(plan)
            || live_review_step(&mut tx, plan.review, &run).await? != Some(step_id)
        {
            return Ok(None);
        }
        let in_flight = attempt_in_flight(&mut tx, plan.review, step_id).await?;
        if in_flight {
            return Ok(None);
        }
        let round = answered_rounds(&mut tx, run_id, plan).await? + 1;
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO factory_criteria_reviews (run_id, step_id, round, criteria, subject)
             VALUES ($1, $2, $3, $4, $5) RETURNING id",
        )
        .bind(run_id)
        .bind(step_id)
        .bind(round)
        .bind(Json(plan.items(&run)))
        .bind(plan.subject.as_str())
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(Some(id))
    }
    .await;
    claimed.map_err(|e| e.to_string())
}

/// The criteria the checker judges, in the order its prompt numbers them:
/// every repo's, one repo after another.
fn flat_criteria(run: &FactoryRun) -> Vec<String> {
    if run.has_many_tickets() {
        run.plan_criteria()
            .into_iter()
            .flat_map(|t| t.criteria)
            .collect()
    } else {
        run.criteria().to_vec()
    }
}

/// Where the planning workspace has each of the run's repos, first to last.
/// An error when one has no checkout, since its criteria couldn't be judged.
async fn planning_checkouts(
    db: &PgPool,
    run: &FactoryRun,
    planning: Uuid,
) -> Result<Vec<Checkout>, String> {
    let paths: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT repo_id, worktree_path FROM workspace_repos WHERE workspace_id = $1",
    )
    .bind(planning)
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    run.current_tickets()
        .map(|ticket| {
            let repo = ticket.repo();
            let (_, path) = paths
                .iter()
                .find(|(id, _)| *id == ticket.repo_id)
                .ok_or_else(|| format!("the planning workspace has no checkout of {repo}"))?;
            Ok(Checkout {
                path: path.clone(),
                repo,
            })
        })
        .collect()
}

/// What state the planner's checkout was in when a review started. `None`
/// when git couldn't tell.
async fn checkout_changed(state: &AppState, worktree: &str) -> Option<bool> {
    let git = state.workspaces.git();
    let path = std::path::Path::new(worktree);
    let uncommitted = yarvis_git::repo::has_uncommitted_changes(git, path)
        .await
        .ok();
    let local_commits = yarvis_git::repo::unpushed_commit_count(git, path, "HEAD", None)
        .await
        .ok()
        .map(|n| n > 0);
    match (uncommitted, local_commits) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

/// Starts the checker's Claude Code run for attempt `review_id`, and settles
/// it when the run ends.
async fn launch(
    state: &AppState,
    run_id: Uuid,
    plan: PlanReview,
    review_id: Uuid,
    planning: Uuid,
) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let run = super::store::get_run(db, run_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the run is gone")?;
    let checkouts = planning_checkouts(db, &run, planning).await?;
    let Some((worktree, others)) = checkouts.split_first() else {
        return Err("the planning workspace has no checkout".into());
    };
    let mut changed = Some(false);
    for checkout in &checkouts {
        changed = match (changed, checkout_changed(state, &checkout.path).await) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        };
    }
    sqlx::query("UPDATE factory_criteria_reviews SET checkout_dirty = $2 WHERE id = $1")
        .bind(review_id)
        .bind(changed)
        .execute(db)
        .await
        .map_err(|e| e.to_string())?;

    let items = plan.items(&run).len();
    let output = OutputSpec::new(answer_schema(), move |value| {
        CheckerAnswer::checked(value, items)
            .and_then(|answer| serde_json::to_value(answer).map_err(|e| e.to_string()))
    });
    let checkout_note = (changed == Some(true)).then_some(
        "The checkout has uncommitted changes or commits that aren't on the remote, which \
         the planner shouldn't have made. They aren't the repo's code: judge against what \
         the base branch has, and don't count those edits as work already done.",
    );
    let prompt = match (plan.subject, &run.breakdown) {
        (Subject::Criteria, _) => checker_prompt(&run, &checkouts, checkout_note),
        (Subject::Breakdown, Some(split)) => {
            breakdown_prompt(&run, split, &checkouts, checkout_note)
        }
        (Subject::Breakdown, None) => return Err("the run has no tickets to review".into()),
    };
    let options = ClaudeRunOptions {
        kind: CRITERIA_REVIEW_RUN_KIND.into(),
        target_key: format!("factory-run:{run_id}"),
        cwd: worktree.path.clone(),
        prompt,
        policy: RunPolicy {
            tools: Some(ALLOWED_TOOLS.map(String::from).into()),
            restricted: true,
            allowed_tools: ALLOWED_TOOLS.map(String::from).into(),
            disallowed_tools: DISALLOWED_TOOLS.map(String::from).into(),
            add_dirs: others.iter().map(|c| c.path.clone()).collect(),
            max_turns: Some(REVIEW_MAX_TURNS),
            ..RunPolicy::default()
        },
        output: Some(output),
        finish_output: None,
        plugins: Vec::new(),
        timeout: REVIEW_TIMEOUT,
        meta: json!({ "factoryRunId": run_id, "reviewId": review_id }),
    };
    let handle = start_claude_run(state, options, RunDeps::default()).await?;
    // The attempt may have been closed while the run started (the run was
    // cancelled); then nothing would settle the run, so it is stopped.
    let recorded = record_agent_run(db, plan.review, review_id, handle.id)
        .await
        .map_err(|e| e.to_string())?;
    if !recorded {
        state.agent_runs.registry.cancel(&handle.id.to_string());
        return Ok(());
    }
    let state = state.clone();
    tokio::spawn(async move {
        let _ = handle.done.await;
        advance_boxed(state, run_id).await;
    });
    Ok(())
}

/// [`advance`] behind a named future type, so a run that ends can settle
/// itself: `advance` starts runs, and a future can't contain itself.
fn advance_boxed(state: AppState, run_id: Uuid) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        if let Err(e) = advance(&state, run_id).await {
            tracing::warn!("[factory] couldn't settle the criteria review of run {run_id}: {e}");
        }
    })
}

/// Settles an attempt that answered, then moves the run on: to the gate when
/// the checker wants a person, back to the planner on a revise with rounds
/// left, to the gate when the rounds ran out, and on a pass to the gate or
/// past it as the line says.
#[allow(clippy::too_many_arguments)]
async fn settle_answer(
    state: &AppState,
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    run: &FactoryRun,
    plan: PlanReview,
    step_id: Uuid,
    planning: Uuid,
    attempt: &Attempt,
    answer: CheckerAnswer,
) -> sqlx::Result<()> {
    let db = state
        .db
        .pool()
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    let settled = sqlx::query(
        "UPDATE factory_criteria_reviews
         SET verdict = $2, problems = $3, needs_human = $4, needs_human_reason = $5,
             evidence = $6, finished_at = now()
         WHERE id = $1 AND verdict IS NULL AND error IS NULL",
    )
    .bind(attempt.id)
    .bind(answer.verdict.as_str())
    .bind(Json(&answer.problems))
    .bind(answer.needs_human)
    .bind(answer.needs_human_reason.as_deref())
    .bind(Json(&answer.evidence))
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if settled != 1 {
        return Ok(());
    }
    let (_, items) = plan.subject.nouns();
    let summary = match answer.verdict {
        ReviewVerdict::Pass => format!("The criteria checker passed the {items}."),
        ReviewVerdict::Revise => format!(
            "The criteria checker asked for changes ({} found).",
            answer.problems.len()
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
        match plan.subject {
            Subject::Criteria => "criteria_reviewed",
            Subject::Breakdown => "tickets_reviewed",
        },
        Some(answer.verdict.as_str()),
    )
    .await?;

    let rounds = i32::try_from(RefineSettings::of(run).criteria_review_rounds).unwrap_or(i32::MAX);
    let revise = answer.verdict == ReviewVerdict::Revise;
    // Round N's revise is the Nth send-back, so N rounds allow N send-backs.
    // Criteria the user accepted are theirs to change, not the planner's. The
    // tickets stay the planner's to split.
    let settled_by_user = plan.subject == Subject::Criteria && run.criteria_accepted;
    if revise && !answer.needs_human && !settled_by_user && attempt.round <= rounds {
        if !set_stage(&mut tx, run.id, plan.stage, plan.planning_stage).await? {
            return Ok(());
        }
        start_step(&mut tx, run.id, None, plan.planning_step, planning).await?;
        tx.commit().await?;
        let problems = fenced_problems(&answer.problems, plan.subject);
        let message = match plan.subject {
            Subject::Criteria => checker_send_back_message(&problems),
            Subject::Breakdown => checker_breakdown_message(&problems),
        };
        let delivered = send_step_message(state, run.id, planning, &message).await;
        let detail = if delivered {
            "delivered"
        } else {
            "not delivered"
        };
        let kind = match plan.subject {
            Subject::Criteria => "checker_sent_back",
            Subject::Breakdown => "checker_sent_tickets_back",
        };
        if let Err(e) = record_event(db, run.id, kind, Some(detail)).await {
            tracing::warn!("[factory] couldn't record the checker's send-back: {e}");
        }
        return Ok(());
    }

    let notes = answer.gate_notes(plan.subject);
    let reason = match (answer.needs_human, revise) {
        (true, _) => GateReason::NeedsHuman {
            notes: notes.unwrap_or_default(),
        },
        (false, true) => GateReason::CheckerUnsatisfied {
            notes: notes.unwrap_or_default(),
        },
        (false, false) => GateReason::CheckerPassed { notes },
    };
    let next = match plan.subject {
        Subject::Criteria => {
            let refined = RefineResult::of_run(run).ok_or_else(|| {
                sqlx::Error::Protocol(format!(
                    "run {} reached review with no refine result",
                    run.id
                ))
            })?;
            gate_or_build(&mut tx, run, plan.stage, &refined, &reason, Some(step_id)).await?
        }
        Subject::Breakdown => gate_b_or_build(&mut tx, run, plan.stage, &reason, step_id).await?,
    };
    let Some(next) = next else {
        return Ok(());
    };
    tx.commit().await?;
    next.announce(state, db, run.id).await;
    Ok(())
}

/// After an attempt failed: another try while the round has one left,
/// otherwise the review step ends and the user decides.
async fn settle_failure(
    state: &AppState,
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    run: &FactoryRun,
    plan: PlanReview,
    step_id: Uuid,
    planning: Uuid,
) -> sqlx::Result<Due> {
    let (failed, last_error) = failures(&mut tx, plan.review, step_id).await?;
    if failed < ATTEMPTS_PER_ROUND {
        tx.commit().await?;
        return Ok(Due::Start {
            plan,
            step_id,
            planning,
        });
    }
    let (_, items) = plan.subject.nouns();
    let why = failure_reason(last_error.as_deref().unwrap_or_default());
    let summary = format!("The criteria checker failed twice: {why}.");
    end_review_step(
        &mut tx,
        EndedStep {
            id: step_id,
            status: StepStatus::Failed,
            summary: &summary,
        },
    )
    .await?;
    let title = format!("Factory {items} review failed: {}", run.plan_label());
    let body = format!(
        "The criteria checker couldn't review the {items}, twice: {why}. The run waits \
         until you choose. Review again runs the checker once more."
    );
    let request = insert_run_request(
        &mut tx,
        &NewRunRequest {
            run_id: run.id,
            ticket_id: None,
            step_id: Some(step_id),
            kind: RequestKind::Escalation,
            title: &title,
            body: &body,
            body_source: BodySource::App,
            purpose: RequestPurpose::ReviewFailed,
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
            "couldn't file the failed review's escalation for run {}",
            run.id
        ))
    })?;
    tx.commit().await?;
    let db = state
        .db
        .pool()
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    ring_for(db, request).await;
    Ok(Due::Nothing)
}

/// For a run that ended: closes its checker attempts in flight and stops
/// their runs here.
pub async fn cancel_checker(state: &AppState, run: &FactoryRun) {
    cancel_attempts(state, Review::Criteria, run).await;
}

/// The user's answer to the escalation after the checker failed twice: run
/// it again, or fail the run.
pub(super) async fn answer_review_failed(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    match choice {
        Some(REVIEW_AGAIN_OPTION) => review_again(state, request, text, via).await,
        Some(FAIL_OPTION) => fail_from_request(state, request, text, via, FAILED_BY_USER).await,
        _ => Err(choose_one_of(request)),
    }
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
    let run = lock_and_get_run(&mut tx, request.run_id)
        .await?
        .ok_or(AnswerError::NotFound)?;
    let Some(planning) = run.planning_workspace_id else {
        return Err(AnswerError::Invalid(
            "the planning workspace is gone, so the checker can't run; fail the run instead".into(),
        ));
    };
    if !record_answer(&mut tx, request.id, text, Some(REVIEW_AGAIN_OPTION), via).await? {
        return Err(AnswerError::Closed);
    }
    let plan = PlanReview::of(&run).ok_or(AnswerError::Closed)?;
    start_step(&mut tx, run.id, None, plan.review.step_kind(), planning).await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    tick_soon(state);
    Ok(Answered::Restarted)
}
