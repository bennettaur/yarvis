//! Refine and run gate A. Before a run builds, a planner session reads the
//! ticket and the repo in a planning workspace of its own and writes the
//! run's acceptance criteria. Then the criteria checker may review them
//! (`criteria_review`), and the user approves them at gate A, or the line
//! lets the build start on its own.
//!
//! The planning workspace is an ordinary workspace whose brief says it only
//! reads. A Claude Code planner also starts with Bash, the edit tools and the
//! web tools denied ([`PLANNER_DENIED_TOOLS`]); another harness has only its
//! brief. Either way the factory never reads a PR or a commit from it, and
//! archives it with `force` once the run ends.
//!
//! Each round of refining is its own step bound to the planner's terminal:
//! the first, one per send-back from the checker or the gate, and one after
//! the user fills in a ticket that was too vague. Between steps the run waits
//! on a request that has no live step ([`insert_run_request`]).

use serde_json::{Value, json};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use super::breakdown::stage_after_gate_a;
use super::criteria_review::cancel_checker;
use super::engine::{Started, tick_soon};
use super::notes::{brief_with_notes, notes_started, send_step_message};
use super::protocol::{
    ACCEPTED_IS_NEVER_VAGUE, BREAK_DOWN, NEXT_AFTER_REFINE, NEXT_AFTER_TOO_VAGUE_STOP,
    NEXT_AFTER_VAGUE, NO_LONGER_LIVE, ONE_REPO_REPORT, OPEN_QUESTION_BLOCKS_DONE, PLANNER_PREAMBLE,
    SEVERAL_REPOS_REPORT, accepted_criteria_steps, plan_heading, planner_steps,
    refine_again_message, send_back_message, several_repos_section,
};
use super::report::{ReportError, lock_live};
use super::requests::{
    APPROVE_OPTION, AnswerError, AnswerVia, Answered, BodySource, FAIL_OPTION, FAILED_BY_USER,
    FactoryRequest, NewRunRequest, REFINE_AGAIN_OPTION, RequestKind, RequestOption, RequestPurpose,
    SEND_BACK_OPTION, answer_pool, choose_one_of, fail_for_request, insert_run_request,
    lock_run_of, open_request_for_step, record_answer, ring_for, stop_after_failing,
};
use super::steps::{
    BoundStep, RefineData, RefineVerdict, RepoCriteria, Report, StepKind, record_report, start_step,
};
use super::store::{
    FactoryRun, GatePassedBy, RefineResult, Stage, TicketCriteria, clear_request_bells,
    fail_run_in, lock_and_get_run, pass_gate_a, record_event, record_refine_result,
    set_planning_workspace, set_stage,
};
use crate::AppState;
use crate::factory_lines::{
    CriteriaReviewMode, DEFAULT_CRITERIA_REVIEW_ROUNDS, DEFAULT_MAX_QUESTION_ROUNDS, GateMode,
    OnVague,
};
use crate::features::issues::service::TicketTextFence;
use crate::features::workspaces::claude_session::stop_claude_session;
use crate::features::workspaces::service::{
    ArchiveWorkspaceInput, CreateWorkspaceInput, clear_pending_brief, create_workspace,
    start_archive_workspace, start_kick_off,
};

/// Claude Code tools the planner starts without. It keeps Read, Grep, Glob
/// and the factory's MCP tools, which are all refine needs.
pub const PLANNER_DENIED_TOOLS: [&str; 6] = [
    "Bash",
    "Edit",
    "Write",
    "NotebookEdit",
    "WebFetch",
    "WebSearch",
];

/// The run's error when refine finds the ticket too vague and the line says
/// to stop. The planner's notes show beside it, labelled as its words.
pub const TOO_VAGUE: &str = "The ticket is too vague to build";
/// The run's error when the user fails it at gate A.
pub const FAILED_AT_GATE: &str = "Failed by the user at criteria approval";

