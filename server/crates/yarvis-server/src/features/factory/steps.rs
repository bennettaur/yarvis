//! A run's steps. A step is one job in a run: a planner or builder session's
//! turn at refining, splitting or building, bound to that session's terminal,
//! or one review by the criteria checker or the PR reviewer, which have no session.
//! Requests, what a run waits on the user for, are in `requests.rs`.
//!
//! A building run's `stage` says where it is: its own while it is planned,
//! then the status of each of its tickets (`store::FactoryTicket`), which are
//! built, reviewed and shipped apart. There is one per repo, or as many as
//! breakdown made. Gate A is the user's approval of the criteria, and gate B
//! of the tickets the work was split into.
//!
//! | Stage           | Next                | When                                        |
//! |-----------------|---------------------|---------------------------------------------|
//! | refine          | criteria_review     | refine done, the line's checker on          |
//! | refine          | as criteria_review  | refine done, the checker off                |
//! |                 | on a pass           |                                             |
//! | refine          | (run fails or waits)| the ticket too vague (`onVague`)            |
//! | criteria_review | refine              | the checker revised, rounds left            |
//! | criteria_review | gate_a              | the checker wants a person, ran out of      |
//! |                 |                     | rounds, or passed on an `ask` line          |
//! | criteria_review | breakdown           | passed on an `auto` line, and the work is   |
//! |                 |                     | too big for one PR or the line always splits|
//! | criteria_review | build_queued        | passed on an `auto` line, any other work    |
//! | gate_a          | breakdown or        | the user approved                           |
//! |                 | build_queued        |                                             |
//! | gate_a          | refine              | the user sent the criteria back             |
//! | breakdown       | breakdown_review    | the split done, the line's checker on       |
//! | breakdown       | gate_b/build_queued | the split done, the checker off             |
//! | breakdown_review| breakdown           | the checker revised, rounds left            |
//! | breakdown_review| gate_b/build_queued | as criteria_review, for the tickets         |
//! | gate_b          | build_queued        | the user approved                           |
//! | gate_b          | breakdown           | the user sent the tickets back              |
//! | build_queued    | build               | the tick created the build workspace        |
//! | build           | pr_review           | the builder reported done with its PR, or   |
//! |                 |                     | the engine settled it after a quiet turn    |
//! | pr_review       | build               | the reviewer asked for a fix, rounds left,  |
//! |                 |                     | or the user chose Fix again                 |
//! | pr_review       | (it is pr_open)     | the reviewer passed, or the user chose      |
//! |                 |                     | Ship it as is                               |
//! | pr_review       | (waits)             | the reviewer wants a person, or still wants |
//! |                 |                     | a fix after the line's `fixRounds`          |
//! | (all merged)    | integration         | the run has several tickets, and the line   |
//! |                 |                     | has the final check or gate C on            |
//! | integration     | gate_c              | the check found problems or failed twice,   |
//! |                 |                     | or passed on an `ask` line                  |
//! | integration     | (run is merged)     | the check passed on an `auto` line          |
//! | gate_c          | (run is merged)     | the user signed off                         |
//! | gate_c          | build_queued        | the user had the problems fixed, which adds |
//! |                 |                     | tickets                                     |
//! | gate_c          | integration         | the user ran a failed check again           |
//!
//! A run can wait on a request with no live step: at gate A, B or C, on the
//! escalation for a vague ticket, on the ones after the criteria checker or
//! the PR reviewer failed twice, on an unresolved PR review, and while
//! shipping (`ship.rs`). Those requests are filed with `insert_run_request`.
//!
//! Once planned, the changes below are a ticket's. The run is `building` while
//! any ticket is still built or reviewed, then `pr_open` while any ships, and
//! ends once all have, as the one that went worst (failed, closed, handed off,
//! merged). Failing in a planning stage ends the run with every ticket.
//!
//! Who moves each status:
//!
//! | What    | Change                       | Moved by                                            |
//! |---------|------------------------------|-----------------------------------------------------|
//! | run     | queued → building            | the engine's claim (`store::claim_next`)            |
//! | ticket  | building → pr_open           | the PR reviewer passing, or the user shipping it    |
//! |         |                              | from the unresolved review's request                |
//! | either  | building → failed            | the session reporting failed; the engine (workspace |
//! |         |                              | error, archived, time limit); the user failing it   |
//! |         |                              | from an escalation                                  |
//! | ticket  | pr_open → merged             | the tick following the PR (`ship.rs`) seeing it     |
//! |         |                              | merged                                              |
//! | ticket  | pr_open → closed/handed_off/ | the user, from a shipping request (`ship.rs`)       |
//! |         | failed                       |                                                     |
//! | run     | queued/building/pr_open →    | the user's Cancel                                   |
//! |         | cancelled                    |                                                     |
//! | step    | → running                    | recording the workspace (`store::set_workspace`)    |
//! | step    | running → waiting            | the session reporting waiting_for_human or blocked, |
//! |         |                              | or a second turn end without a report               |
//! | step    | waiting → running            | the user's answer, or the session working again     |
//! | step    | running → done/failed        | the session's report, with its ticket or run        |
//! | step    | live → done/failed/cancelled | its ticket or run ending                            |
//! | request | → open                       | factory_ask_human, a blocked report, an escalation  |
//! | request | open → answered              | the user                                            |
//! | request | open → cancelled             | its ticket or run ending                            |
//!
//! A run or ticket never ends without its live step ending in the same transaction. A
//! step can move between running and waiting while its run stays building.
//! Every transaction that changes a run and its step locks the run row first
//! ([`lock_run`]), so two of them can't deadlock.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::schema::InputValidator;

