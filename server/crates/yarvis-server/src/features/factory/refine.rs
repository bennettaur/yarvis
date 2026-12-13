//! Refine and run gate A. Before a run builds, a planner session reads the
//! ticket and the repo in a planning workspace of its own and writes the
//! run's acceptance criteria. Then the user approves them at gate A, or the
//! line lets the build start on its own.
//!
//! The planning workspace is an ordinary workspace whose brief says it only
//! reads. Nothing else enforces that, so the factory never reads a PR or a
//! commit from it, and archives it with `force` once the run ends.
//!
//! Each round of refining is its own step bound to the planner's terminal:
//! the first, one per send-back from the gate, and one after the user fills
//! in a ticket that was too vague. Between steps the run waits on a request
//! that has no live step ([`insert_run_request`]).

use serde_json::{Value, json};
use sqlx::{PgExecutor, PgPool};
use uuid::Uuid;

use super::criteria_review::cancel_checker;
use super::engine::tick_soon;
use super::protocol::{
    NEXT_AFTER_REFINE, NEXT_AFTER_TOO_VAGUE_STOP, NEXT_AFTER_VAGUE, NO_LONGER_LIVE,
    OPEN_QUESTION_BLOCKS_DONE, PLANNER_PREAMBLE, planner_steps, refine_again_message,
    send_back_message, send_to_builder,
};
use super::report::{ReportError, lock_live, ticket};
use super::requests::{
    AnswerError, Answered, BodySource, FAIL_OPTION, FAILED_BY_USER, FactoryRequest, NewRunRequest,
    RequestKind, RequestOption, choose_one_of, insert_run_request, open_request_for_step,
    record_answer, ring_for,
};
use super::steps::{
    BoundStep, RefineData, RefineVerdict, Report, StepKind, record_report, start_step,
};
use super::store::{
    FactoryRun, RefineResult, Stage, clear_request_bells, fail_run_in, lock_and_get_run,
    record_event, record_refine_result, set_planning_workspace, set_stage,
};
use crate::AppState;
use crate::factory_lines::{CriteriaReviewMode, GateMode, OnVague};
use crate::features::issues::service::TicketTextFence;
use crate::features::workspaces::claude_session::stop_claude_session;
use crate::features::workspaces::service::{
    ArchiveWorkspaceInput, CreateWorkspaceInput, clear_pending_brief, create_workspace,
    start_archive_workspace, start_kick_off,
};

/// Gate A's options.
pub const APPROVE_OPTION: &str = "Approve";
pub const SEND_BACK_OPTION: &str = "Send back";
/// The first option on the escalation for a ticket too vague to refine.
pub const REFINE_AGAIN_OPTION: &str = "Answer and refine again";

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
                max_question_rounds: line.max_question_rounds,
                on_vague: line.on_vague,
                gate_a: line.gate_a,
                criteria_review: line.criteria_review,
                criteria_review_rounds: line.criteria_review_rounds,
            },
            None => Self {
                max_question_rounds: 3,
                on_vague: OnVague::default(),
                gate_a: GateMode::default(),
                criteria_review: CriteriaReviewMode::default(),
                criteria_review_rounds: 2,
            },
        }
    }
}

/// How many questions the run's line lets refine ask, across all of the
/// run's refine steps.
pub fn question_rounds_allowed(run: &FactoryRun) -> u32 {
    RefineSettings::of(run).max_question_rounds
}

/// How many questions the run's refine steps have asked so far.
pub async fn question_rounds_asked<'e>(db: impl PgExecutor<'e>, run_id: Uuid) -> sqlx::Result<u32> {
    let asked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_requests q
         JOIN factory_steps s ON s.id = q.step_id
         WHERE q.run_id = $1 AND q.kind = 'question' AND s.kind = 'refine'",
    )
    .bind(run_id)
    .fetch_one(db)
    .await?;
    Ok(u32::try_from(asked).unwrap_or(u32::MAX))
}

/// Opens the run's planning workspace and starts the planner in it, the way
/// a build starts its builder. False when the user cancelled the run while
/// the workspace was being created.
pub(super) async fn start_refine(state: &AppState, run: &FactoryRun) -> Result<bool, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let settings = RefineSettings::of(run);
    let workspace = create_workspace(
        state,
        CreateWorkspaceInput {
            name: format!("Plan: {}", run.source_title),
            repo_ids: vec![run.repo_id],
            brief: Some(planner_brief(run, settings.max_question_rounds)),
            harness: run.line().map(|line| line.harness),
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
            Ok(true)
        }
        Ok(false) => Ok(false),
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

{owner}/{repo} issue #{number}: {url}

{warning}

Title: {title}

{body}

{steps}",
        owner = run.repo_owner,
        repo = run.repo_name,
        number = run.source_number,
        url = run.source_url,
        warning = fence.warning(),
        title = fence.fence_text(&run.source_title),
        body = fence.fence_text(body),
        steps = planner_steps(question_rounds),
    )
}