/// The refine settings from a run's line snapshot. A run queued before lines
/// gets the defaults.
pub(super) struct RefineSettings {
    max_question_rounds: u32,
    on_vague: OnVague,
    gate_a: GateMode,
    criteria_review: CriteriaReviewMode,
    pub(super) criteria_review_rounds: u32,
}

impl RefineSettings {
    pub(super) fn of(run: &FactoryRun) -> Self {
        match run.line() {
            Some(line) => Self {
                // The user settled the plan before accepting it.
                max_question_rounds: if run.criteria_accepted {
                    0
                } else {
                    line.max_question_rounds
                },
                on_vague: line.on_vague,
                gate_a: line.gate_a,
                criteria_review: line.criteria_review,
                criteria_review_rounds: line.criteria_review_rounds,
            },
            None => Self {
                max_question_rounds: DEFAULT_MAX_QUESTION_ROUNDS,
                on_vague: OnVague::default(),
                gate_a: GateMode::default(),
                criteria_review: CriteriaReviewMode::default(),
                criteria_review_rounds: DEFAULT_CRITERIA_REVIEW_ROUNDS,
            },
        }
    }
}

/// How many questions the run's line lets its planner ask, across all of the
/// run's refine and breakdown steps.
pub fn question_rounds_allowed(run: &FactoryRun) -> u32 {
    RefineSettings::of(run).max_question_rounds
}

/// How many questions the run's planner has asked so far.
pub async fn question_rounds_asked<'e>(db: impl PgExecutor<'e>, run_id: Uuid) -> sqlx::Result<u32> {
    let asked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_requests q
         JOIN factory_steps s ON s.id = q.step_id
         WHERE q.run_id = $1 AND q.kind = 'question' AND s.kind IN ('refine', 'breakdown')",
    )
    .bind(run_id)
    .fetch_one(db)
    .await?;
    Ok(u32::try_from(asked).unwrap_or(u32::MAX))
}

/// Opens the run's planning workspace and starts the planner in it, the way
/// a build starts its builder. False when the user cancelled the run while
/// the workspace was being created.
pub(super) async fn start_refine(state: &AppState, run: &FactoryRun) -> Result<Started, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    if let Some(reason) = run.unreadable_line() {
        return Ok(Started::Refused(reason));
    }
    let settings = RefineSettings::of(run);
    let (brief, notes_through) =
        brief_with_notes(db, run.id, planner_brief(run, settings.max_question_rounds))
            .await
            .map_err(|e| format!("couldn't read the run's notes: {e}"))?;
    let workspace = create_workspace(
        state,
        CreateWorkspaceInput {
            name: format!("Plan: {}", run.source_title),
            repo_ids: run.current_tickets().map(|t| t.repo_id).collect(),
            brief: Some(brief),
            harness: run.line().map(|line| line.harness),
            denied_tools: PLANNER_DENIED_TOOLS.map(String::from).into(),
            ..CreateWorkspaceInput::default()
        },
    )
    .await
    .map_err(|e| format!("couldn't create the planning workspace: {e}"))?;
    let recorded = async {
        if !set_planning_workspace(db, run.id, workspace.id).await? {
            return Ok(false);
        }
        record_event(db, run.id, "refining", Some(&workspace.id.to_string())).await?;
        Ok::<_, sqlx::Error>(true)
    }
    .await;
    if !matches!(recorded, Ok(true)) {
        // The startup sweep launches any workspace still holding a brief.
        let _ = clear_pending_brief(db, workspace.id).await;
    }
    match recorded {
        Ok(true) => {
            start_kick_off(state, workspace.id);
            notes_started(state, run.id, workspace.id, notes_through).await;
            Ok(Started::Running)
        }
        Ok(false) => Ok(Started::Cancelled),
        Err(e) => Err(e.to_string()),
    }
}