use super::breakdown::BreakdownData;
use super::shaping::plan::MAX_REPOS;
use crate::features::workspaces::poller::MAX_PR_NUMBER;

/// Longest summary a session may report. It shows on the run's row.
pub const MAX_SUMMARY_CHARS: usize = 2000;

/// The most acceptance criteria refine may write for one repo.
pub const MAX_CRITERIA: usize = 20;
/// Longest single criterion. Each is one checkable outcome on one line.
pub const MAX_CRITERION_CHARS: usize = 500;
/// Longest note refine may leave beside its criteria.
pub const MAX_REFINE_NOTES_CHARS: usize = 2000;
/// Longest `owner/name` a report may carry.
pub(super) const MAX_REPO_NAME_CHARS: usize = 200;

/// What a step does. Each kind has its own schema for the `data` a session
/// reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepKind {
    /// The planner writes the run's acceptance criteria.
    Refine,
    /// A read-only Claude Code run judges the criteria. It has no session,
    /// so it never reports through the factory tools.
    CriteriaReview,
    /// The planner splits the run's work into tickets.
    Breakdown,
    /// A read-only Claude Code run judges the split, as it does the criteria.
    BreakdownReview,
    /// The builder opens the PR, or fixes what the PR reviewer found.
    Build,
    /// A read-only Claude Code run reviews the PR against the criteria. Like
    /// the criteria checker, it has no session.
    PrReview,
    /// A read-only Claude Code run judges the merged code of a run with several
    /// tickets. It has no session either, and no workspace.
    Integration,
}

impl StepKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "refine" => Some(Self::Refine),
            "criteria_review" => Some(Self::CriteriaReview),
            "breakdown" => Some(Self::Breakdown),
            "breakdown_review" => Some(Self::BreakdownReview),
            "build" => Some(Self::Build),
            "pr_review" => Some(Self::PrReview),
            "integration" => Some(Self::Integration),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Refine => "refine",
            Self::CriteriaReview => "criteria_review",
            Self::Breakdown => "breakdown",
            Self::BreakdownReview => "breakdown_review",
            Self::Build => "build",
            Self::PrReview => "pr_review",
            Self::Integration => "integration",
        }
    }

    /// Whether an agent session does the step and reports it.
    pub fn has_session(self) -> bool {
        !matches!(
            self,
            Self::CriteriaReview | Self::BreakdownReview | Self::PrReview | Self::Integration
        )
    }

    /// Whether the run's planner does the step, in its planning workspace.
    pub fn is_planning(self) -> bool {
        matches!(self, Self::Refine | Self::Breakdown)
    }

    /// Checks the `data` a session reported for a step of this kind.
    pub fn check_data(self, data: &Value) -> Result<(), String> {
        match self {
            Self::Refine => RefineData::parse(data).map(|_| ()),
            Self::Breakdown => BreakdownData::parse(data).map(|_| ()),
            Self::CriteriaReview | Self::BreakdownReview | Self::PrReview | Self::Integration => {
                Err("a review has no session to report this way".into())
            }
            Self::Build => BUILD_DATA.validate(data),
        }
    }
}

