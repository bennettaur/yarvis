//! Breakdown and run gate B. Work too big for one pull request is split into
//! tickets after gate A. The planner proposes the split in the session it wrote
//! the criteria in, the checker may review it (`criteria_review`), and the user
//! approves it at gate B, or the line lets it through.
//!
//! The planner gives each ticket the numbers of the approved criteria it
//! covers rather than their text, so a split can't reword what was approved,
//! and code checks that each is covered once. The proposal stays on the run
//! until it passes gate B. Only then do its tickets replace the run's, one per
//! repo until that point, so a split sent back leaves nothing to undo.

use std::collections::HashSet;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_llm::schema::InputValidator;

use super::engine::tick_soon;
use super::notes::send_step_message;
use super::protocol::{
    NEXT_AFTER_BREAKDOWN, NO_LONGER_LIVE, OPEN_QUESTION_BLOCKS_DONE, breakdown_send_back_message,
};
use super::refine::{
    GateReason, Next, approve_options, fail_from_request, numbered_by_repo, planning_workspace_open,
};
use super::report::{ReportError, lock_live};
use super::requests::{
    APPROVE_OPTION, AnswerError, AnswerVia, Answered, BodySource, FAIL_OPTION, FactoryRequest,
    NewRunRequest, RequestKind, RequestPurpose, SEND_BACK_OPTION, answer_pool, choose_one_of,
    insert_run_request, open_request_for_step, record_answer,
};
use super::steps::{
    BoundStep, MAX_CRITERIA, MAX_CRITERION_CHARS, MAX_REFINE_NOTES_CHARS, MAX_REPO_NAME_CHARS,
    RepoCriteria, Report, StepKind, clean_criteria, record_report, start_step,
};
use super::store::{
    FactoryRun, GatePassedBy, Stage, TicketCriteria, clear_request_bells, lock_and_get_run,
    record_event, set_stage,
};
use crate::AppState;
use crate::factory_lines::{BreakdownMode, CriteriaReviewMode, GateMode};

/// The most tickets one run may be split into, as many as a plan may name
/// repos. A guard against a runaway planner, since each is a builder session.
pub const MAX_TICKETS: usize = super::shaping::plan::MAX_REPOS;
const MAX_TITLE_CHARS: usize = 120;
const MAX_SCOPE_CHARS: usize = 2000;
const MAX_PATHS: usize = 50;
const MAX_PATH_CHARS: usize = 300;

/// The run's error when the user fails it at gate B.
pub const FAILED_AT_GATE_B: &str = "Failed by the user at ticket approval";

/// What a breakdown step reports with done.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BreakdownData {
    tickets: Vec<ReportedTicket>,
    /// How to check the finished whole, once every ticket has merged.
    #[serde(default)]
    checks: Vec<String>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReportedTicket {
    /// `owner/name`. Needed only when the run changes several repos.
    #[serde(default)]
    repo: Option<String>,
    title: String,
    scope: String,
    /// Numbers of the approved criteria this ticket finishes.
    #[serde(default)]
    covers: Vec<usize>,
    /// Criteria of its own, such as a step toward one a later ticket covers.
    #[serde(default)]
    criteria: Vec<String>,
    /// Numbers of earlier tickets, from 1, that have to merge first.
    #[serde(default)]
    depends_on: Vec<i32>,
    expected_paths: Vec<String>,
}

impl BreakdownData {
    pub fn parse(data: &Value) -> Result<Self, String> {
        BREAKDOWN_DATA.validate(data)?;
        serde_json::from_value(data.clone()).map_err(|e| e.to_string())
    }
}

static BREAKDOWN_DATA: LazyLock<InputValidator> = LazyLock::new(|| {
    let criteria = json!({
        "type": "array",
        "maxItems": MAX_CRITERIA,
        "items": { "type": "string", "maxLength": MAX_CRITERION_CHARS },
    });
    let numbers = json!({
        "type": "array",
        "items": { "type": "integer", "minimum": 1, "maximum": 1000 },
    });
    InputValidator::new(&json!({
        "type": "object",
        "required": ["tickets"],
        "properties": {
            "tickets": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_TICKETS,
                "items": {
                    "type": "object",
                    "required": ["title", "scope", "expectedPaths"],
                    "properties": {
                        "repo": { "type": "string", "maxLength": MAX_REPO_NAME_CHARS },
                        "title": { "type": "string", "maxLength": MAX_TITLE_CHARS },
                        "scope": { "type": "string", "maxLength": MAX_SCOPE_CHARS },
                        "covers": numbers,
                        "criteria": criteria,
                        "dependsOn": numbers,
                        "expectedPaths": {
                            "type": "array",
                            "minItems": 1,
                            "maxItems": MAX_PATHS,
                            "items": { "type": "string", "maxLength": MAX_PATH_CHARS },
                        },
                    },
                    "propertyNames": { "enum": [
                        "repo", "title", "scope", "covers", "criteria", "dependsOn", "expectedPaths",
                    ] },
                },
            },
            "checks": criteria,
            "notes": { "type": "string", "maxLength": MAX_REFINE_NOTES_CHARS },
        },
        "propertyNames": { "enum": ["tickets", "checks", "notes"] },
    }))
    .expect("the breakdown data schema compiles")
});