fn planner_brief(run: &FactoryRun, question_rounds: u32) -> String {
    let fence = TicketTextFence::new();
    let body = if run.source_body.trim().is_empty() {
        "(no description provided)"
    } else {
        &run.source_body
    };
    format!(
        "{PLANNER_PREAMBLE}
## The ticket

{heading}

{warning}

Title: {title}

{body}

{steps}",
        heading = plan_heading(run),
        warning = fence.warning(),
        title = fence.fence_text(&run.source_title),
        body = fence.fence_text(body),
        steps = {
            let several = run.has_many_tickets();
            let steps = if run.criteria_accepted {
                let criteria = numbered_by_repo(&run.plan_criteria());
                accepted_criteria_steps(&fence.fence_text(&criteria), several)
            } else {
                planner_steps(question_rounds)
            };
            if several {
                let repos: Vec<String> = run.current_tickets().map(|t| t.repo()).collect();
                format!("{}{steps}", several_repos_section(&repos))
            } else {
                steps
            }
        },
    )
}

/// The criteria a refine report gives each of the run's tickets. An error is
/// worded for the planner.
fn reported_criteria(
    run: &FactoryRun,
    refined: &RefineData,
) -> Result<Vec<TicketCriteria>, String> {
    let mut plan = run.plan_criteria();
    // The planner can't change what the user accepted.
    if run.criteria_accepted {
        return Ok(plan);
    }
    if let [only] = plan.as_mut_slice() {
        if !refined.repos.is_empty() {
            return Err(ONE_REPO_REPORT.into());
        }
        only.criteria = refined.criteria.clone();
        return Ok(plan);
    }
    if !refined.criteria.is_empty() {
        return Err(SEVERAL_REPOS_REPORT.into());
    }
    let mut parts: Vec<&RepoCriteria> = refined.repos.iter().collect();
    for ticket in &mut plan {
        let part = parts
            .iter()
            .position(|p| p.repo.trim().eq_ignore_ascii_case(&ticket.repo));
        ticket.criteria = match part {
            Some(at) => parts.remove(at).criteria.clone(),
            None if refined.verdict == RefineVerdict::Vague => Vec::new(),
            None => {
                return Err(format!(
                    "{SEVERAL_REPOS_REPORT} {} is missing.",
                    ticket.repo
                ));
            }
        };
    }
    match parts.first() {
        Some(extra) => Err(format!(
            "{SEVERAL_REPOS_REPORT} {} is there twice or isn't one of them.",
            extra.repo
        )),
        None => Ok(plan),
    }
}

