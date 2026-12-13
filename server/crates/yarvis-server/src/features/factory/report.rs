//! How a step's session reports back through the factory's MCP tools, and
//! what the engine does when it ends a turn without reporting.
//!
//! Which step a call is about comes from the session token the MCP endpoint
//! verified (`steps::bound_step`), never from the call's arguments. Every
//! write here is also guarded on the step still running for that terminal, so
//! a call that races the step's end changes nothing.

use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::engine::{tell_user_pr_is_ready, tick_soon};
use super::requests::{escalation_options, ring_for, send_to_builder, ticket_label};
use super::steps::{
    BoundStep, FactoryStep, MAX_OPTION_CHARS, MAX_OPTIONS, MAX_REQUEST_BODY_CHARS,
    MAX_SUMMARY_CHARS, NewRequest, Report, RequestKind, RequestOption, StepKind, StepOutcome,
    count_unreported_turn, get_step, hold_step, insert_request, open_request_for_step,
    record_report,
};
use super::store::{
    FactoryRun, clear_request_bells, fail_run_in, finish_with_pr_in, get_run, record_event,
};
use crate::AppState;
use crate::features::issues::service::TicketTextFence;

/// Why a report was refused, worded for the session, or a database failure.
#[derive(Debug)]
pub enum ReportError {
    Caller(String),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for ReportError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

fn caller(text: impl Into<String>) -> ReportError {
    ReportError::Caller(text.into())
}

const NO_LONGER_LIVE: &str =
    "This step is no longer live: it was already reported, or the run ended.";

/// Sent once when a session ends a turn without reporting. Fixed text, so no
/// model's words reach the session through it.
pub const REMINDER: &str = "You ended your turn without reporting to the Yarvis factory. If the build is finished, call factory_complete_step with outcome done and a short summary. If you need the user, call factory_ask_human, then factory_complete_step with outcome waiting_for_human. If you can't go on, report blocked or failed.";

async fn run_of(db: &PgPool, step: BoundStep) -> Result<FactoryRun, ReportError> {
    get_run(db, step.run_id)
        .await?
        .ok_or_else(|| caller(NO_LONGER_LIVE))
}

fn ticket(run: &FactoryRun) -> String {
    ticket_label(&run.repo_owner, &run.repo_name, run.source_number)
}

/// `factory_get_context`: the run, this step's task, and anything waiting on
/// the user. The ticket's text is fenced, since anyone who can file an issue
/// wrote it.
pub async fn step_context(db: &PgPool, step: BoundStep) -> Result<Value, ReportError> {
    let run = run_of(db, step).await?;
    let row = get_step(db, step.id)
        .await?
        .ok_or_else(|| caller(NO_LONGER_LIVE))?;
    let open = open_request_for_step(db, step.id).await?;
    let linked = linked_prs(db, &row, run.repo_id).await?;
    let fence = TicketTextFence::new();
    Ok(json!({
        "run": {
            "id": run.id,
            "repo": format!("{}/{}", run.repo_owner, run.repo_name),
            "line": run.line_name,
            "ticket": {
                "number": run.source_number,
                "url": run.source_url,
                "warning": fence.warning(),
                "title": fence.fence_text(&run.source_title),
                "body": fence.fence_text(&run.source_body),
            },
        },
        "step": {
            "id": row.id,
            "kind": row.kind,
            "status": row.status,
            "task": task(step.kind),
        },
        "linkedPullRequests": linked.iter().map(|(number, url)| json!({ "number": number, "url": url })).collect::<Vec<_>>(),
        "openRequest": open.map(|r| json!({ "id": r.id, "kind": r.kind, "status": r.status })),
    }))
}

fn task(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Build => {
            "Build the ticket in this workspace and open a draft pull request, link it with link_pull_request, then call factory_complete_step with outcome done."
        }
    }
}

/// The PRs linked to the step's workspace for the run's repo, lowest first.
async fn linked_prs(
    db: &PgPool,
    step: &FactoryStep,
    repo_id: Uuid,
) -> sqlx::Result<Vec<(i32, Option<String>)>> {
    let Some(workspace_id) = step.workspace_id else {
        return Ok(Vec::new());
    };
    sqlx::query_as(
        "SELECT p.pr_number, p.pr_url
         FROM workspace_repo_pr p
         JOIN workspace_repos wr ON wr.id = p.workspace_repo_id
         WHERE wr.workspace_id = $1 AND wr.repo_id = $2 AND NOT p.dismissed
         ORDER BY p.pr_number",
    )
    .bind(workspace_id)
    .bind(repo_id)
    .fetch_all(db)
    .await
}

pub struct CompleteInput {
    pub outcome: StepOutcome,
    pub summary: String,
    pub data: Option<Value>,
}