/// How complete refine judged the ticket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefineVerdict {
    /// Complete enough to write criteria from, with no questions.
    Complete,
    /// It had gaps that change what gets built; refine asked about them.
    Gaps,
    /// Too vague to build. The line's `onVague` decides what happens.
    Vague,
    /// Too big for one PR, so the planner breaks it down after gate A.
    TooBig,
}

impl RefineVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Gaps => "gaps",
            Self::Vague => "vague",
            Self::TooBig => "too_big",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "complete" => Some(Self::Complete),
            "gaps" => Some(Self::Gaps),
            "vague" => Some(Self::Vague),
            "too_big" => Some(Self::TooBig),
            _ => None,
        }
    }
}

/// What a refine step reports with done.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefineData {
    pub verdict: RefineVerdict,
    /// For a run in one repo.
    #[serde(default)]
    pub criteria: Vec<String>,
    /// For a run in several: each repo's own.
    #[serde(default)]
    pub repos: Vec<RepoCriteria>,
    #[serde(default)]
    pub notes: Option<String>,
}

/// One repo's criteria, as a planner reported them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoCriteria {
    /// `owner/name`, as the planner's brief lists it.
    pub repo: String,
    pub criteria: Vec<String>,
}

/// Trims each criterion and refuses one that isn't a line of text.
pub(super) fn clean_criteria(criteria: &[String]) -> Result<Vec<String>, String> {
    let criteria: Vec<String> = criteria.iter().map(|c| c.trim().to_string()).collect();
    if criteria.iter().any(|c| c.is_empty()) {
        return Err("a criterion can't be empty".into());
    }
    if criteria.iter().any(|c| c.chars().any(char::is_control)) {
        return Err("each criterion is one line, with no line breaks".into());
    }
    Ok(criteria)
}

impl RefineData {
    /// Checks the shape, then what a schema can't say: criteria are needed
    /// unless the ticket is too vague, and each one is a single line.
    /// Criteria and notes come back trimmed.
    pub fn parse(data: &Value) -> Result<Self, String> {
        REFINE_DATA.validate(data)?;
        let mut parsed: Self = serde_json::from_value(data.clone()).map_err(|e| e.to_string())?;
        parsed.criteria = clean_criteria(&parsed.criteria)?;
        for repo in &mut parsed.repos {
            repo.criteria = clean_criteria(&repo.criteria)?;
        }
        parsed.notes = parsed
            .notes
            .map(|n| n.trim().to_string())
            .filter(|n| !n.is_empty());
        match parsed.verdict {
            RefineVerdict::Vague if parsed.notes.is_none() => {
                Err("a vague verdict needs notes saying what is missing".into())
            }
            RefineVerdict::Vague => Ok(parsed),
            _ if parsed.criteria.is_empty()
                && (parsed.repos.is_empty()
                    || parsed.repos.iter().any(|r| r.criteria.is_empty())) =>
            {
                Err("write at least one acceptance criterion".into())
            }
            _ => Ok(parsed),
        }
    }
}

static REFINE_DATA: LazyLock<InputValidator> = LazyLock::new(|| {
    InputValidator::new(&json!({
        "type": "object",
        "required": ["verdict"],
        "properties": {
            "verdict": { "enum": ["complete", "gaps", "vague", "too_big"] },
            "criteria": {
                "type": "array",
                "maxItems": MAX_CRITERIA,
                "items": { "type": "string", "maxLength": MAX_CRITERION_CHARS },
            },
            "repos": {
                "type": "array",
                "maxItems": MAX_REPOS,
                "items": {
                    "type": "object",
                    "required": ["repo", "criteria"],
                    "properties": {
                        "repo": { "type": "string", "maxLength": MAX_REPO_NAME_CHARS },
                        "criteria": {
                            "type": "array",
                            "maxItems": MAX_CRITERIA,
                            "items": { "type": "string", "maxLength": MAX_CRITERION_CHARS },
                        },
                    },
                    "propertyNames": { "enum": ["repo", "criteria"] },
                },
            },
            "notes": { "type": "string", "maxLength": MAX_REFINE_NOTES_CHARS },
        },
        "propertyNames": { "enum": ["verdict", "criteria", "repos", "notes"] },
    }))
    .expect("the refine data schema compiles")
});