/// A refine step reported done. Its criteria go on the run, then what the
/// verdict and the line say happens next: the criteria checker, gate A or the
/// build, or for a vague ticket, the run failing or waiting on the user.
pub(super) async fn report_refine_done(
    state: &AppState,
    step: BoundStep,
    run: &FactoryRun,
    report: &Report<'_>,
    refined: &RefineData,
) -> Result<Value, ReportError> {
    let db = state
        .db
        .pool()
        .map_err(|e| ReportError::Caller(e.to_string()))?;
    let mut tx = db.begin().await?;
    lock_live(&mut tx, step).await?;
    if open_request_for_step(db, step.id)
        .await?
        .is_some_and(|r| r.kind == RequestKind::Question)
    {
        return Err(ReportError::Caller(OPEN_QUESTION_BLOCKS_DONE.into()));
    }
    if run.criteria_accepted && refined.verdict == RefineVerdict::Vague {
        return Err(ReportError::Caller(ACCEPTED_IS_NEVER_VAGUE.into()));
    }
    let criteria = reported_criteria(run, refined).map_err(ReportError::Caller)?;
    if !record_report(&mut tx, report).await? {
        return Err(ReportError::Caller(NO_LONGER_LIVE.into()));
    }
    let result = RefineResult {
        verdict: refined.verdict,
        criteria,
        notes: refined.notes.clone(),
    };
    record_refine_result(&mut tx, run.id, &result).await?;
    record_event(&mut *tx, run.id, "refined", Some(refined.verdict.as_str())).await?;
    let settings = RefineSettings::of(run);

    if refined.verdict == RefineVerdict::Vague {
        return match settings.on_vague {
            OnVague::Stop => {
                let Some(cancelled) = fail_run_in(&mut tx, run.id, TOO_VAGUE).await? else {
                    return Err(ReportError::Caller(NO_LONGER_LIVE.into()));
                };
                tx.commit().await?;
                clear_request_bells(db, &cancelled).await;
                tick_soon(state);
                Ok(json!({ "status": "done", "next": NEXT_AFTER_TOO_VAGUE_STOP }))
            }
            OnVague::Ask => {
                let title = format!("Factory ticket too vague: {}", run.plan_label());
                let request = insert_run_request(
                    &mut tx,
                    &NewRunRequest {
                        run_id: run.id,
                        ticket_id: None,
                        step_id: Some(step.id),
                        kind: RequestKind::Escalation,
                        title: &title,
                        body: refined.notes.as_deref().unwrap_or_default(),
                        body_source: BodySource::Planner,
                        purpose: RequestPurpose::VagueRefine,
                        checker_notes: None,
                        options: &vague_options(),
                    },
                )
                .await?
                .ok_or_else(|| ReportError::Caller(NO_LONGER_LIVE.into()))?;
                tx.commit().await?;
                ring_for(db, request).await;
                Ok(json!({ "status": "done", "next": NEXT_AFTER_VAGUE }))
            }
        };
    }

    if settings.criteria_review == CriteriaReviewMode::On {
        let Some(planning) = run.planning_workspace_id else {
            return Err(ReportError::Caller(NO_LONGER_LIVE.into()));
        };
        if !set_stage(&mut tx, run.id, Stage::Refine, Stage::CriteriaReview).await? {
            return Err(ReportError::Caller(NO_LONGER_LIVE.into()));
        }
        start_step(&mut tx, run.id, None, StepKind::CriteriaReview, planning).await?;
        tx.commit().await?;
        // The tick starts the checker, on the instance that runs the factory.
        tick_soon(state);
        return Ok(json!({ "status": "done", "next": NEXT_AFTER_REFINE }));
    }

    let next = gate_or_build(
        &mut tx,
        run,
        Stage::Refine,
        &result,
        &GateReason::Line,
        Some(step.id),
    )
    .await?
    .ok_or_else(|| ReportError::Caller(NO_LONGER_LIVE.into()))?;
    tx.commit().await?;
    next.announce(state, db, run.id).await;
    Ok(json!({ "status": "done", "next": NEXT_AFTER_REFINE }))
}

/// Why the criteria are at gate A, or the tickets at gate B, or might be.
pub(super) enum GateReason {
    /// The checker didn't run; the line's gate setting decides.
    Line,
    /// The checker passed them; the line's gate setting decides. The checker's
    /// words still go on the gate if one opens.
    CheckerPassed { notes: Option<String> },
    /// The checker still asked for changes after its last round, so the user
    /// decides whatever the line says.
    CheckerUnsatisfied { notes: String },
    /// The checker flagged something a person must look at (CI, secrets,
    /// auth, dependencies, weaker tests, outside the repo), so the user
    /// decides whatever the line says and whatever the verdict.
    NeedsHuman { notes: String },
}

impl GateReason {
    pub(super) fn forces_gate(&self) -> bool {
        matches!(
            self,
            Self::CheckerUnsatisfied { .. } | Self::NeedsHuman { .. }
        )
    }

    /// Who let the plan through when the line's gate is automatic.
    pub(super) fn passed_by(&self) -> GatePassedBy {
        match self {
            Self::Line => GatePassedBy::Auto,
            _ => GatePassedBy::AutoAfterChecker,
        }
    }

    /// What a gate's title adds about the checker.
    pub(super) fn title_note(&self) -> &'static str {
        match self {
            Self::Line | Self::CheckerPassed { .. } => "",
            Self::CheckerUnsatisfied { .. } => ", the checker still has concerns",
            Self::NeedsHuman { .. } => ", the checker wants a person to look",
        }
    }

    pub(super) fn checker_notes(&self) -> Option<&str> {
        match self {
            Self::Line => None,
            Self::CheckerPassed { notes } => notes.as_deref(),
            Self::CheckerUnsatisfied { notes } | Self::NeedsHuman { notes } => Some(notes),
        }
    }
}