/// A refine step reported done. Its criteria go on the run, then what the
/// verdict and the line say happens next: gate A, the build, or for a vague
/// ticket, the run failing or waiting on the user.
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
    if !record_report(&mut tx, report).await? {
        return Err(ReportError::Caller(NO_LONGER_LIVE.into()));
    }
    record_refine_result(
        &mut tx,
        run.id,
        &RefineResult {
            verdict: refined.verdict.as_str(),
            criteria: &refined.criteria,
            notes: refined.notes.as_deref(),
            too_big: refined.verdict == RefineVerdict::TooBig,
        },
    )
    .await?;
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
                let title = format!("Factory ticket too vague: {}", ticket(run));
                let request = insert_run_request(
                    &mut tx,
                    &NewRunRequest {
                        run_id: run.id,
                        step_id: Some(step.id),
                        kind: RequestKind::Escalation,
                        title: &title,
                        body: refined.notes.as_deref().unwrap_or_default(),
                        body_source: BodySource::Planner,
                        options: &vague_options(),
                    },
                )
                .await?;
                tx.commit().await?;
                if let Some(id) = request {
                    ring_for(db, id).await;
                }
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
        start_step(&mut tx, run.id, StepKind::CriteriaReview, planning).await?;
        tx.commit().await?;
        // The tick starts the checker, on the instance that runs the factory.
        tick_soon(state);
        return Ok(json!({ "status": "done", "next": NEXT_AFTER_REFINE }));
    }

    let criteria = WrittenCriteria {
        verdict: refined.verdict.as_str(),
        criteria: &refined.criteria,
        notes: refined.notes.as_deref(),
    };
    let next = gate_or_build(
        &mut tx,
        run,
        Stage::Refine,
        &criteria,
        GateReason::Line,
        Some(step.id),
    )
    .await?
    .ok_or_else(|| ReportError::Caller(NO_LONGER_LIVE.into()))?;
    tx.commit().await?;
    next.announce(state, db).await;
    Ok(json!({ "status": "done", "next": NEXT_AFTER_REFINE }))
}

/// The criteria a run carries into gate A.
pub(super) struct WrittenCriteria<'a> {
    pub verdict: &'a str,
    pub criteria: &'a [String],
    pub notes: Option<&'a str>,
}

/// Why the run is at gate A, or might be.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GateReason {
    /// The line's `gateA` setting decides.
    Line,
    /// The checker still asked for changes after its last round, so the user
    /// decides whatever the line says.
    CheckerUnsatisfied,
}

/// Where the criteria went once they were through.
pub(super) enum Next {
    /// To gate A, with the request to ring for (`None` when one was open).
    Gate(Option<Uuid>),
    BuildQueued,
}

impl Next {
    /// Rings the gate's bell, or nudges the tick that starts the build.
    pub(super) async fn announce(self, state: &AppState, db: &PgPool) {
        match self {
            Self::Gate(Some(id)) => ring_for(db, id).await,
            Self::Gate(None) => {}
            Self::BuildQueued => tick_soon(state),
        }
    }
}

/// Moves a run whose criteria are through, from `from`, to gate A or to the
/// build queue, under the caller's run lock. `None` when the run isn't
/// building in `from`.
pub(super) async fn gate_or_build(
    conn: &mut sqlx::PgConnection,
    run: &FactoryRun,
    from: Stage,
    criteria: &WrittenCriteria<'_>,
    reason: GateReason,
    step_id: Option<Uuid>,
) -> sqlx::Result<Option<Next>> {
    let ask =
        reason == GateReason::CheckerUnsatisfied || RefineSettings::of(run).gate_a == GateMode::Ask;
    if !ask {
        return Ok(set_stage(&mut *conn, run.id, from, Stage::BuildQueued)
            .await?
            .then_some(Next::BuildQueued));
    }
    if !set_stage(&mut *conn, run.id, from, Stage::GateA).await? {
        return Ok(None);
    }
    let title = match reason {
        GateReason::Line => format!("Factory criteria to approve: {}", ticket(run)),
        GateReason::CheckerUnsatisfied => format!(
            "Factory criteria to approve, the checker still has concerns: {}",
            ticket(run)
        ),
    };
    let body = gate_body(criteria);
    let request = insert_run_request(
        conn,
        &NewRunRequest {
            run_id: run.id,
            step_id,
            kind: RequestKind::Gate,
            title: &title,
            body: &body,
            body_source: BodySource::Planner,
            options: &gate_options(),
        },
    )
    .await?;
    Ok(Some(Next::Gate(request)))
}

