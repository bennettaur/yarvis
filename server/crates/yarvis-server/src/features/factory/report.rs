//! How a step's session reports back through the factory's MCP tools.
//!
//! Which step a call is about comes from the session token the MCP endpoint
//! verified (`steps::bound_step`), never from the call's arguments. Every
//! write runs under the run's lock and is guarded on the step still running
//! for that terminal, so a call that races the step's end changes nothing.
//! The text the session reads is in `protocol.rs`.

use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use super::app_identity::GithubIdentity;
use super::app_identity::publish::{PublishError, Published, fenced, publish_build};
use super::breakdown::{BreakdownData, numbered_criteria, report_breakdown_done};
use super::engine::tick_soon;
use super::protocol::{
    APP_BUILD_TASK, BREAKDOWN_TASK, BUILD_TASK, NEXT_AFTER_APP_BUILD, NEXT_AFTER_ASK,
    NEXT_AFTER_BLOCKED, NEXT_AFTER_BUILD, NEXT_AFTER_PUBLISH_FAILED, NEXT_AFTER_WAITING,
    NO_LINKED_PR, NO_LONGER_LIVE, NO_OPEN_QUESTION, NOTHING_TO_PUBLISH, OPEN_QUESTION_BLOCKS_DONE,
    PUBLISH_BUSY, PUBLISH_PAUSED, QUESTION_ALREADY_OPEN, REFINE_ACCEPTED_TASK, REFINE_REVISE_TASK,
    REFINE_TASK, SEVERAL_REPOS_REPORT, STEP_WAITING, not_on_published_message, pr_not_linked,
    question_rounds_used, wrong_pr_for_fix,
};
use super::refine::{question_rounds_allowed, question_rounds_asked, report_refine_done};
use super::requests::{
    BodySource, MAX_REQUEST_BODY_CHARS, NewRequest, RequestKind, RequestOption, RequestPurpose,
    check_options, escalation_options, insert_request, open_request_for_step, ring_for,
};
use super::steps::{
    BoundStep, MAX_SUMMARY_CHARS, RefineData, Report, StepKind, StepOutcome, StepStatus, lock_run,
    lock_step, record_report,
};
use super::store::{
    FactoryRun, clear_request_bells, fail_run_in, fail_ticket_in, finish_build_in, get_run_for,
    insert_event, record_ticket_event,
};
use crate::AppState;
use crate::features::issues::service::TicketTextFence;
use crate::features::workspaces::poller::seed_workspace_pr;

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

/// Refuses a call from a step that isn't running right now.
fn require_running(step: BoundStep) -> Result<(), ReportError> {
    match step.status {
        StepStatus::Running => Ok(()),
        StepStatus::Waiting => Err(caller(STEP_WAITING)),
        _ => Err(caller(NO_LONGER_LIVE)),
    }
}

async fn run_of(db: &PgPool, step: BoundStep) -> Result<FactoryRun, ReportError> {
    get_run_for(db, step.run_id, step.ticket_id)
        .await?
        .ok_or_else(|| caller(NO_LONGER_LIVE))
}

/// Takes the run's lock, then the step's, and checks both are still where a
/// session's call can change them.
pub(super) async fn lock_live(conn: &mut PgConnection, step: BoundStep) -> Result<(), ReportError> {
    if lock_run(conn, step.run_id).await?.as_deref() != Some("building") {
        return Err(caller(NO_LONGER_LIVE));
    }
    match lock_step(conn, step.id).await? {
        Some(StepStatus::Running) => Ok(()),
        Some(StepStatus::Waiting) => Err(caller(STEP_WAITING)),
        _ => Err(caller(NO_LONGER_LIVE)),
    }
}

pub(super) fn ticket(run: &FactoryRun) -> String {
    run.ticket_label()
}

/// What a step works on as titles name it: its ticket, or for the planner
/// every repo of the run.
pub(super) fn step_ticket(ticket_id: Option<Uuid>, run: &FactoryRun) -> String {
    if ticket_id.is_some() {
        run.ticket_label()
    } else {
        run.plan_label()
    }
}