/// Where a run went once a part of its plan was through.
pub(super) enum Next {
    /// To a gate, with the request to ring for.
    Gate(Uuid),
    /// Back to the planner in this workspace, to split the work.
    Breakdown(Uuid),
    BuildQueued,
}

impl Next {
    /// Rings the gate's bell, tells the planner to go on, or nudges the tick
    /// that starts the build. Call it once the move is committed.
    pub(super) async fn announce(self, state: &AppState, db: &PgPool, run_id: Uuid) {
        match self {
            Self::Gate(id) => ring_for(db, id).await,
            Self::BuildQueued => tick_soon(state),
            Self::Breakdown(planning) => {
                let delivered = send_step_message(state, run_id, planning, BREAK_DOWN).await;
                let detail = if delivered {
                    "delivered"
                } else {
                    "not delivered"
                };
                if let Err(e) = record_event(db, run_id, "breaking_down", Some(detail)).await {
                    tracing::warn!("[factory] couldn't record the breakdown's start: {e}");
                }
            }
        }
    }
}

/// Moves a run whose criteria are approved on from `from`: to the planner
/// when its work has to be split, else to the build queue. Under the caller's
/// run lock. `None` when the run isn't building in `from`.
async fn leave_gate_a(
    conn: &mut sqlx::PgConnection,
    run: &FactoryRun,
    from: Stage,
    too_big: bool,
    by: GatePassedBy,
) -> sqlx::Result<Option<Next>> {
    let to = stage_after_gate_a(run, too_big);
    if !pass_gate_a(&mut *conn, run.id, from, to, by).await? {
        return Ok(None);
    }
    if to != Stage::Breakdown {
        return Ok(Some(Next::BuildQueued));
    }
    let planning = run.planning_workspace_id.ok_or_else(|| {
        sqlx::Error::Protocol(format!("run {} has no planning workspace", run.id))
    })?;
    start_step(conn, run.id, None, StepKind::Breakdown, planning).await?;
    Ok(Some(Next::Breakdown(planning)))
}

/// Moves a run whose criteria are through, from `from`, to gate A or past it,
/// under the caller's run lock. `None` when the run isn't
/// building in `from`. An error when the gate's request couldn't be filed,
/// so the caller rolls back rather than leave the run at gate A with nothing
/// to answer.
pub(super) async fn gate_or_build(
    conn: &mut sqlx::PgConnection,
    run: &FactoryRun,
    from: Stage,
    refined: &RefineResult,
    reason: &GateReason,
    step_id: Option<Uuid>,
) -> sqlx::Result<Option<Next>> {
    // Accepting the plan was gate A for its criteria.
    let ask = reason.forces_gate()
        || (!run.criteria_accepted && RefineSettings::of(run).gate_a == GateMode::Ask);
    if !ask {
        let by = if run.criteria_accepted {
            GatePassedBy::User
        } else {
            reason.passed_by()
        };
        let too_big = refined.verdict == RefineVerdict::TooBig;
        return leave_gate_a(conn, run, from, too_big, by).await;
    }
    if !set_stage(&mut *conn, run.id, from, Stage::GateA).await? {
        return Ok(None);
    }
    let title = format!(
        "Factory criteria to approve{}: {}",
        reason.title_note(),
        run.plan_label()
    );
    let body = gate_body(refined);
    let request = insert_run_request(
        conn,
        &NewRunRequest {
            run_id: run.id,
            ticket_id: None,
            step_id,
            kind: RequestKind::Gate,
            title: &title,
            body: &body,
            body_source: BodySource::Planner,
            purpose: RequestPurpose::Gate,
            checker_notes: reason.checker_notes(),
            options: &approve_options(),
        },
    )
    .await?
    .ok_or_else(|| {
        sqlx::Error::Protocol(format!(
            "couldn't file gate A for run {}: it already has an open request or a live step",
            run.id
        ))
    })?;
    Ok(Some(Next::Gate(request)))
}