fn gate_options() -> Vec<RequestOption> {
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

/// The gate's body: the planner's verdict, criteria and notes. Shown labelled
/// as the planner's words.
fn gate_body(refined: &WrittenCriteria<'_>) -> String {
    let mut body = format!("Verdict: {}\n\nAcceptance criteria:\n", refined.verdict);
    for (i, criterion) in refined.criteria.iter().enumerate() {
        body.push_str(&format!("{}. {criterion}\n", i + 1));
    }
    if let Some(notes) = refined.notes {
        body.push_str(&format!("\nNotes: {notes}\n"));
    }
    body.trim_end().to_string()
}

/// Answers a request held between steps: gate A, or the escalation for a
/// vague ticket when the user fills in what's missing. The escalation's
/// "Fail the run" goes through the ordinary escalation path.
pub(super) async fn answer_between_steps(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
    text: Option<&str>,
) -> Result<Answered, AnswerError> {
    let db = state
        .db
        .pool()
        .map_err(|e| AnswerError::Invalid(e.to_string()))?;
    let Some(choice) = choice else {
        return Err(AnswerError::Invalid(choose_one_of(request)));
    };
    let gate = request.kind == RequestKind::Gate;
    let refines = choice == SEND_BACK_OPTION || choice == REFINE_AGAIN_OPTION;
    if refines && text.is_none() {
        return Err(AnswerError::Invalid(
            if gate {
                "write what the planner should change"
            } else {
                "write the details the ticket is missing"
            }
            .into(),
        ));
    }

    let mut tx = db.begin().await?;
    let run = lock_and_get_run(&mut tx, request.run_id)
        .await?
        .ok_or(AnswerError::NotFound)?;
    if !record_answer(&mut tx, request.id, text, Some(choice)).await? {
        return Err(AnswerError::Closed);
    }

    if choice == APPROVE_OPTION {
        if !set_stage(&mut tx, run.id, Stage::GateA, Stage::BuildQueued).await? {
            return Err(AnswerError::Closed);
        }
        tx.commit().await?;
        clear_request_bells(db, &[request.id]).await;
        tick_soon(state);
        return Ok(Answered::Approved);
    }

    if refines {
        let Some(planning) = run.planning_workspace_id else {
            return Err(AnswerError::Invalid(
                "the planning workspace is gone, so refine can't run again; fail the run instead"
                    .into(),
            ));
        };
        let in_refine = if gate {
            set_stage(&mut tx, run.id, Stage::GateA, Stage::Refine).await?
        } else {
            run.status == "building" && run.stage() == Some(Stage::Refine)
        };
        if !in_refine {
            return Err(AnswerError::Closed);
        }
        start_step(&mut tx, run.id, StepKind::Refine, planning).await?;
        tx.commit().await?;
        clear_request_bells(db, &[request.id]).await;
        let note = text.unwrap_or_default();
        let message = if gate {
            send_back_message(note)
        } else {
            refine_again_message(note)
        };
        let delivered = send_to_builder(state, planning, &message).await;
        let kind = if gate { "sent_back" } else { "refine_again" };
        let detail = if delivered {
            "delivered"
        } else {
            "not delivered"
        };
        if let Err(e) = record_event(db, run.id, kind, Some(detail)).await {
            tracing::warn!("[factory] couldn't record the answer's delivery: {e}");
        }
        return Ok(Answered::Resumed { delivered });
    }

    // The only other option either request offers is failing the run.
    let error = if gate { FAILED_AT_GATE } else { FAILED_BY_USER };
    let mut bells = fail_run_in(&mut tx, run.id, error)
        .await?
        .unwrap_or_default();
    tx.commit().await?;
    bells.push(request.id);
    clear_request_bells(db, &bells).await;
    stop_run_sessions(state, &run).await;
    tick_soon(state);
    Ok(Answered::Failed)
}

/// Stops every agent session a run started, so nothing carries on for a run
/// the user ended. The workspaces stay.
pub async fn stop_run_sessions(state: &AppState, run: &FactoryRun) {
    cancel_checker(state, run.id).await;
    for workspace_id in [run.workspace_id, run.planning_workspace_id]
        .into_iter()
        .flatten()
    {
        if let Err(e) = stop_claude_session(state, workspace_id).await {
            tracing::warn!("[factory] couldn't stop the session in workspace {workspace_id}: {e}");
        }
    }
}

/// Archives the planning workspaces of runs that have ended. Forced, since
/// the planner only read: anything it left uncommitted isn't the run's work.
/// Archiving stops the planner's session too.
pub(super) async fn archive_finished_planning(state: &AppState, db: &PgPool) -> sqlx::Result<()> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT w.id FROM factory_runs f
         JOIN workspaces w ON w.id = f.planning_workspace_id
         WHERE f.status NOT IN ('queued', 'building') AND w.status IN ('active', 'error')",
    )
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
        let body = gate_body(&WrittenCriteria {
            verdict: "gaps",
            criteria: &["One".into(), "Two".into()],
            notes: Some("Asked about the colour."),
        });
        assert_eq!(
            body,
            "Verdict: gaps\n\nAcceptance criteria:\n1. One\n2. Two\n\nNotes: Asked about the colour."
        );
    }
}