/// Whose words a step's session writes, for labelling them.
fn session_source(kind: StepKind) -> BodySource {
    match kind {
        StepKind::Refine | StepKind::Breakdown => BodySource::Planner,
        StepKind::CriteriaReview
        | StepKind::BreakdownReview
        | StepKind::PrReview
        | StepKind::Integration => BodySource::App,
        StepKind::Build => BodySource::Builder,
    }
}

/// The session's role, as run errors name it.
fn session_role(kind: StepKind) -> &'static str {
    match kind {
        StepKind::Refine | StepKind::Breakdown => "planner",
        StepKind::CriteriaReview | StepKind::BreakdownReview => "criteria checker",
        StepKind::PrReview => "PR reviewer",
        StepKind::Integration => "final check",
        StepKind::Build => "builder",
    }
}

/// `factory_get_context`: the run, this step's task, and anything waiting on
/// the user. The ticket's text is fenced, since anyone who can file an issue
/// wrote it.
pub async fn step_context(db: &PgPool, step: BoundStep) -> Result<Value, ReportError> {
    require_running(step)?;
    let run = run_of(db, step).await?;
    let open = open_request_for_step(db, step.id).await?;
    // The factory never reads a PR from the planning workspace, so a
    // planning step isn't shown any.
    let linked = match step.kind {
        StepKind::Build => linked_prs(db, step.id).await?,
        _ => Vec::new(),
    };
    let fence = TicketTextFence::new();
    let planning_many = step.kind.is_planning() && run.has_many_tickets();
    let has_plan_criteria = run.shaping_run_id.is_some() && run.criteria_count() > 0;
    let mut step_json = json!({
        "id": step.id,
        "kind": step.kind.as_str(),
        "status": step.status,
        "task": match step.kind {
            StepKind::Refine if run.criteria_accepted => REFINE_ACCEPTED_TASK,
            StepKind::Refine if has_plan_criteria => REFINE_REVISE_TASK,
            kind => task(kind, run.ticket.github_identity()),
        },
    });
    match step.kind {
        StepKind::Refine => {
            let asked = question_rounds_asked(db, run.id).await?;
            let left = question_rounds_allowed(&run).saturating_sub(asked);
            step_json["questionRoundsLeft"] = json!(left);
            if run.criteria_accepted || has_plan_criteria {
                step_json["acceptanceCriteria"] = if planning_many {
                    json!(
                        run.plan_criteria()
                            .iter()
                            .map(|t| json!({
                                "repo": t.repo,
                                "criteria": fenced_criteria(&t.criteria, &fence),
                            }))
                            .collect::<Vec<_>>()
                    )
                } else {
                    json!(fenced_criteria(run.criteria(), &fence))
                };
            }
            if planning_many {
                let task = step_json["task"].as_str().unwrap_or_default();
                step_json["task"] = json!(format!("{task} {SEVERAL_REPOS_REPORT}"));
            }
        }
        StepKind::Breakdown => {
            step_json["acceptanceCriteria"] = json!(fence.fence_text(&numbered_criteria(&run)));
            // What a step after a send-back starts from.
            if let Some(last) = &run.breakdown {
                let tickets = serde_json::to_string(&last.tickets).unwrap_or_default();
                step_json["lastTickets"] = json!(fence.fence_text(&tickets));
            }
        }
        // Never bound to a terminal, so no session asks for its context.
        StepKind::CriteriaReview
        | StepKind::BreakdownReview
        | StepKind::PrReview
        | StepKind::Integration => {}
        StepKind::Build => {
            step_json["acceptanceCriteria"] = json!(fenced_criteria(run.criteria(), &fence));
        }
    }
    Ok(json!({
        "run": {
            "id": run.id,
            "repo": if planning_many {
                run.repo_list()
            } else {
                format!("{}/{}", run.ticket.repo_owner, run.ticket.repo_name)
            },
            "line": run.line_name,
            "ticket": {
                "kind": run.source_kind,
                "number": run.source_number,
                "url": run.source_url,
                "warning": fence.warning(),
                "title": fence.fence_text(&run.source_title),
                "body": fence.fence_text(&run.source_body),
            },
        },
        "step": step_json,
        "linkedPullRequests": linked
            .iter()
            .map(|pr| json!({ "number": pr.number, "url": pr.url, "state": pr.state }))
            .collect::<Vec<_>>(),
        "openRequest": open.map(|r| json!({ "id": r.id, "kind": r.kind })),
    }))
}