/// The options of a gate on the run's plan.
pub(super) fn approve_options() -> Vec<RequestOption> {
    vec![
        RequestOption {
            label: APPROVE_OPTION.into(),
            recommended: true,
        },
        RequestOption {
            label: SEND_BACK_OPTION.into(),
            recommended: false,
        },
        RequestOption {
            label: FAIL_OPTION.into(),
            recommended: false,
        },
    ]
}

fn vague_options() -> Vec<RequestOption> {
    vec![
        RequestOption {
            label: REFINE_AGAIN_OPTION.into(),
            recommended: true,
        },
        RequestOption {
            label: FAIL_OPTION.into(),
            recommended: false,
        },
    ]
}

/// Criteria as a numbered list, one per line, with a list under each repo's
/// name for several. The numbers run straight through every repo's, so
/// "criterion 3" names one criterion of the run.
pub(super) fn numbered_by_repo(plan: &[TicketCriteria]) -> String {
    let mut n = 0;
    let mut numbered = |criteria: &[String]| -> String {
        criteria
            .iter()
            .map(|criterion| {
                n += 1;
                format!("{n}. {criterion}\n")
            })
            .collect()
    };
    if let [only] = plan {
        return numbered(&only.criteria);
    }
    let parts: Vec<String> = plan
        .iter()
        .map(|t| format!("{}:\n{}", t.repo, numbered(&t.criteria)))
        .collect();
    parts.join("\n")
}

/// The gate's body: the planner's verdict, criteria and notes. Shown labelled
/// as the planner's words.
fn gate_body(refined: &RefineResult) -> String {
    let mut body = format!(
        "Verdict: {}\n\nAcceptance criteria:\n",
        refined.verdict.as_str()
    );
    body.push_str(&numbered_by_repo(&refined.criteria));
    if let Some(notes) = &refined.notes {
        body.push_str(&format!("\nNotes: {notes}\n"));
    }
    body.trim_end().to_string()
}

/// The user's answer at gate A: approve, send the criteria back to the
/// planner with what to change, or fail the run.
pub(super) async fn answer_gate(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    match choice {
        Some(APPROVE_OPTION) => approve_gate(state, request, text, via).await,
        Some(SEND_BACK_OPTION) => {
            let note = text.ok_or_else(|| {
                AnswerError::Invalid("write what the planner should change".into())
            })?;
            refine_again(state, request, Stage::GateA, note, via).await
        }
        Some(FAIL_OPTION) => fail_from_request(state, request, text, via, FAILED_AT_GATE).await,
        _ => Err(choose_one_of(request)),
    }
}

/// The user's answer to the escalation for a ticket too vague to refine:
/// fill in what's missing and refine again, or fail the run.
pub(super) async fn answer_vague(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    match choice {
        Some(REFINE_AGAIN_OPTION) => {
            let note = text.ok_or_else(|| {
                AnswerError::Invalid("write the details the ticket is missing".into())
            })?;
            refine_again(state, request, Stage::Refine, note, via).await
        }
        Some(FAIL_OPTION) => fail_from_request(state, request, text, via, FAILED_BY_USER).await,
        _ => Err(choose_one_of(request)),
    }
}

/// Whether the planner's workspace can still take another step: the user may
/// have archived it while the run waited on them.
pub(super) async fn planning_workspace_open(
    conn: &mut sqlx::PgConnection,
    run: &FactoryRun,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM workspaces WHERE id = $1 AND status = 'active')",
    )
    .bind(run.planning_workspace_id)
    .fetch_one(conn)
    .await
}