/// A split the planner proposed, checked against the run's approved criteria.
/// Everything but the numbers and repos is the planner's words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Breakdown {
    /// In build order: a ticket's number is its place here, from 1.
    pub tickets: Vec<PlannedTicket>,
    /// How to check the finished whole, once every ticket has merged.
    pub checks: Vec<String>,
    pub notes: Option<String>,
    /// The criteria approved for the whole run, by repo, which tell the ones
    /// the planner added apart.
    pub criteria: Vec<RepoCriteria>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedTicket {
    /// `owner/name`.
    pub repo: String,
    pub title: String,
    pub scope: String,
    /// What its PR has to do: the approved criteria it covers, then its own.
    pub criteria: Vec<String>,
    pub depends_on: Vec<i32>,
    pub expected_paths: Vec<String>,
}

/// A path in the repo as the planner gave it, in the one form paths are
/// compared in. Patterns are refused: overlap is worked out by folder.
fn clean_path(raw: &str) -> Result<String, String> {
    let path = raw.trim().trim_start_matches("./").trim_end_matches('/');
    let ok = !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(['*', '?', '\\'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !matches!(part, "" | "." | ".."));
    if ok {
        Ok(path.to_string())
    } else {
        Err(format!(
            "expectedPaths takes files and folders relative to the repo, with no \"..\" or \
             wildcards; \"{raw}\" isn't one"
        ))
    }
}

/// Checks a reported split against the run. An error is worded for the
/// planner.
fn checked(run: &FactoryRun, data: &BreakdownData) -> Result<Breakdown, String> {
    let plan = run.plan_criteria();
    let approved: Vec<(&str, &String)> = plan
        .iter()
        .flat_map(|part| part.criteria.iter().map(|c| (part.repo.as_str(), c)))
        .collect();
    let mut covered: HashSet<usize> = HashSet::new();
    let mut titles: HashSet<String> = HashSet::new();
    let mut tickets = Vec::new();
    for (number, ticket) in (1..).zip(&data.tickets) {
        let about = |problem: String| format!("ticket {number}: {problem}");
        let title = ticket
            .title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let scope = ticket.scope.trim().to_string();
        if title.is_empty() || scope.is_empty() {
            return Err(about("give it a title and a scope".into()));
        }
        // Workspaces and branches are named after titles.
        if !titles.insert(title.to_lowercase()) {
            return Err(about("another ticket has the same title".into()));
        }
        let repo = match (&ticket.repo, plan.as_slice()) {
            (None, [only]) => only.repo.clone(),
            (None, _) => {
                return Err(about(
                    "this run changes several repos, so name the ticket's `repo` as owner/name"
                        .into(),
                ));
            }
            (Some(named), _) => plan
                .iter()
                .find(|part| part.repo.eq_ignore_ascii_case(named.trim()))
                .map(|part| part.repo.clone())
                .ok_or_else(|| about(format!("{named} isn't one of this run's repos")))?,
        };
        let mut criteria = Vec::new();
        for n in &ticket.covers {
            let (theirs, criterion) = n
                .checked_sub(1)
                .and_then(|at| approved.get(at))
                .ok_or_else(|| about(format!("there is no criterion {n}")))?;
            if *theirs != repo {
                return Err(about(format!(
                    "criterion {n} is about {theirs}, not {repo}"
                )));
            }
            if !covered.insert(*n) {
                return Err(about(format!(
                    "criterion {n} is already covered. Each belongs to the one ticket that \
                     finishes it; give an earlier step a criterion of its own"
                )));
            }
            criteria.push((*criterion).clone());
        }
        criteria.extend(clean_criteria(&ticket.criteria).map_err(about)?);
        if criteria.is_empty() || criteria.len() > MAX_CRITERIA {
            return Err(about(format!(
                "it needs 1 to {MAX_CRITERIA} criteria, from `covers` and `criteria` together"
            )));
        }
        let mut depends_on = ticket.depends_on.clone();
        depends_on.sort_unstable();
        depends_on.dedup();
        if depends_on.iter().any(|n| *n >= number) {
            return Err(about(
                "it can only depend on tickets listed before it, by their number from 1".into(),
            ));
        }
        let mut expected_paths = ticket
            .expected_paths
            .iter()
            .map(|p| clean_path(p))
            .collect::<Result<Vec<_>, _>>()
            .map_err(about)?;
        expected_paths.sort();
        expected_paths.dedup();
        tickets.push(PlannedTicket {
            repo,
            title,
            scope,
            criteria,
            depends_on,
            expected_paths,
        });
    }
    let missed: Vec<String> = (1..=approved.len())
        .filter(|n| !covered.contains(n))
        .map(|n| n.to_string())
        .collect();
    if !missed.is_empty() {
        return Err(format!(
            "no ticket covers criteria {}; every approved criterion needs one",
            missed.join(", ")
        ));
    }
    Ok(Breakdown {
        tickets,
        checks: clean_criteria(&data.checks)?,
        notes: data
            .notes
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(String::from),
        criteria: plan
            .into_iter()
            .map(|TicketCriteria { repo, criteria, .. }| RepoCriteria { repo, criteria })
            .collect(),
    })
}

/// Where a run goes once its criteria are through gate A. `too_big` is what
/// refine said of the work.
pub(super) fn stage_after_gate_a(run: &FactoryRun, too_big: bool) -> Stage {
    let always = run
        .line()
        .is_some_and(|line| line.breakdown == BreakdownMode::Always);
    if too_big || always {
        Stage::Breakdown
    } else {
        Stage::BuildQueued
    }
}

/// A breakdown step reported done. The split goes on the run, then to the
/// checker, gate B or the build, as the line says.
pub(super) async fn report_breakdown_done(
    state: &AppState,
    step: BoundStep,
    run: &FactoryRun,
    report: &Report<'_>,
    data: &BreakdownData,
) -> Result<Value, ReportError> {
    let db = state
        .db
        .pool()
        .map_err(|e| ReportError::Caller(e.to_string()))?;
    let gone = || ReportError::Caller(NO_LONGER_LIVE.into());
    let mut tx = db.begin().await?;
    lock_live(&mut tx, step).await?;
    if open_request_for_step(db, step.id)
        .await?
        .is_some_and(|r| r.kind == RequestKind::Question)
    {
        return Err(ReportError::Caller(OPEN_QUESTION_BLOCKS_DONE.into()));
    }
    let breakdown = checked(run, data).map_err(ReportError::Caller)?;
    if !record_report(&mut tx, report).await? {
        return Err(gone());
    }
    sqlx::query("UPDATE factory_runs SET breakdown = $2, updated_at = now() WHERE id = $1")
        .bind(run.id)
        .bind(Json(&breakdown))
        .execute(&mut *tx)
        .await?;
    let count = breakdown.tickets.len().to_string();
    record_event(&mut *tx, run.id, "broken_down", Some(&count)).await?;
    let run = FactoryRun {
        breakdown: Some(Json(breakdown)),
        ..run.clone()
    };

    let review = run.line().map(|l| l.criteria_review).unwrap_or_default();
    if review == CriteriaReviewMode::On {
        let planning = run.planning_workspace_id.ok_or_else(gone)?;
        if !set_stage(&mut tx, run.id, Stage::Breakdown, Stage::BreakdownReview).await? {
            return Err(gone());
        }
        start_step(&mut tx, run.id, None, StepKind::BreakdownReview, planning).await?;
        tx.commit().await?;
        tick_soon(state);
    } else {
        let next = gate_b_or_build(&mut tx, &run, Stage::Breakdown, &GateReason::Line, step.id)
            .await?
            .ok_or_else(gone)?;
        tx.commit().await?;
        next.announce(state, db, run.id).await;
    }
    Ok(json!({ "status": "done", "next": NEXT_AFTER_BREAKDOWN }))
}

/// Moves a run whose split is through, from `from`, to gate B or to the build
/// queue, under the caller's run lock. `None` when the run isn't building in
/// `from`.
pub(super) async fn gate_b_or_build(
    conn: &mut PgConnection,
    run: &FactoryRun,
    from: Stage,
    reason: &GateReason,
    step_id: Uuid,
) -> sqlx::Result<Option<Next>> {
    let Some(Json(breakdown)) = &run.breakdown else {
        return Err(no_breakdown(run));
    };
    let gate = run.line().map(|l| l.gate_b()).unwrap_or_default();
    if !reason.forces_gate() && gate == GateMode::Auto {
        let by = reason.passed_by();
        return Ok(pass_gate_b(conn, run, from, by)
            .await?
            .then_some(Next::BuildQueued));
    }
    if !set_stage(&mut *conn, run.id, from, Stage::GateB).await? {
        return Ok(None);
    }
    let concern = reason.title_note();
    let title = format!("Factory tickets to approve{concern}: {}", run.plan_label());
    let request = insert_run_request(
        conn,
        &NewRunRequest {
            run_id: run.id,
            ticket_id: None,
            step_id: Some(step_id),
            kind: RequestKind::Gate,
            title: &title,
            body: &outline(breakdown),
            body_source: BodySource::Planner,
            purpose: RequestPurpose::GateB,
            checker_notes: reason.checker_notes(),
            options: &approve_options(),
        },
    )
    .await?
    .ok_or_else(|| {
        sqlx::Error::Protocol(format!(
            "couldn't file gate B for run {}: it already has an open request or a live step",
            run.id
        ))
    })?;
    Ok(Some(Next::Gate(request)))
}

fn no_breakdown(run: &FactoryRun) -> sqlx::Error {
    sqlx::Error::Protocol(format!("run {} has no breakdown to approve", run.id))
}

/// Makes the split's tickets and queues their builds, under the caller's run
/// lock. False when the run isn't building in `from`.
async fn pass_gate_b(
    conn: &mut PgConnection,
    run: &FactoryRun,
    from: Stage,
    by: GatePassedBy,
) -> sqlx::Result<bool> {
    let Some(Json(breakdown)) = &run.breakdown else {
        return Err(no_breakdown(run));
    };
    if run.status != "building" || run.stage() != Some(from) {
        return Ok(false);
    }
    // Nothing refers to the tickets the run was queued with: none has been
    // built, and a request, step or event before the build is about the run.
    let repos: Vec<(String, Uuid, Option<bool>)> = sqlx::query_as(
        "WITH gone AS (DELETE FROM factory_tickets WHERE run_id = $1 RETURNING repo_id, repo_private)
         SELECT r.owner || '/' || r.repo, g.repo_id, g.repo_private
         FROM gone g JOIN repos r ON r.id = g.repo_id",
    )
    .bind(run.id)
    .fetch_all(&mut *conn)
    .await?;
    for (number, ticket) in (1i32..).zip(&breakdown.tickets) {
        let (_, repo_id, private) = repos
            .iter()
            .find(|(name, ..)| name.eq_ignore_ascii_case(&ticket.repo))
            .ok_or_else(|| {
                sqlx::Error::Protocol(format!(
                    "run {} no longer builds in {}",
                    run.id, ticket.repo
                ))
            })?;
        sqlx::query(
            "INSERT INTO factory_tickets
                (run_id, position, repo_id, repo_private, criteria,
                 number, title, scope, depends_on, expected_paths)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(run.id)
        .bind(number - 1)
        .bind(repo_id)
        .bind(private)
        .bind(Json(&ticket.criteria))
        .bind(number)
        .bind(&ticket.title)
        .bind(&ticket.scope)
        .bind(&ticket.depends_on)
        .bind(&ticket.expected_paths)
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query("UPDATE factory_runs SET gate_b_passed_by = $2 WHERE id = $1")
        .bind(run.id)
        .bind(by.as_str())
        .execute(&mut *conn)
        .await?;
    set_stage(conn, run.id, from, Stage::BuildQueued).await
}

/// A split in words, each ticket with what it does and waits for: gate B's
/// body, and what the checker reads. The planner's words.
pub(super) fn outline(breakdown: &Breakdown) -> String {
    let mut parts: Vec<String> = (1..)
        .zip(&breakdown.tickets)
        .map(|(number, ticket)| {
            let waits = if ticket.depends_on.is_empty() {
                String::new()
            } else {
                let on: Vec<String> = ticket.depends_on.iter().map(i32::to_string).collect();
                format!("Waits for ticket {} to merge.\n", on.join(", "))
            };
            let approved = breakdown
                .criteria
                .iter()
                .find(|r| r.repo == ticket.repo)
                .map_or(&[][..], |r| &r.criteria);
            let criteria: String = ticket
                .criteria
                .iter()
                .map(|c| {
                    let added = if approved.contains(c) {
                        ""
                    } else {
                        " (added by the split)"
                    };
                    format!("- {c}{added}\n")
                })
                .collect();
            format!(
                "Ticket {number} ({}): {}\n{}\n{waits}Criteria:\n{criteria}Expects to change: {}",
                ticket.repo,
                ticket.title,
                ticket.scope,
                ticket.expected_paths.join(", "),
            )
        })
        .collect();
    if !breakdown.checks.is_empty() {
        let checks: String = breakdown
            .checks
            .iter()
            .map(|c| format!("- {c}\n"))
            .collect();
        parts.push(format!(
            "Once everything has merged, check:\n{}",
            checks.trim_end()
        ));
    }
    if let Some(notes) = &breakdown.notes {
        parts.push(format!("Notes: {notes}"));
    }
    parts.join("\n\n")
}

/// The user's answer at gate B: approve the tickets, send them back to the
/// planner with what to change, or fail the run.
pub(super) async fn answer_gate_b(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    match choice {
        Some(APPROVE_OPTION) => approve(state, request, text, via).await,
        Some(SEND_BACK_OPTION) => {
            let note = text.ok_or_else(|| {
                AnswerError::Invalid("write what the planner should change".into())
            })?;
            send_back(state, request, note, via).await
        }
        Some(FAIL_OPTION) => fail_from_request(state, request, text, via, FAILED_AT_GATE_B).await,
        _ => Err(choose_one_of(request)),
    }
}

async fn approve(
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
    if !record_answer(&mut tx, request.id, text, Some(APPROVE_OPTION), via).await?
        || !pass_gate_b(&mut tx, &run, Stage::GateB, GatePassedBy::User).await?
    {
        return Err(AnswerError::Closed);
    }
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    tick_soon(state);
    Ok(Answered::Approved)
}

async fn send_back(
    state: &AppState,
    request: &FactoryRequest,
    note: &str,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = lock_and_get_run(&mut tx, request.run_id)
        .await?
        .ok_or(AnswerError::NotFound)?;
    let open = planning_workspace_open(&mut tx, &run).await?;
    let Some(planning) = run.planning_workspace_id.filter(|_| open) else {
        return Err(AnswerError::Invalid(
            "the planning workspace is gone, so the planner can't split the work again; fail the \
             run instead"
                .into(),
        ));
    };
    if !record_answer(&mut tx, request.id, Some(note), Some(SEND_BACK_OPTION), via).await?
        || !set_stage(&mut tx, run.id, Stage::GateB, Stage::Breakdown).await?
    {
        return Err(AnswerError::Closed);
    }
    start_step(&mut tx, run.id, None, StepKind::Breakdown, planning).await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    let message = breakdown_send_back_message(note);
    let delivered = send_step_message(state, run.id, planning, &message).await;
    let detail = if delivered {
        "delivered"
    } else {
        "not delivered"
    };
    if let Err(e) = record_event(db, run.id, "tickets_sent_back", Some(detail)).await {
        tracing::warn!("[factory] couldn't record the answer's delivery: {e}");
    }
    Ok(Answered::Resumed { delivered })
}

/// The approved criteria as the planner's breakdown refers to them, numbered
/// straight through every repo.
pub(super) fn numbered_criteria(run: &FactoryRun) -> String {
    numbered_by_repo(&run.plan_criteria())
}

#[cfg(test)]
mod tests {
    use super::super::store::TicketSummary;
    use super::*;

    fn run(repos: &[(&str, &[&str])]) -> FactoryRun {
        let mut run = FactoryRun::for_tests();
        run.tickets = Json(
            repos
                .iter()
                .map(|(repo, criteria)| TicketSummary {
                    criteria: criteria.iter().map(|c| c.to_string()).collect(),
                    ..TicketSummary::for_tests(repo)
                })
                .collect(),
        );
        run
    }

    fn ticket(title: &str, more: Value) -> Value {
        let mut ticket = json!({ "title": title, "scope": "Do it.", "expectedPaths": ["src"] });
        for (key, value) in more.as_object().unwrap() {
            ticket[key] = value.clone();
        }
        ticket
    }

    fn split(run: &FactoryRun, tickets: Value) -> Result<Breakdown, String> {
        let data = BreakdownData::parse(&json!({ "tickets": tickets }))?;
        checked(run, &data)
    }

    #[test]
    fn a_ticket_gets_the_approved_wording_of_what_it_covers_and_its_own_criteria() {
        let run = run(&[("a", &["Saves", "Loads"])]);
        let split = split(
            &run,
            json!([
                ticket(
                    "Store",
                    json!({ "covers": [1], "criteria": [" Table exists "] })
                ),
                ticket("Page", json!({ "covers": [2], "dependsOn": [1, 1] })),
            ]),
        )
        .unwrap();
        assert_eq!(split.tickets[0].criteria, ["Saves", "Table exists"]);
        assert_eq!(split.tickets[0].repo, "o/a");
        assert_eq!(split.tickets[1].criteria, ["Loads"]);
        assert_eq!(split.tickets[1].depends_on, [1]);
        assert_eq!(split.criteria[0].criteria, ["Saves", "Loads"]);
    }

    #[test]
    fn a_split_that_doesnt_fit_the_approved_criteria_is_refused() {
        let one = run(&[("a", &["Saves", "Loads"])]);
        let two = run(&[("a", &["Saves"]), ("b", &["Loads"])]);
        for (run, tickets, why) in [
            (
                &one,
                json!([ticket("A", json!({ "covers": [1] }))]),
                "no ticket covers criteria 2",
            ),
            (
                &one,
                json!([ticket("A", json!({ "covers": [1, 2, 3] }))]),
                "no criterion 3",
            ),
            (
                &one,
                json!([
                    ticket("A", json!({ "covers": [1, 2] })),
                    ticket("B", json!({ "covers": [2] })),
                ]),
                "criterion 2 is already covered",
            ),
            (
                &one,
                json!([ticket("A", json!({ "covers": [1, 2], "dependsOn": [1] }))]),
                "tickets listed before it",
            ),
            (
                &one,
                json!([
                    ticket("A", json!({ "covers": [1] })),
                    ticket("a ", json!({ "covers": [2] })),
                ]),
                "same title",
            ),
            (
                &one,
                json!([
                    ticket("A", json!({ "covers": [1, 2] })),
                    ticket("B", json!({}))
                ]),
                "needs 1 to 20 criteria",
            ),
            (
                &two,
                json!([ticket("A", json!({ "covers": [1, 2] }))]),
                "several repos",
            ),
            (
                &two,
                json!([ticket("A", json!({ "repo": "o/a", "covers": [1, 2] }))]),
                "criterion 2 is about o/b",
            ),
            (
                &two,
                json!([ticket("A", json!({ "repo": "o/c", "covers": [1] }))]),
                "o/c isn't one of this run's repos",
            ),
        ] {
            let refused = split(run, tickets).unwrap_err();
            assert!(refused.contains(why), "{refused}");
        }
    }

    #[test]
    fn expected_paths_are_plain_paths_inside_the_repo() {
        assert_eq!(clean_path(" ./src/lib/ ").unwrap(), "src/lib");
        assert_eq!(clean_path("Cargo.toml").unwrap(), "Cargo.toml");
        for bad in [
            "",
            ".",
            "/",
            "/etc",
            "../x",
            "src/../..",
            "src/*.rs",
            "a//b",
            "a\nb",
        ] {
            assert!(clean_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_gate_body_says_what_each_ticket_does_and_waits_for() {
        let run = run(&[("a", &["Saves", "Loads"])]);
        let mut split = split(
            &run,
            json!([
                ticket("Store", json!({ "covers": [1] })),
                ticket("Page", json!({ "covers": [2], "dependsOn": [1] })),
            ]),
        )
        .unwrap();
        split.checks = vec!["Save, then reload".into()];
        assert_eq!(
            outline(&split),
            "Ticket 1 (o/a): Store\nDo it.\nCriteria:\n- Saves\nExpects to change: src\n\n\
             Ticket 2 (o/a): Page\nDo it.\nWaits for ticket 1 to merge.\nCriteria:\n- Loads\n\
             Expects to change: src\n\n\
             Once everything has merged, check:\n- Save, then reload"
        );
    }

    #[test]
    fn the_planner_is_told_the_real_limit_on_tickets() {
        let limit = format!("at most {MAX_TICKETS}.");
        assert!(super::super::protocol::BREAKDOWN_TASK.contains(&limit));
    }
}