/// A session wrote these from the ticket, so they are fenced like it.
fn fenced_criteria(criteria: &[String], fence: &TicketTextFence) -> Vec<String> {
    criteria.iter().map(|c| fence.fence_text(c)).collect()
}

fn task(kind: StepKind, identity: GithubIdentity) -> &'static str {
    match kind {
        StepKind::Refine | StepKind::CriteriaReview => REFINE_TASK,
        StepKind::Breakdown | StepKind::BreakdownReview => BREAKDOWN_TASK,
        StepKind::Build | StepKind::PrReview if identity == GithubIdentity::App => APP_BUILD_TASK,
        StepKind::Build | StepKind::PrReview | StepKind::Integration => BUILD_TASK,
    }
}

struct LinkedPr {
    number: i32,
    url: Option<String>,
    /// The poller's cached state; null until it has read the PR.
    state: Option<String>,
    /// Open by the cached state, on the workspace's branch where the head
    /// branch is known.
    usable: bool,
}

/// The PRs linked to the step's workspace for its ticket's repo, lowest first.
async fn linked_prs(db: &PgPool, step_id: Uuid) -> sqlx::Result<Vec<LinkedPr>> {
    let rows: Vec<(i32, Option<String>, Option<String>, bool)> = sqlx::query_as(
        "SELECT p.pr_number, p.pr_url, p.pr_state,
                COALESCE(p.pr_state, 'open') = 'open'
                    AND (p.head_branch IS NULL OR p.head_branch = wr.branch)
         FROM factory_steps s
         JOIN factory_tickets t ON t.id = s.ticket_id
         JOIN workspace_repos wr ON wr.workspace_id = s.workspace_id AND wr.repo_id = t.repo_id
         JOIN workspace_repo_pr p ON p.workspace_repo_id = wr.id
         WHERE s.id = $1 AND NOT p.dismissed
         ORDER BY p.pr_number",
    )
    .bind(step_id)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(number, url, state, usable)| LinkedPr {
            number,
            url,
            state,
            usable,
        })
        .collect())
}

pub struct CompleteInput {
    pub outcome: StepOutcome,
    pub summary: String,
    pub data: Option<Value>,
}

/// `factory_complete_step`. Done and failed end the step and its binding;
/// waiting_for_human and blocked hold it for the user. A refused report
/// changes nothing.
pub async fn complete_step(
    state: &AppState,
    step: BoundStep,
    session_key: &str,
    input: CompleteInput,
) -> Result<Value, ReportError> {
    let db = state.db.pool().map_err(|e| caller(e.to_string()))?;
    require_running(step)?;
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
    let report = Report {
        step_id: step.id,
        session_key,
        outcome: input.outcome,
        summary,
        data: &data,
    };
    let reply = match input.outcome {
        StepOutcome::Done if step.kind == StepKind::Refine => {
            let refined = RefineData::parse(&data).map_err(caller)?;
            report_refine_done(state, step, &run, &report, &refined).await?
        }
        StepOutcome::Done if step.kind == StepKind::Breakdown => {
            let split = BreakdownData::parse(&data).map_err(caller)?;
            report_breakdown_done(state, step, &run, &report, &split).await?
        }
        StepOutcome::Done
            if step.kind == StepKind::Build
                && run.ticket.github_identity() == GithubIdentity::App =>
        {
            report_app_done(state, step, &run, &report).await?
        }
        StepOutcome::Done => report_done(state, step, &run, &report).await?,
        StepOutcome::Failed => report_failed(state, step, &run, &report).await?,
        StepOutcome::WaitingForHuman => report_waiting(db, step, &report).await?,
        StepOutcome::Blocked => report_blocked(db, step, &run, &report).await?,
    };
    let reported = Some(input.outcome.as_str());
    if let Err(e) = insert_event(db, run.id, step.ticket_id, "step_reported", reported).await {
        tracing::warn!("[factory] couldn't record the report: {e}");
    }
    Ok(reply)
}