async fn approve_gate(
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
    if stage_after_gate_a(&run, run.too_big) == Stage::Breakdown
        && !planning_workspace_open(&mut tx, &run).await?
    {
        return Err(AnswerError::Invalid(
            "the planning workspace is gone, so the planner can't split the work into tickets; \
             fail the run instead"
                .into(),
        ));
    }
    if !record_answer(&mut tx, request.id, text, Some(APPROVE_OPTION), via).await? {
        return Err(AnswerError::Closed);
    }
    let next = leave_gate_a(&mut tx, &run, Stage::GateA, run.too_big, GatePassedBy::User)
        .await?
        .ok_or(AnswerError::Closed)?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    next.announce(state, db, run.id).await;
    Ok(Answered::Approved)
}

/// Starts another refine step in the planner's session with the user's
/// words: a send-back from gate A (`from` is `GateA`), or the details a vague
/// ticket was missing (the run stays in `Refine`).
async fn refine_again(
    state: &AppState,
    request: &FactoryRequest,
    from: Stage,
    note: &str,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let send_back = from == Stage::GateA;
    let choice = if send_back {
        SEND_BACK_OPTION
    } else {
        REFINE_AGAIN_OPTION
    };
    let mut tx = db.begin().await?;
    let run = lock_and_get_run(&mut tx, request.run_id)
        .await?
        .ok_or(AnswerError::NotFound)?;
    let Some(planning) = run.planning_workspace_id else {
        return Err(AnswerError::Invalid(
            "the planning workspace is gone, so refine can't run again; fail the run instead"
                .into(),
        ));
    };
    if !record_answer(&mut tx, request.id, Some(note), Some(choice), via).await? {
        return Err(AnswerError::Closed);
    }
    let in_refine = if send_back {
        set_stage(&mut tx, run.id, Stage::GateA, Stage::Refine).await?
    } else {
        run.status == "building" && run.stage() == Some(Stage::Refine)
    };
    if !in_refine {
        return Err(AnswerError::Closed);
    }
    // The user asked for different criteria, so the planner may write them.
    sqlx::query("UPDATE factory_runs SET criteria_accepted = false WHERE id = $1")
        .bind(run.id)
        .execute(&mut *tx)
        .await?;
    start_step(&mut tx, run.id, None, StepKind::Refine, planning).await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    let message = if send_back {
        send_back_message(note)
    } else {
        refine_again_message(note)
    };
    let delivered = send_step_message(state, run.id, planning, &message).await;
    let kind = if send_back {
        "sent_back"
    } else {
        "refine_again"
    };
    let detail = if delivered {
        "delivered"
    } else {
        "not delivered"
    };
    if let Err(e) = record_event(db, run.id, kind, Some(detail)).await {
        tracing::warn!("[factory] couldn't record the answer's delivery: {e}");
    }
    Ok(Answered::Resumed { delivered })
}

/// "Fail the run" on a request held between steps. One about a ticket fails
/// only that ticket.
pub(super) async fn fail_from_request(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
    error: &str,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = lock_run_of(&mut tx, request).await?;
    if !record_answer(&mut tx, request.id, text, Some(FAIL_OPTION), via).await? {
        return Err(AnswerError::Closed);
    }
    let failed = fail_for_request(&mut tx, request, error).await?;
    let ended_here = failed.is_some();
    let mut bells = failed.unwrap_or_default();
    tx.commit().await?;
    bells.push(request.id);
    clear_request_bells(db, &bells).await;
    stop_after_failing(state, request).await?;
    // An app-identity run may already have the bot's PR open: it goes too.
    if ended_here {
        super::app_identity::approve::retire_bot_pr(
            state,
            &run,
            "The user failed this factory run in Yarvis.",
        )
        .await;
    }
    tick_soon(state);
    Ok(Answered::Failed)
}

/// Stops the agent sessions of a ticket the user ended, so nothing carries on
/// for it: its PR reviewer and builder, and the criteria checker and planner,
/// which no other ticket needs once one is built. The workspaces stay.
pub async fn stop_sessions_of(state: &AppState, run: &FactoryRun) {
    stop_planning_sessions(state, run).await;
    stop_ticket_sessions(state, run).await;
}