static BUILD_DATA: LazyLock<InputValidator> = LazyLock::new(|| {
    InputValidator::new(&json!({
        "type": "object",
        "properties": {
            "prNumber": { "type": "integer", "minimum": 1, "maximum": MAX_PR_NUMBER },
        },
        // The validator only strips unknown keys under `additionalProperties:
        // false`, so unknown keys are refused by name.
        "propertyNames": { "enum": ["prNumber"] },
    }))
    .expect("the build data schema compiles")
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(type_name = "factory_step_status", rename_all = "snake_case")]
pub enum StepStatus {
    Running,
    /// Held for the user. Still bound to its terminal, but the factory tools
    /// refuse calls until it runs again.
    Waiting,
    Done,
    Failed,
    Cancelled,
}

/// What a session reports with `factory_complete_step`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StepOutcome {
    Done,
    WaitingForHuman,
    Blocked,
    Failed,
}

impl StepOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::WaitingForHuman => "waiting_for_human",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
        }
    }
}

/// The status a report moves a running step to.
pub fn step_status_after(outcome: StepOutcome) -> StepStatus {
    match outcome {
        StepOutcome::Done => StepStatus::Done,
        StepOutcome::Failed => StepStatus::Failed,
        StepOutcome::WaitingForHuman | StepOutcome::Blocked => StepStatus::Waiting,
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryStep {
    pub id: Uuid,
    pub run_id: Uuid,
    /// The ticket a build or PR review is for; `None` for a step of the plan.
    pub ticket_id: Option<Uuid>,
    pub kind: String,
    pub status: StepStatus,
    /// What the session reported. Null until it reports, and on a step the
    /// app settled.
    pub outcome: Option<String>,
    /// The session's own words when `outcome` is set; otherwise the app's.
    pub summary: Option<String>,
    pub data: Option<Value>,
    pub workspace_id: Option<Uuid>,
    #[serde(skip)]
    pub session_key: Option<String>,
    #[serde(skip)]
    pub unreported_turns: i32,
    #[serde(skip)]
    pub held_turn_ended: bool,
    pub created_at: Timestamp,
    #[serde(skip)]
    pub running_since: Timestamp,
    pub finished_at: Option<Timestamp>,
    pub updated_at: Timestamp,
}

/// The live step a terminal is bound to, as the MCP endpoint reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundStep {
    pub id: Uuid,
    pub run_id: Uuid,
    /// As [`FactoryStep::ticket_id`].
    pub ticket_id: Option<Uuid>,
    pub kind: StepKind,
    pub status: StepStatus,
    /// The repo the step is in was private when queued, or for the planner,
    /// every repo of its run. Unknown counts as public.
    pub private_repo: bool,
}

const AGENT_SESSION_PREFIX: &str = "ws-claude:";

/// The session key a build step's workspace agent runs under.
pub fn agent_session_key(workspace_id: Uuid) -> String {
    format!("{AGENT_SESSION_PREFIX}{workspace_id}")
}

/// Locks a run's row and its tickets' for the rest of the transaction and
/// returns the run's status. Taken first by every transaction that changes a
/// run or ticket and its step: a step or event row's foreign key also locks
/// the run, so a transaction that took the ticket first could deadlock.
pub async fn lock_run(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<Option<String>> {
    let status = sqlx::query_scalar("SELECT status FROM factory_runs WHERE id = $1 FOR UPDATE")
        .bind(run_id)
        .fetch_optional(&mut *conn)
        .await?;
    sqlx::query("SELECT 1 FROM factory_tickets WHERE run_id = $1 ORDER BY id FOR UPDATE")
        .bind(run_id)
        .execute(conn)
        .await?;
    Ok(status)
}

/// Locks a step's row, after its run's, and returns its status.
pub async fn lock_step(conn: &mut PgConnection, step_id: Uuid) -> sqlx::Result<Option<StepStatus>> {
    sqlx::query_scalar("SELECT status FROM factory_steps WHERE id = $1 FOR UPDATE")
        .bind(step_id)
        .fetch_optional(conn)
        .await
}

/// Starts a step of `kind` in `workspace_id`. `ticket_id` is set for a step
/// of a ticket (a build or a PR review) and `None` for one of the whole run,
/// which the table checks. A step with a session is bound
/// to the workspace's agent terminal; the criteria checker's isn't, so the
/// planner's terminal never gets the factory tools for it. A step with a
/// session takes no live notes until its opening message has been sent.
pub async fn start_step(
    conn: &mut PgConnection,
    run_id: Uuid,
    ticket_id: Option<Uuid>,
    kind: StepKind,
    workspace_id: Uuid,
) -> sqlx::Result<Uuid> {
    sqlx::query_scalar(
        "INSERT INTO factory_steps
            (run_id, ticket_id, kind, workspace_id, session_key, awaiting_message)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id",
    )
    .bind(run_id)
    .bind(ticket_id)
    .bind(kind.as_str())
    .bind(workspace_id)
    .bind(kind.has_session().then(|| agent_session_key(workspace_id)))
    .bind(kind.has_session())
    .fetch_one(conn)
    .await
}

/// The live step `session_key` is bound to.
pub async fn bound_step(db: &PgPool, session_key: &str) -> sqlx::Result<Option<BoundStep>> {
    type Row = (Uuid, Uuid, Option<Uuid>, String, StepStatus, Option<bool>);
    let row: Option<Row> = sqlx::query_as(
        "SELECT s.id, s.run_id, s.ticket_id, s.kind, s.status,
                (SELECT bool_and(COALESCE(t.repo_private, false)) FROM factory_tickets t
                 WHERE t.run_id = s.run_id AND (s.ticket_id IS NULL OR t.id = s.ticket_id))
         FROM factory_steps s
         WHERE s.session_key = $1 AND s.status IN ('running', 'waiting')",
    )
    .bind(session_key)
    .fetch_optional(db)
    .await?;
    Ok(
        row.and_then(|(id, run_id, ticket_id, kind, status, private)| {
            StepKind::parse(&kind).map(|kind| BoundStep {
                id,
                run_id,
                ticket_id,
                kind,
                status,
                private_repo: private == Some(true),
            })
        }),
    )
}

/// Whether any of `workspace_ids` is the planning or build workspace of a run
/// still in flight (building, or shipping its PRs), and if so whether every
/// repo such a workspace holds is known to be private. A planner's terminal keeps its
/// session between steps (at gate A, in review), and a builder's while its
/// PR ships, so their tool limits follow the run, not only a live step.
pub async fn in_flight_run_workspace(
    db: &PgPool,
    workspace_ids: &[Uuid],
) -> sqlx::Result<Option<bool>> {
    if workspace_ids.is_empty() {
        return Ok(None);
    }
    let private: Vec<Option<bool>> = sqlx::query_scalar(
        "SELECT t.repo_private FROM factory_runs f JOIN factory_tickets t ON t.run_id = f.id
         WHERE f.status IN ('building', 'pr_open')
           AND (f.planning_workspace_id = ANY($1) OR t.workspace_id = ANY($1))",
    )
    .bind(workspace_ids)
    .fetch_all(db)
    .await?;
    if private.is_empty() {
        return Ok(None);
    }
    Ok(Some(private.iter().all(|p| *p == Some(true))))
}

/// The workspace a session key names, for an agent terminal's key.
pub fn session_key_workspace(session_key: &str) -> Option<Uuid> {
    session_key
        .strip_prefix(AGENT_SESSION_PREFIX)
        .and_then(|id| Uuid::parse_str(id).ok())
}

/// The live step `session_key` is bound to, as a full row.
pub async fn live_step_for_session(
    db: &PgPool,
    session_key: &str,
) -> sqlx::Result<Option<FactoryStep>> {
    sqlx::query_as(
        "SELECT * FROM factory_steps
         WHERE session_key = $1 AND status IN ('running', 'waiting')",
    )
    .bind(session_key)
    .fetch_optional(db)
    .await
}

pub async fn get_step(db: &PgPool, id: Uuid) -> sqlx::Result<Option<FactoryStep>> {
    sqlx::query_as("SELECT * FROM factory_steps WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// The steps of each run, oldest first.
pub async fn steps_for_runs(db: &PgPool, run_ids: &[Uuid]) -> sqlx::Result<Vec<FactoryStep>> {
    sqlx::query_as("SELECT * FROM factory_steps WHERE run_id = ANY($1) ORDER BY created_at, id")
        .bind(run_ids)
        .fetch_all(db)
        .await
}

/// Ends every live step of a run with `status`. Code settling a step leaves
/// `outcome` alone and adds `summary` only when the session wrote none.
pub async fn end_run_steps(
    conn: &mut PgConnection,
    run_id: Uuid,
    status: StepStatus,
    summary: Option<&str>,
) -> sqlx::Result<()> {
    end_steps(conn, Some(run_id), None, status, summary).await
}

/// [`end_run_steps`] for one ticket's live step.
pub async fn end_ticket_step(
    conn: &mut PgConnection,
    ticket_id: Uuid,
    status: StepStatus,
    summary: Option<&str>,
) -> sqlx::Result<()> {
    end_steps(conn, None, Some(ticket_id), status, summary).await
}

async fn end_steps(
    conn: &mut PgConnection,
    run_id: Option<Uuid>,
    ticket_id: Option<Uuid>,
    status: StepStatus,
    summary: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_steps
         SET status = $3, summary = COALESCE(summary, $4),
             finished_at = now(), updated_at = now()
         WHERE (run_id = $1 OR ticket_id = $2) AND status IN ('running', 'waiting')",
    )
    .bind(run_id)
    .bind(ticket_id)
    .bind(status)
    .bind(summary)
    .execute(conn)
    .await?;
    Ok(())
}

/// What a running step's session reported.
pub struct Report<'a> {
    pub step_id: Uuid,
    pub session_key: &'a str,
    pub outcome: StepOutcome,
    pub summary: &'a str,
    pub data: &'a Value,
}

/// Records a report on a step still running for that terminal. False when the
/// step has moved on. A waiting_for_human report also needs the step's open
/// question, checked in the same statement, so an answer that lands first
/// makes the report fail rather than leave the step waiting on nothing.
pub async fn record_report(conn: &mut PgConnection, report: &Report<'_>) -> sqlx::Result<bool> {
    let status = step_status_after(report.outcome);
    let finished = matches!(status, StepStatus::Done | StepStatus::Failed);
    let rows = sqlx::query(
        "UPDATE factory_steps
         SET status = $3, outcome = $4, summary = $5, data = $6, unreported_turns = 0,
             held_turn_ended = false,
             finished_at = CASE WHEN $7 THEN now() END,
             updated_at = now()
         WHERE id = $1 AND session_key = $2 AND status = 'running'
           AND ($4 <> 'waiting_for_human' OR EXISTS (
                SELECT 1 FROM factory_requests
                WHERE step_id = $1 AND status = 'open' AND kind = 'question'))",
    )
    .bind(report.step_id)
    .bind(report.session_key)
    .bind(status)
    .bind(report.outcome.as_str())
    .bind(report.summary)
    .bind(report.data)
    .bind(finished)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Counts a turn the session ended without reporting, on a running step.
/// Returns the step with its new count.
pub async fn count_unreported_turn(
    db: &PgPool,
    step_id: Uuid,
) -> sqlx::Result<Option<FactoryStep>> {
    sqlx::query_as(
        "UPDATE factory_steps
         SET unreported_turns = unreported_turns + 1, updated_at = now()
         WHERE id = $1 AND status = 'running'
         RETURNING *",
    )
    .bind(step_id)
    .fetch_optional(db)
    .await
}

/// Records that the turn in which a step went waiting has ended. False when
/// it was already recorded or the step isn't waiting.
pub async fn close_held_turn(db: &PgPool, step_id: Uuid) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE factory_steps SET held_turn_ended = true, updated_at = now()
         WHERE id = $1 AND status = 'waiting' AND NOT held_turn_ended",
    )
    .bind(step_id)
    .execute(db)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Holds a running step for the user after its turn ended. False when it had
/// moved on.
pub async fn hold_step(conn: &mut PgConnection, step_id: Uuid) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE factory_steps
         SET status = 'waiting', held_turn_ended = true, updated_at = now()
         WHERE id = $1 AND status = 'running'",
    )
    .bind(step_id)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Puts a waiting step back to running with a fresh time limit and turn
/// count. False when it wasn't waiting. `awaiting_message` holds live notes
/// back until the message that resumes it (an answer) has been sent.
pub async fn resume_step(
    conn: &mut PgConnection,
    step_id: Uuid,
    awaiting_message: bool,
) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE factory_steps
         SET status = 'running', running_since = now(), unreported_turns = 0,
             held_turn_ended = false, awaiting_message = $2, updated_at = now()
         WHERE id = $1 AND status = 'waiting'",
    )
    .bind(step_id)
    .bind(awaiting_message)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Starts a running step's unreported-turn count again, for an answer that