/// The session's word isn't enough for done: an open PR has to be linked, so
/// the run's PR is one Yarvis has checked exists in the repo.
async fn report_done(
    state: &AppState,
    step: BoundStep,
    run: &FactoryRun,
    report: &Report<'_>,
) -> Result<Value, ReportError> {
    let db = state.db.pool().map_err(|e| caller(e.to_string()))?;
    let mut tx = db.begin().await?;
    lock_live(&mut tx, step).await?;
    if open_request_for_step(db, step.id)
        .await?
        .is_some_and(|r| r.kind == RequestKind::Question)
    {
        return Err(caller(OPEN_QUESTION_BLOCKS_DONE));
    }
    let linked = linked_prs(db, step.id).await?;
    let wanted = report.data.get("prNumber").and_then(Value::as_i64);
    let pr = match run.ticket.pr_number {
        Some(run_pr) => fix_round_pr(&linked, run_pr, wanted)?,
        None => first_build_pr(&linked, wanted)?,
    };
    if !record_report(&mut tx, report).await? {
        return Err(caller(NO_LONGER_LIVE));
    }
    let Some(cancelled) =
        finish_build_in(&mut tx, run.ticket.id, pr.number, pr.url.as_deref(), None).await?
    else {
        return Err(caller(NO_LONGER_LIVE));
    };
    tx.commit().await?;
    clear_request_bells(db, &cancelled).await;
    tick_soon(state);
    Ok(json!({ "status": "done", "prNumber": pr.number, "next": NEXT_AFTER_BUILD }))
}

/// A fix round reports on the PR the run already has, which must still be
/// open and linked.
fn fix_round_pr(
    linked: &[LinkedPr],
    run_pr: i32,
    wanted: Option<i64>,
) -> Result<&LinkedPr, ReportError> {
    if wanted.is_some_and(|n| n != i64::from(run_pr)) {
        return Err(caller(wrong_pr_for_fix(run_pr)));
    }
    linked
        .iter()
        .find(|pr| pr.usable && pr.number == run_pr)
        .ok_or_else(|| caller(wrong_pr_for_fix(run_pr)))
}

/// The first build reports the PR it opened: the one it names, or the
/// lowest open one linked.
fn first_build_pr(linked: &[LinkedPr], wanted: Option<i64>) -> Result<&LinkedPr, ReportError> {
    let pr = match wanted {
        Some(n) => linked
            .iter()
            .find(|pr| pr.usable && i64::from(pr.number) == n),
        None => linked.iter().find(|pr| pr.usable),
    };
    pr.ok_or_else(|| {
        caller(match wanted {
            Some(n) => pr_not_linked(n),
            None => NO_LINKED_PR.into(),
        })
    })
}

/// Done on a repo that uses the GitHub App: the engine publishes the
/// builder's commits as the bot and opens the PR (or, on a fix round, adds
/// another bot commit to it), then the PR reviewer reads it, as on any build.
/// Publishing talks to GitHub, so it runs outside the run's
/// lock; the step is checked again under it before anything is recorded.
async fn report_app_done(
    state: &AppState,
    step: BoundStep,
    run: &FactoryRun,
    report: &Report<'_>,
) -> Result<Value, ReportError> {
    let db = state.db.pool().map_err(|e| caller(e.to_string()))?;
    {
        let mut tx = db.begin().await?;
        lock_live(&mut tx, step).await?;
        if open_request_for_step(db, step.id)
            .await?
            .is_some_and(|r| r.kind == RequestKind::Question)
        {
            return Err(caller(OPEN_QUESTION_BLOCKS_DONE));
        }
    }
    let published = match publish_build(state, run, report.summary).await {
        Ok(published) => published,
        Err(PublishError::NothingNew) => return Err(caller(NOTHING_TO_PUBLISH)),
        Err(PublishError::Busy) => return Err(caller(PUBLISH_BUSY)),
        Err(PublishError::Paused) => {
            // Resuming the run tells the builder to report again (`queue.rs`).
            sqlx::query("UPDATE factory_steps SET publish_paused = true WHERE id = $1")
                .bind(step.id)
                .execute(db)
                .await?;
            return Err(caller(PUBLISH_PAUSED));
        }
        Err(PublishError::NotOnPublished(published)) => {
            return Err(caller(not_on_published_message(&published)));
        }
        Err(e) => return hold_for_publish_failure(db, step, run, report, &e.message()).await,
    };
    let mut tx = db.begin().await?;
    lock_live(&mut tx, step).await?;
    if !record_report(&mut tx, report).await? {
        return Err(caller(NO_LONGER_LIVE));
    }
    let Some(cancelled) = finish_build_in(
        &mut tx,
        run.ticket.id,
        published.pr_number,
        Some(&published.pr_url),
        None,
    )
    .await?
    else {
        return Err(caller(NO_LONGER_LIVE));
    };
    tx.commit().await?;
    clear_request_bells(db, &cancelled).await;
    if let Err(e) = link_published_pr(db, run, &published).await {
        tracing::warn!("[factory] couldn't link the published PR to the workspace: {e}");
    }
    tick_soon(state);
    Ok(json!({
        "status": "done",
        "prNumber": published.pr_number,
        "next": NEXT_AFTER_APP_BUILD,
    }))
}