/// Stops the PR reviewer and builder of the ticket `run` was read for.
pub async fn stop_ticket_sessions(state: &AppState, run: &FactoryRun) {
    super::pr_review::cancel_reviewer(state, run).await;
    stop_session_in(state, run.ticket.workspace_id).await;
}

/// Stops a run's criteria checker and planner.
pub async fn stop_planning_sessions(state: &AppState, run: &FactoryRun) {
    cancel_checker(state, run).await;
    stop_session_in(state, run.planning_workspace_id).await;
}

async fn stop_session_in(state: &AppState, workspace_id: Option<Uuid>) {
    let Some(workspace_id) = workspace_id else {
        return;
    };
    if let Err(e) = stop_claude_session(state, workspace_id).await {
        tracing::warn!("[factory] couldn't stop the session in workspace {workspace_id}: {e}");
    }
}

/// Times the factory tries to archive one planning workspace before leaving
/// it for the user. Each try waits twice as long as the last.
const MAX_ARCHIVE_ATTEMPTS: i32 = 5;

/// Archives the planning workspaces of runs that have ended. Forced, since
/// the planner only read: anything it left uncommitted isn't the run's work.
/// Archiving stops the planner's session too. A workspace that keeps failing
/// to archive is retried with backoff, then left alone.
pub(super) async fn archive_finished_planning(state: &AppState, db: &PgPool) -> sqlx::Result<()> {
    // Claimed in the same statement, so two ticks don't both start one.
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE factory_runs f
         SET planning_archive_attempts = f.planning_archive_attempts + 1,
             planning_archive_after = now()
                 + make_interval(mins => power(2, f.planning_archive_attempts)::int)
         FROM workspaces w
         WHERE w.id = f.planning_workspace_id
           AND f.status NOT IN ('queued', 'building')
           AND w.status IN ('active', 'error')
           AND f.planning_archive_attempts < $1
           AND (f.planning_archive_after IS NULL OR f.planning_archive_after <= now())
         RETURNING w.id",
    )
    .bind(MAX_ARCHIVE_ATTEMPTS)
    .fetch_all(db)
    .await?;
    for id in ids {
        let input = ArchiveWorkspaceInput {
            summary: Some("The factory's planning workspace, archived when its run ended.".into()),
            force: true,
            ..ArchiveWorkspaceInput::default()
        };
        if let Err(e) = start_archive_workspace(state, id, input).await {
            tracing::warn!("[factory] couldn't archive planning workspace {id}: {e}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_body_numbers_the_criteria_and_keeps_the_notes() {
        let body = gate_body(&RefineResult {
            verdict: RefineVerdict::Gaps,
            criteria: vec![part("o/a", &["One", "Two"])],
            notes: Some("Asked about the colour.".into()),
        });
        assert_eq!(
            body,
            "Verdict: gaps\n\nAcceptance criteria:\n1. One\n2. Two\n\nNotes: Asked about the colour."
        );
    }

    fn part(repo: &str, criteria: &[&str]) -> TicketCriteria {
        TicketCriteria {
            ticket_id: Uuid::nil(),
            repo: repo.into(),
            criteria: criteria.iter().map(|c| (*c).into()).collect(),
        }
    }

    #[test]
    fn several_repos_criteria_are_listed_under_each_repo() {
        assert_eq!(
            numbered_by_repo(&[part("o/a", &["One", "Two"]), part("o/b", &["Three"])]),
            "o/a:\n1. One\n2. Two\n\no/b:\n3. Three\n"
        );
    }

    #[test]
    fn only_the_checker_s_concerns_force_the_gate() {
        assert!(!GateReason::Line.forces_gate());
        assert!(!GateReason::CheckerPassed { notes: None }.forces_gate());
        assert!(GateReason::CheckerUnsatisfied { notes: "x".into() }.forces_gate());
        assert!(GateReason::NeedsHuman { notes: "x".into() }.forces_gate());
    }
}