/// reaches a session still at work, and holds live notes back until the
/// answer has been sent.
pub async fn reset_unreported_turns(conn: &mut PgConnection, step_id: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_steps
         SET unreported_turns = 0, awaiting_message = true, updated_at = now()
         WHERE id = $1 AND status = 'running'",
    )
    .bind(step_id)
    .execute(conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_data_takes_a_pr_number_and_nothing_else() {
        assert!(StepKind::Build.check_data(&json!({})).is_ok());
        assert!(
            StepKind::Build
                .check_data(&json!({ "prNumber": 12 }))
                .is_ok()
        );
        assert!(
            StepKind::Build
                .check_data(&json!({ "prNumber": 0 }))
                .is_err()
        );
        assert!(
            StepKind::Build
                .check_data(&json!({ "prNumber": "12" }))
                .is_err()
        );
        assert!(StepKind::Build.check_data(&json!({ "other": 1 })).is_err());
        assert!(StepKind::Build.check_data(&json!([1])).is_err());
    }

    #[test]
    fn refine_data_needs_criteria_unless_the_ticket_is_vague() {
        let ok = RefineData::parse(&json!({
            "verdict": "complete",
            "criteria": ["  The README lists the Devices page  "],
        }))
        .unwrap();
        assert_eq!(ok.criteria, ["The README lists the Devices page"]);
        assert!(RefineData::parse(&json!({ "verdict": "gaps", "criteria": [] })).is_err());
        assert!(
            RefineData::parse(&json!({ "verdict": "vague", "notes": "No expected behaviour." }))
                .is_ok()
        );
        assert!(RefineData::parse(&json!({ "verdict": "vague" })).is_err());
        let repos = RefineData::parse(&json!({
            "verdict": "complete",
            "repos": [{ "repo": "o/a", "criteria": [" x "] }, { "repo": "o/b", "criteria": ["y"] }],
        }))
        .unwrap();
        assert_eq!(repos.repos[0].criteria, ["x"]);
        let bad = [
            json!({ "verdict": "complete", "criteria": ["two\nlines"] }),
            json!({ "verdict": "complete", "criteria": ["  "] }),
            json!({ "verdict": "maybe", "criteria": ["x"] }),
            json!({ "verdict": "complete", "criteria": ["x"], "extra": 1 }),
            json!({ "verdict": "complete", "criteria": vec!["x"; MAX_CRITERIA + 1] }),
            json!({ "verdict": "complete", "repos": [{ "repo": "o/a", "criteria": [] }] }),
            json!({ "verdict": "complete", "repos": [{ "repo": "o/a", "criteria": ["a\nb"] }] }),
        ];
        for data in bad {
            assert!(RefineData::parse(&data).is_err(), "{data} was accepted");
        }
    }

    #[test]
    fn a_report_moves_the_step_to_the_matching_status() {
        assert_eq!(step_status_after(StepOutcome::Done), StepStatus::Done);
        assert_eq!(step_status_after(StepOutcome::Failed), StepStatus::Failed);
        assert_eq!(step_status_after(StepOutcome::Blocked), StepStatus::Waiting);
        assert_eq!(
            step_status_after(StepOutcome::WaitingForHuman),
            StepStatus::Waiting
        );
    }
}