/// Shows the bot's PR on the build workspace, as `link_pull_request` would.
async fn link_published_pr(
    db: &PgPool,
    run: &FactoryRun,
    published: &Published,
) -> sqlx::Result<()> {
    let Some(workspace_id) = run.ticket.workspace_id else {
        return Ok(());
    };
    let row: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT id, branch FROM workspace_repos WHERE workspace_id = $1 AND repo_id = $2",
    )
    .bind(workspace_id)
    .bind(run.ticket.repo_id)
    .fetch_optional(db)
    .await?;
    let Some((workspace_repo_id, branch)) = row else {
        return Ok(());
    };
    seed_workspace_pr(
        db,
        workspace_repo_id,
        i64::from(published.pr_number),
        &branch,
    )
    .await
}

/// The longest publish failure a request shows.
const MAX_PUBLISH_DETAIL_CHARS: usize = 2000;

/// A publish failure as a request shows it: control characters other than
/// newlines escaped, and cut to [`MAX_PUBLISH_DETAIL_CHARS`].
fn publish_failure_detail(why: &str) -> String {
    let mut detail: String = why
        .chars()
        .take(MAX_PUBLISH_DETAIL_CHARS)
        .flat_map(|c| {
            if c.is_control() && c != '\n' {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect();
    if why.chars().count() > MAX_PUBLISH_DETAIL_CHARS {
        detail.push('…');
    }
    detail
}

/// Holds the step and asks the user what to do when the engine couldn't
/// publish. Recorded as the builder's blocked report, so Continue and Fail
/// work as for any escalation.
async fn hold_for_publish_failure(
    db: &PgPool,
    step: BoundStep,
    run: &FactoryRun,
    report: &Report<'_>,
    why: &str,
) -> Result<Value, ReportError> {
    let blocked = Report {
        outcome: StepOutcome::Blocked,
        ..*report
    };
    let mut tx = db.begin().await?;
    lock_live(&mut tx, step).await?;
    if !record_report(&mut tx, &blocked).await? {
        return Err(caller(NO_LONGER_LIVE));
    }
    let title = format!("Factory couldn't publish: {}", ticket(run));
    let body = format!(
        "The builder reported done, but Yarvis couldn't publish its commits as the GitHub App.\n\n\
         **What went wrong** (file names and git's output in it come from the build):\n\n{}\n\n\
         Choose Continue to send the builder back to fix its commits; Yarvis publishes again \
         when it reports done. Choose Fail to end the run. Pushing the change yourself doesn't \
         help: the factory merges only commits it published.",
        fenced(&publish_failure_detail(why))
    );
    let request = insert_request(
        &mut tx,
        &NewRequest {
            run_id: run.id,
            step_id: step.id,
            kind: RequestKind::Escalation,
            title: &title,
            body: &body,
            body_source: BodySource::App,
            purpose: RequestPurpose::PublishFailed,
            options: &escalation_options(),
        },
    )
    .await?;
    tx.commit().await?;
    if let Err(e) = record_ticket_event(db, run, "publish_failed", Some(why)).await {
        tracing::warn!("[factory] couldn't record the failed publish: {e}");
    }
    if let Some(id) = request {
        ring_for(db, id).await;
    }
    Ok(json!({ "status": "waiting", "next": NEXT_AFTER_PUBLISH_FAILED }))
}

async fn report_failed(
    state: &AppState,
    step: BoundStep,
    run: &FactoryRun,
    report: &Report<'_>,
) -> Result<Value, ReportError> {
    let db = state.db.pool().map_err(|e| caller(e.to_string()))?;
    let mut tx = db.begin().await?;
    lock_live(&mut tx, step).await?;
    if !record_report(&mut tx, report).await? {
        return Err(caller(NO_LONGER_LIVE));
    }
    let error = format!("the {} reported that it failed", session_role(step.kind));
    let failed = match step.ticket_id {
        Some(ticket) => fail_ticket_in(&mut tx, ticket, &error).await?,
        None => fail_run_in(&mut tx, run.id, &error).await?,
    };
    let Some(cancelled) = failed else {
        return Err(caller(NO_LONGER_LIVE));
    };
    tx.commit().await?;
    clear_request_bells(db, &cancelled).await;
    tick_soon(state);
    Ok(json!({ "status": "failed" }))
}

async fn report_waiting(
    db: &PgPool,
    step: BoundStep,
    report: &Report<'_>,
) -> Result<Value, ReportError> {
    let mut tx = db.begin().await?;
    lock_live(&mut tx, step).await?;
    // record_report checks for the open question in the same statement.
    if !record_report(&mut tx, report).await? {
        return Err(caller(NO_OPEN_QUESTION));
    }
    tx.commit().await?;
    Ok(json!({ "status": "waiting", "next": NEXT_AFTER_WAITING }))
}

/// Holds the step and asks the user whether the session should carry on. The
/// body is the session's summary, labelled as its words.
async fn report_blocked(
    db: &PgPool,
    step: BoundStep,
    run: &FactoryRun,
    report: &Report<'_>,
) -> Result<Value, ReportError> {
    let mut tx = db.begin().await?;
    lock_live(&mut tx, step).await?;
    if !record_report(&mut tx, report).await? {
        return Err(caller(NO_LONGER_LIVE));
    }
    let title = format!(
        "Factory {} blocked: {}",
        step.kind.as_str(),
        step_ticket(step.ticket_id, run)
    );
    let request = insert_request(
        &mut tx,
        &NewRequest {
            run_id: run.id,
            step_id: step.id,
            kind: RequestKind::Escalation,
            title: &title,
            body: report.summary,
            body_source: session_source(step.kind),
            purpose: RequestPurpose::Blocked,
            options: &escalation_options(),
        },
    )
    .await?;
    tx.commit().await?;
    if let Some(id) = request {
        ring_for(db, id).await;
    }
    Ok(json!({ "status": "waiting", "next": NEXT_AFTER_BLOCKED }))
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
    require_running(step)?;
    let question = input.question.trim();
    if question.is_empty() || question.chars().count() > MAX_REQUEST_BODY_CHARS {
        return Err(caller(format!(
            "question must be 1 to {MAX_REQUEST_BODY_CHARS} characters"
        )));
    }
    check_options(&input.options).map_err(caller)?;
    let run = run_of(db, step).await?;
    let title = format!("Factory question: {}", step_ticket(step.ticket_id, &run));
    let mut tx = db.begin().await?;
    // Under the run and step locks, so a run ending now either sees this
    // request and cancels it or runs after and finds the step gone.
    lock_live(&mut tx, step).await?;
    // Counted under the run lock, so two planning steps can't both take the
    // last round.
    if step.kind.is_planning() {
        let allowed = question_rounds_allowed(&run);
        if question_rounds_asked(&mut *tx, run.id).await? >= allowed {
            return Err(caller(question_rounds_used(allowed)));
        }
    }
    let id = insert_request(
        &mut tx,
        &NewRequest {
            run_id: run.id,
            step_id: step.id,
            kind: RequestKind::Question,
            title: &title,
            body: question,
            body_source: session_source(step.kind),
            purpose: RequestPurpose::Question,
            options: &input.options,
        },
    )
    .await?;
    let Some(id) = id else {
        return Err(caller(QUESTION_ALREADY_OPEN));
    };
    tx.commit().await?;
    ring_for(db, id).await;
    Ok(json!({ "requestId": id, "status": "open", "next": NEXT_AFTER_ASK }))
}