/// `factory_complete_step`. Ends the step's binding unless the report is
/// refused.
pub async fn complete_step(
    state: &AppState,
    step: BoundStep,
    session_key: &str,
    input: CompleteInput,
) -> Result<Value, ReportError> {
    let db = state.db.pool().map_err(|e| caller(e.to_string()))?;
    let summary = input.summary.trim();
    if summary.is_empty() || summary.chars().count() > MAX_SUMMARY_CHARS {
        return Err(caller(format!(
            "summary must be 1 to {MAX_SUMMARY_CHARS} characters"
        )));
    }
    let data = input.data.unwrap_or_else(|| json!({}));
    step.kind.check_data(&data).map_err(|e| {
        caller(format!(
            "data doesn't fit a {} step: {e}",
            step.kind.as_str()
        ))
    })?;
    let run = run_of(db, step).await?;
    let row = get_step(db, step.id)
        .await?
        .ok_or_else(|| caller(NO_LONGER_LIVE))?;

    let mut tx = db.begin().await?;
    let mut report = Report {
        step_id: step.id,
        session_key,
        status: "done",
        outcome: input.outcome,
        summary,
        data: Some(&data),
    };
    let reply = match input.outcome {
        StepOutcome::Done => {
            // The session's word isn't enough: the PR has to be linked, so
            // the run's PR is one Yarvis checked exists in the repo.
            let linked = linked_prs(db, &row, run.repo_id).await?;
            let wanted = data.get("prNumber").and_then(Value::as_i64);
            let pr = match wanted {
                Some(n) => linked.iter().find(|(number, _)| i64::from(*number) == n),
                None => linked.first(),
            };
            let Some((number, url)) = pr.cloned() else {
                return Err(caller(match wanted {
                    Some(n) => format!(
                        "PR #{n} isn't linked to this workspace. Link it with link_pull_request first."
                    ),
                    None => "No pull request is linked yet. Open it, link it with link_pull_request, then report done.".into(),
                }));
            };
            if !record_report(&mut tx, &report).await? {
                return Err(caller(NO_LONGER_LIVE));
            }
            let cancelled = finish_with_pr_in(&mut tx, run.id, number, url.as_deref(), None)
                .await?
                .unwrap_or_default();
            tx.commit().await?;
            clear_request_bells(db, &cancelled).await;
            if let Err(e) = tell_user_pr_is_ready(db, &run, number).await {
                tracing::warn!("[factory] couldn't raise the PR-ready bell: {e}");
            }
            tick_soon(state);
            json!({ "status": "done", "prNumber": number })
        }
        StepOutcome::Failed => {
            report.status = "failed";
            if !record_report(&mut tx, &report).await? {
                return Err(caller(NO_LONGER_LIVE));
            }
            let cancelled = fail_run_in(&mut tx, run.id, "the builder reported that it failed")
                .await?
                .unwrap_or_default();
            tx.commit().await?;
            clear_request_bells(db, &cancelled).await;
            tick_soon(state);
            json!({ "status": "failed" })
        }
        StepOutcome::WaitingForHuman => {
            let open = open_request_for_step(db, step.id).await?;
            if !open.is_some_and(|r| r.kind == RequestKind::Question.as_str()) {
                return Err(caller(
                    "Ask first: call factory_ask_human with your question, then report waiting_for_human.",
                ));
            }
            report.status = "waiting";
            if !record_report(&mut tx, &report).await? {
                return Err(caller(NO_LONGER_LIVE));
            }
            tx.commit().await?;
            json!({
                "status": "waiting",
                "next": "End your turn now. The user's answer arrives as your next instruction.",
            })
        }
        StepOutcome::Blocked => {
            report.status = "waiting";
            if !record_report(&mut tx, &report).await? {
                return Err(caller(NO_LONGER_LIVE));
            }
            let title = format!("Factory build blocked: {}", ticket(&run));
            let body = format!("The builder reported it is blocked: {summary}");
            let request = insert_request(
                &mut tx,
                &NewRequest {
                    run_id: run.id,
                    step_id: step.id,
                    kind: RequestKind::Escalation,
                    title: &title,
                    body: Some(&body),
                    options: &escalation_options(),
                },
            )
            .await?;
            tx.commit().await?;
            if let Some(id) = request {
                ring_for(db, id).await;
            }
            json!({
                "status": "waiting",
                "next": "End your turn now. If the user wants you to carry on, that arrives as your next instruction.",
            })
        }
    };
    if let Err(e) = record_event(db, run.id, "step_reported", Some(input.outcome.as_str())).await {
        tracing::warn!("[factory] couldn't record the report: {e}");
    }
    Ok(reply)
}

pub struct AskInput {
    pub question: String,
    pub options: Vec<RequestOption>,
}

/// `factory_ask_human`: files the question as a request and returns at once.
/// A session never waits on a person.
pub async fn ask_human(
    db: &PgPool,
    step: BoundStep,
    input: AskInput,
) -> Result<Value, ReportError> {
    let question = input.question.trim();
    if question.is_empty() || question.chars().count() > MAX_REQUEST_BODY_CHARS {
        return Err(caller(format!(
            "question must be 1 to {MAX_REQUEST_BODY_CHARS} characters"
        )));
    }
    check_options(&input.options).map_err(caller)?;
    let run = run_of(db, step).await?;
    let title = format!("Factory question: {}", ticket(&run));
    let mut tx = db.begin().await?;
    let id = insert_request(
        &mut tx,
        &NewRequest {
            run_id: run.id,
            step_id: step.id,
            kind: RequestKind::Question,
            title: &title,
            body: Some(question),
            options: &input.options,
        },
    )
    .await?;
    let Some(id) = id else {
        return Err(caller(
            "This step already has an open request. Wait for its answer before asking again.",
        ));
    };
    tx.commit().await?;
    ring_for(db, id).await;
    Ok(json!({
        "requestId": id,
        "status": "open",
        "next": "Call factory_complete_step with outcome waiting_for_human, then end your turn. The answer arrives as your next instruction.",
    }))
}

fn check_options(options: &[RequestOption]) -> Result<(), String> {
    if options.len() > MAX_OPTIONS {
        return Err(format!("at most {MAX_OPTIONS} options"));
    }
    if options.iter().filter(|o| o.recommended).count() > 1 {
        return Err("at most one option can be recommended".into());
    }
    for (i, option) in options.iter().enumerate() {
        let label = option.label.trim();
        if label.is_empty() || label.chars().count() > MAX_OPTION_CHARS {
            return Err(format!(
                "each option's label must be 1 to {MAX_OPTION_CHARS} characters"
            ));
        }
        if options[..i].iter().any(|o| o.label.trim() == label) {
            return Err("option labels must differ".into());
        }
    }
    Ok(())
}

/// After the turns allowed without a report, the user is asked.
const TURNS_BEFORE_ESCALATING: i32 = 2;

/// What [`on_turn_end`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum TurnEnd {
    /// No step is running for that terminal.
    NotBound,
    Reminded {
        delivered: bool,
    },
    Escalated,
}

/// A session's turn ended (its Stop hook fired). A running step whose session
/// didn't report gets one reminder; the next time, the step is held and the
/// user asked. Phase 1 has no conductor turn to decide instead.
pub async fn on_turn_end(state: &AppState, session_key: &str) -> Result<TurnEnd, ReportError> {
    let db = state.db.pool().map_err(|e| caller(e.to_string()))?;
    let Some((step, turns)) = count_unreported_turn(db, session_key).await? else {
        return Ok(TurnEnd::NotBound);
    };
    if turns < TURNS_BEFORE_ESCALATING {
        let delivered = match step.workspace_id {
            Some(workspace_id) => send_to_builder(state, workspace_id, REMINDER).await,
            None => false,
        };
        let detail = if delivered {
            "delivered"
        } else {
            "not delivered"
        };
        record_event(db, step.run_id, "reminded", Some(detail)).await?;
        return Ok(TurnEnd::Reminded { delivered });
    }
    let Some(run) = get_run(db, step.run_id).await? else {
        return Ok(TurnEnd::NotBound);
    };
    let mut tx = db.begin().await?;
    if !hold_step(&mut tx, step.id).await? {
        return Ok(TurnEnd::NotBound);
    }
    let title = format!("Factory build needs you: {}", ticket(&run));
    let body = "The builder ended its turn twice without reporting to the factory, so it is paused. Open its workspace to see where it stopped.";
    let request = insert_request(
        &mut tx,
        &NewRequest {
            run_id: run.id,
            step_id: step.id,
            kind: RequestKind::Escalation,
            title: &title,
            body: Some(body),
            options: &escalation_options(),
        },
    )
    .await?;
    tx.commit().await?;
    record_event(db, run.id, "escalated", Some("unreported turns")).await?;
    if let Some(id) = request {
        ring_for(db, id).await;
    }
    Ok(TurnEnd::Escalated)
}

/// Runs [`on_turn_end`] in the background, for the hook route, which answers
/// the hook straight away.
pub fn turn_ended(state: &AppState, session_key: &str) {
    if state.db.pool().is_err() {
        return;
    }
    let state = state.clone();
    let session_key = session_key.to_string();
    tokio::spawn(async move {
        if let Err(e) = on_turn_end(&state, &session_key).await {
            tracing::warn!("[factory] couldn't handle a turn's end: {e:?}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(label: &str, recommended: bool) -> RequestOption {
        RequestOption {
            label: label.into(),
            recommended,
        }
    }

    #[test]
    fn options_are_few_distinct_and_at_most_one_recommended() {
        assert!(check_options(&[]).is_ok());
        assert!(check_options(&[option("A", true), option("B", false)]).is_ok());
        assert!(check_options(&[option("A", true), option("B", true)]).is_err());
        assert!(check_options(&[option("A", false), option("A", false)]).is_err());
        assert!(check_options(&[option(" ", false)]).is_err());
        assert!(
            check_options(&[
                option("A", false),
                option("B", false),
                option("C", false),
                option("D", false)
            ])
            .is_err()
        );
    }
}
