//! What a factory run waits on the user for, and how their answers reach the
//! builder. Every open request is a Build item in the bell. Its title is the
//! app's; when the body is the builder's words, it is labelled that way
//! wherever it shows.

use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::breakdown::answer_gate_b;
use super::criteria_review::answer_review_failed;
use super::engine::tick_soon;
use super::feeder::answer_fed;
use super::notes::send_step_message;
use super::pr_review::answer_pr_review;
use super::protocol::resume_message;
use super::refine::{answer_gate, answer_vague, stop_sessions_of};
use super::ship::answer_ship;
use super::steps::{
    StepKind, StepStatus, get_step, lock_run, lock_step, reset_unreported_turns, resume_step,
};
use super::store::{
    FactoryRun, clear_request_bells, fail_run_in, fail_ticket_in, get_run_for, insert_event,
    lock_and_get_run_for,
};
use crate::AppState;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::signed_approvals::UncheckedApproval;

/// Longest question a session may write.
pub const MAX_REQUEST_BODY_CHARS: usize = 4000;
/// Longest label on a request's option button.
pub const MAX_OPTION_CHARS: usize = 80;
pub const MAX_OPTIONS: usize = 3;
/// Longest answer the user may send back.
pub const MAX_ANSWER_CHARS: usize = 4000;

/// An escalation's options. The first sends the builder back to work; the
/// second ends the run as failed.
pub const CONTINUE_OPTION: &str = "Continue the build";
pub const FAIL_OPTION: &str = "Fail the run";
/// The options of gates A and B, beside [`FAIL_OPTION`].
pub const APPROVE_OPTION: &str = "Approve";
pub const SEND_BACK_OPTION: &str = "Send back";
/// The options on a fed ticket waiting for the user to start it.
pub const START_FED_OPTION: &str = "Start";
pub const DROP_FED_OPTION: &str = "Cancel the run";
/// The first option on the escalation for a ticket too vague to refine.
pub const REFINE_AGAIN_OPTION: &str = "Answer and refine again";
/// The first option on the escalation after the criteria checker failed
/// twice.
pub const REVIEW_AGAIN_OPTION: &str = "Review again";
/// The options when the PR reviewer still wants fixes at the line's cap, or
/// flagged the PR for a person, beside [`FAIL_OPTION`].
pub const FIX_AGAIN_OPTION: &str = "Fix again";
pub const SHIP_AS_IS_OPTION: &str = "Ship it as is";
/// The options when the ship stream stopped moving.
pub const KEEP_WAITING_OPTION: &str = "Keep waiting";
pub const STOP_RUN_OPTION: &str = "Stop the run";
/// The options when the PR closed without merging.
pub const ACCEPT_CLOSE_OPTION: &str = "Accept the close";
pub const QUEUE_AGAIN_OPTION: &str = "Queue it again";
/// Gate C's options: end the run, add tickets for what the final check found,
/// or run a check that failed again.
pub const SIGN_OFF_OPTION: &str = "Sign off";
pub const BUILD_FIX_OPTION: &str = "Build a fix";
pub const CHECK_AGAIN_OPTION: &str = "Check again";
/// The first option when the ship stream was dropped with the PR still open.
pub const LEAVE_PR_OPTION: &str = "Leave the PR to me";

/// Labels only the app's own requests offer. A session can't offer them, so
/// a button with one of these labels is always the app's.
const RESERVED_OPTIONS: [&str; 16] = [
    CONTINUE_OPTION,
    FAIL_OPTION,
    APPROVE_OPTION,
    SEND_BACK_OPTION,
    REFINE_AGAIN_OPTION,
    REVIEW_AGAIN_OPTION,
    FIX_AGAIN_OPTION,
    SHIP_AS_IS_OPTION,
    KEEP_WAITING_OPTION,
    STOP_RUN_OPTION,
    ACCEPT_CLOSE_OPTION,
    QUEUE_AGAIN_OPTION,
    LEAVE_PR_OPTION,
    SIGN_OFF_OPTION,
    BUILD_FIX_OPTION,
    CHECK_AGAIN_OPTION,
];

/// What a request is for. Set by the app when it files the request, so an
/// answer is routed on this, never on the label of the option picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestPurpose {
    /// A session's question.
    Question,
    /// A session's blocked report.
    Blocked,
    /// The app's escalation after a session ended turns without reporting.
    Unreported,
    /// Run gate A.
    Gate,
    /// Run gate B: the user approves the tickets.
    GateB,
    /// Run gate C: the user signs off a run whose tickets have all merged.
    GateC,
    /// The escalation for a ticket too vague to refine.
    VagueRefine,
    /// The escalation after the criteria checker failed twice.
    ReviewFailed,
    /// The escalation when the engine couldn't publish an app-identity build.
    PublishFailed,
    /// The user's approval of a PR the bot opened.
    ApprovePr,
    /// The PR reviewer still wants fixes after the line's fix rounds, or
    /// flagged the PR for a person.
    PrReviewUnresolved,
    /// The escalation after the PR reviewer failed twice.
    PrReviewFailed,
    /// The ship stream's stage hasn't moved for too long.
    ShipStalled,
    /// The PR closed without merging.
    PrClosed,
    /// The ship stream was dropped with the PR still open.
    StreamDropped,
    /// The PR's head moved past the one the run ships.
    PrHeadChanged,
    /// A ticket the line's feeder queued, waiting for the user to start it.
    FedConfirm,
    /// An app-identity PR the review passed holds commits the engine didn't
    /// publish, so it can't be approved.
    AppPrUnpublished,
    /// An approved app-identity PR's CI failed.
    AppChecksFailed,
    /// An approved app-identity PR's head moved past the approved commit.
    AppHeadMoved,
    /// GitHub refused the engine's merge of an approved app-identity PR.
    AppMergeRefused,
    /// An approved app-identity PR waited past its grace on checks that
    /// don't finish, no passed check, or a merge state that isn't clean.
    AppMergeBlocked,
}

impl RequestPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Blocked => "blocked",
            Self::Unreported => "unreported",
            Self::Gate => "gate",
            Self::GateB => "gate_b",
            Self::GateC => "gate_c",
            Self::VagueRefine => "vague_refine",
            Self::ReviewFailed => "review_failed",
            Self::PublishFailed => "publish_failed",
            Self::ApprovePr => "approve_pr",
            Self::PrReviewUnresolved => "pr_review_unresolved",
            Self::PrReviewFailed => "pr_review_failed",
            Self::ShipStalled => "ship_stalled",
            Self::PrClosed => "pr_closed",
            Self::StreamDropped => "stream_dropped",
            Self::PrHeadChanged => "pr_head_changed",
            Self::FedConfirm => "fed_confirm",
            Self::AppPrUnpublished => "app_pr_unpublished",
            Self::AppChecksFailed => "app_checks_failed",
            Self::AppHeadMoved => "app_head_moved",
            Self::AppMergeRefused => "app_merge_refused",
            Self::AppMergeBlocked => "app_merge_blocked",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "question" => Self::Question,
            "blocked" => Self::Blocked,
            "unreported" => Self::Unreported,
            "gate" => Self::Gate,
            "gate_b" => Self::GateB,
            "gate_c" => Self::GateC,
            "vague_refine" => Self::VagueRefine,
            "review_failed" => Self::ReviewFailed,
            "publish_failed" => Self::PublishFailed,
            "approve_pr" => Self::ApprovePr,
            "pr_review_unresolved" => Self::PrReviewUnresolved,
            "pr_review_failed" => Self::PrReviewFailed,
            "ship_stalled" => Self::ShipStalled,
            "pr_closed" => Self::PrClosed,
            "stream_dropped" => Self::StreamDropped,
            "pr_head_changed" => Self::PrHeadChanged,
            "fed_confirm" => Self::FedConfirm,
            "app_pr_unpublished" => Self::AppPrUnpublished,
            "app_checks_failed" => Self::AppChecksFailed,
            "app_head_moved" => Self::AppHeadMoved,
            "app_merge_refused" => Self::AppMergeRefused,
            "app_merge_blocked" => Self::AppMergeBlocked,
            _ => return None,
        })
    }

    /// Who wrote a request's `checker_notes`, as the bell and the page name
    /// them. `None` for a purpose whose requests never carry notes.
    pub fn notes_speaker(self) -> Option<&'static str> {
        match self {
            Self::Gate | Self::GateB | Self::VagueRefine | Self::ReviewFailed => {
                Some("The criteria checker")
            }
            Self::GateC => Some("The final check"),
            Self::PrReviewUnresolved | Self::PrReviewFailed => Some("The PR reviewer"),
            Self::Question
            | Self::Blocked
            | Self::Unreported
            | Self::ShipStalled
            | Self::PrClosed
            | Self::StreamDropped
            | Self::PrHeadChanged
            | Self::FedConfirm
            | Self::PublishFailed
            | Self::ApprovePr
            | Self::AppPrUnpublished
            | Self::AppChecksFailed
            | Self::AppHeadMoved
            | Self::AppMergeRefused
            | Self::AppMergeBlocked => None,
        }
    }
}

/// The run's error when the user fails it from an escalation.
pub const FAILED_BY_USER: &str = "Failed by the user from an escalation";

/// Whose words a request's body is. The title is always the app's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodySource {
    App,
    /// A build step's session.
    Builder,
    /// A refine step's session, or the criteria and notes it wrote.
    Planner,
}

impl BodySource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Builder => "builder",
            Self::Planner => "planner",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "builder" => Self::Builder,
            "planner" => Self::Planner,
            _ => Self::App,
        }
    }

    /// Who the bell names as the body's writer. `None` for the app's own text.
    fn speaker(self) -> Option<&'static str> {
        match self {
            Self::App => None,
            Self::Builder => Some("The builder"),
            Self::Planner => Some("The planner"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "factory_request_kind", rename_all = "lowercase")]
pub enum RequestKind {
    Question,
    Escalation,
    /// A run gate: the user approves the run's plan before it goes on.
    Gate,
}

/// One of a request's answer buttons.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestOption {
    pub label: String,
    #[serde(default)]
    pub recommended: bool,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryRequest {
    pub id: Uuid,
    pub run_id: Uuid,
    /// The ticket it holds up; `None` when it holds up the whole run.
    pub ticket_id: Option<Uuid>,
    pub step_id: Option<Uuid>,
    pub kind: RequestKind,
    /// `open`, `answered` or `cancelled`.
    pub status: String,
    /// Written by the app.
    pub title: String,
    /// The builder's words when `body_source` is `builder` (a question, or a
    /// blocked report's summary), the planner's when it is `planner` (its
    /// question, or the criteria at a gate), and the app's when it is `app`.
    pub body: Option<String>,
    pub body_source: String,
    /// What the request is for ([`RequestPurpose`]).
    pub purpose: String,
    /// A reviewer's words beside the app's body: the criteria checker's on a
    /// gate it opened, the PR reviewer's on an unresolved review. Shown
    /// labelled as the reviewer's own ([`RequestPurpose::notes_speaker`]).
    pub checker_notes: Option<String>,
    pub options: Json<Vec<RequestOption>>,
    pub answer: Option<String>,
    pub choice: Option<String>,
    pub answered_by: Option<String>,
    pub answered_via: Option<String>,
    pub created_at: Timestamp,
    pub answered_at: Option<Timestamp>,
    /// The repo of the ticket it is about (the run's first repo when it is
    /// about the whole run) and what the run builds, for display.
    pub repo_owner: String,
    pub repo_name: String,
    pub source_number: Option<i32>,
    pub source_title: String,
    /// The number of the ticket it is about, on a run that was broken down.
    pub ticket_number: Option<i32>,
    /// How many tickets of the run count.
    pub run_tickets: i64,
    /// How many repos those are in.
    pub run_repos: i64,
    /// How many unfinished tickets wait on the answer: the one it is about and
    /// those that build on it, or all of the run's.
    pub holds_up: i64,
}

/// Said with a request that can end one ticket of several, since its options
/// speak of the run.
pub const ENDS_ONE_TICKET: &str = "Ending it here ends only this ticket. The run's other tickets carry on, unless they build on it.";

impl FactoryRequest {
    /// What the request is about, as titles name it.
    pub fn label(&self) -> String {
        let (owner, repo) = (&self.repo_owner, &self.repo_name);
        if self.ticket_id.is_some() {
            let label = ticket_label(owner, repo, self.source_number, self.run_id);
            return numbered_label(label, self.ticket_number.filter(|_| self.run_tickets > 1));
        }
        let repos = usize::try_from(self.run_repos).unwrap_or(1);
        plan_label(owner, repo, self.source_number, self.run_id, repos)
    }

    /// [`ENDS_ONE_TICKET`], on a request about one ticket of several that offers
    /// to end the run.
    pub fn ending_note(&self) -> Option<&'static str> {
        let ends = self
            .options
            .iter()
            .any(|o| [FAIL_OPTION, STOP_RUN_OPTION, LEAVE_PR_OPTION].contains(&o.label.as_str()));
        (ends && self.ticket_id.is_some() && self.run_tickets > 1).then_some(ENDS_ONE_TICKET)
    }

    fn body_source(&self) -> BodySource {
        BodySource::parse(&self.body_source)
    }

    fn purpose(&self) -> Option<RequestPurpose> {
        RequestPurpose::parse(&self.purpose)
    }
}

macro_rules! select_request {
    ($rest:literal) => {
        concat!(
            "SELECT q.*, r.owner AS repo_owner, r.repo AS repo_name,
                    f.source_number, f.source_title, t.number AS ticket_number,
                    (SELECT count(DISTINCT a.repo_id) FROM factory_tickets a
                     WHERE a.run_id = f.id AND a.replaced_at IS NULL) AS run_repos,
                    (SELECT count(*) FROM factory_tickets a
                     WHERE a.run_id = f.id AND a.replaced_at IS NULL) AS run_tickets,
                    -- At gate B the tickets are still only proposed.
                    CASE WHEN q.purpose = 'gate_b' AND f.breakdown IS NOT NULL
                    THEN jsonb_array_length(f.breakdown->'tickets')::bigint ELSE
                    (WITH RECURSIVE held(id, number, status) AS (
                         SELECT a.id, a.number, a.status FROM factory_tickets a
                         WHERE a.run_id = f.id AND a.replaced_at IS NULL
                           AND (q.ticket_id IS NULL OR a.id = q.ticket_id)
                         UNION
                         SELECT a.id, a.number, a.status
                         FROM factory_tickets a JOIN held h ON h.number = ANY(a.depends_on)
                         WHERE a.run_id = f.id AND a.replaced_at IS NULL)
                     SELECT count(*) FROM held WHERE status NOT IN
                         ('merged', 'closed', 'handed_off', 'failed', 'cancelled'))
                    END AS holds_up
             FROM factory_requests q
             JOIN factory_runs f ON f.id = q.run_id
             LEFT JOIN factory_tickets t ON t.id = q.ticket_id
             JOIN repos r ON r.id = COALESCE(t.repo_id, f.repo_id) ",
            $rest
        )
    };
}

/// The dedupe key of a request's bell item.
pub fn request_dedupe_key(id: Uuid) -> String {
    format!("factory-request:{id}")
}

/// The ticket a run builds, as titles name it: `owner/repo#7` for an issue,
/// and the run's short id for a description, which has no number. Never the
/// description's title, since a bell or request title carries the app's
/// words only.
pub fn ticket_label(owner: &str, repo: &str, number: Option<i32>, run_id: Uuid) -> String {
    match number {
        Some(number) => format!("{owner}/{repo}#{number}"),
        None => {
            let id = run_id.simple().to_string();
            format!("{owner}/{repo} description {}", &id[..8])
        }
    }
}

/// A ticket's label with its number, when its run was split into several.
pub fn numbered_label(label: String, number: Option<i32>) -> String {
    match number {
        Some(number) => format!("{label} (ticket {number})"),
        None => label,
    }
}

/// A whole run as a title about its plan names it: its first repo, and for a
/// run in several `repos`, how many more.
pub fn plan_label(
    owner: &str,
    repo: &str,
    number: Option<i32>,
    run_id: Uuid,
    repos: usize,
) -> String {
    let label = ticket_label(owner, repo, number, run_id);
    match repos.saturating_sub(1) {
        0 => label,
        1 => format!("{label} (and 1 more repo)"),
        more => format!("{label} (and {more} more repos)"),
    }
}

pub fn escalation_options() -> Vec<RequestOption> {
    vec![
        RequestOption {
            label: CONTINUE_OPTION.into(),
            recommended: true,
        },
        RequestOption {
            label: FAIL_OPTION.into(),
            recommended: false,
        },
    ]
}

/// Checks the options a builder offered with its question. Labels show on
/// buttons and come back in the resume message, so they are one short line,
/// and never one of the app's own labels.
pub fn check_options(options: &[RequestOption]) -> Result<(), String> {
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
        if label.chars().any(char::is_control) {
            return Err("an option's label must be one line, without control characters".into());
        }
        if options[..i].iter().any(|o| o.label.trim() == label) {
            return Err("option labels must differ".into());
        }
        if RESERVED_OPTIONS
            .iter()
            .any(|reserved| reserved.eq_ignore_ascii_case(label))
        {
            return Err(format!(
                "\"{label}\" is one of the factory's own options; label yours differently"
            ));
        }
    }
    Ok(())
}

pub async fn get_request(db: &PgPool, id: Uuid) -> sqlx::Result<Option<FactoryRequest>> {
    sqlx::query_as(select_request!("WHERE q.id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
}

/// Open requests in the order to answer them: the one holding up the most
/// tickets first, and the oldest first among equals.
pub async fn open_requests(db: &PgPool) -> sqlx::Result<Vec<FactoryRequest>> {
    sqlx::query_as(select_request!(
        "WHERE q.status = 'open' ORDER BY holds_up DESC, q.created_at, q.id"
    ))
    .fetch_all(db)
    .await
}

/// Every request a run made, answered and cancelled ones included, oldest
/// first.
pub async fn run_requests(db: &PgPool, run_id: Uuid) -> sqlx::Result<Vec<FactoryRequest>> {
    sqlx::query_as(select_request!(
        "WHERE q.run_id = $1 ORDER BY q.created_at, q.id"
    ))
    .bind(run_id)
    .fetch_all(db)
    .await
}

/// The open request holding up a step, if any.
pub async fn open_request_for_step(
    db: &PgPool,
    step_id: Uuid,
) -> sqlx::Result<Option<FactoryRequest>> {
    sqlx::query_as(select_request!(
        "WHERE q.step_id = $1 AND q.status = 'open'"
    ))
    .bind(step_id)
    .fetch_optional(db)
    .await
}

pub struct NewRequest<'a> {
    pub run_id: Uuid,
    pub step_id: Uuid,
    pub kind: RequestKind,
    pub title: &'a str,
    pub body: &'a str,
    pub body_source: BodySource,
    pub purpose: RequestPurpose,
    pub options: &'a [RequestOption],
}

/// Files a request against a live step. The caller holds the run and step
/// locks. `None` when the step already has an open request.
pub async fn insert_request(
    conn: &mut PgConnection,
    input: &NewRequest<'_>,
) -> sqlx::Result<Option<Uuid>> {
    let source = input.body_source.as_str();
    sqlx::query_scalar(
        "INSERT INTO factory_requests
            (run_id, ticket_id, step_id, kind, title, body, body_source, options, purpose)
         SELECT $1, s.ticket_id, s.id, $3, $4, $5, $6, $7, $8
         FROM factory_steps s WHERE s.id = $2 AND s.status IN ('running', 'waiting')
         ON CONFLICT (step_id) WHERE status = 'open' DO NOTHING
         RETURNING id",
    )
    .bind(input.run_id)
    .bind(input.step_id)
    .bind(input.kind)
    .bind(input.title)
    .bind(input.body)
    .bind(source)
    .bind(Json(input.options))
    .bind(input.purpose.as_str())
    .fetch_optional(conn)
    .await
}

/// A request held between steps, when nothing it is about has a live step: a
/// run gate, or the escalation for a ticket too vague to refine.
pub struct NewRunRequest<'a> {
    pub run_id: Uuid,
    /// The ticket it is about; `None` when it is about the whole run.
    pub ticket_id: Option<Uuid>,
    /// The finished step it is about, for the record.
    pub step_id: Option<Uuid>,
    pub kind: RequestKind,
    pub title: &'a str,
    pub body: &'a str,
    pub body_source: BodySource,
    pub purpose: RequestPurpose,
    /// A reviewer's words, either the criteria checker's or the PR reviewer's.
    pub checker_notes: Option<&'a str>,
    pub options: &'a [RequestOption],
}

/// Files a request on a building or shipping run, or on one of its tickets,
/// that has no live step. The caller holds the run lock. `None` when that
/// ticket, or the run as a whole, already has an open request.
pub async fn insert_run_request(
    conn: &mut PgConnection,
    input: &NewRunRequest<'_>,
) -> sqlx::Result<Option<Uuid>> {
    // The step is only recorded, so a finished one doesn't trip the one open
    // request per step index; the guard below holds one per ticket instead,
    // and none beside one about the whole run. The indexes on open requests
    // filed with no step, one per ticket and one per run, back that guard up,
    // so a second one of those is skipped rather than failing.
    sqlx::query_scalar(
        "INSERT INTO factory_requests
            (run_id, step_id, kind, title, body, body_source, options, purpose, checker_notes,
             ticket_id)
         SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10
         WHERE EXISTS (SELECT 1 FROM factory_runs
                       WHERE id = $1 AND status IN ('building', 'pr_open'))
           AND ($10::uuid IS NULL
                OR EXISTS (SELECT 1 FROM factory_tickets
                           WHERE id = $10 AND run_id = $1
                             AND status IN ('build_queued', 'build', 'pr_review', 'pr_open')))
           AND NOT EXISTS (SELECT 1 FROM factory_requests
                           WHERE run_id = $1 AND status = 'open'
                             AND (ticket_id IS NULL OR $10::uuid IS NULL OR ticket_id = $10))
           AND NOT EXISTS (SELECT 1 FROM factory_steps
                           WHERE run_id = $1 AND status IN ('running', 'waiting')
                             AND (ticket_id IS NULL OR $10::uuid IS NULL OR ticket_id = $10))
         ON CONFLICT DO NOTHING
         RETURNING id",
    )
    .bind(input.run_id)
    .bind(input.step_id)
    .bind(input.kind)
    .bind(input.title)
    .bind(input.body)
    .bind(input.body_source.as_str())
    .bind(Json(input.options))
    .bind(input.purpose.as_str())
    .bind(input.checker_notes)
    .bind(input.ticket_id)
    .fetch_optional(conn)
    .await
}

/// Cancels a run's open requests, its tickets' included, returning their ids
/// so the caller can clear their bell items once the transaction commits.
pub async fn cancel_run_requests(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "UPDATE factory_requests SET status = 'cancelled'
         WHERE run_id = $1 AND status = 'open' RETURNING id",
    )
    .bind(run_id)
    .fetch_all(conn)
    .await
}

/// [`cancel_run_requests`] for one ticket's.
pub async fn cancel_ticket_requests(
    conn: &mut PgConnection,
    ticket_id: Uuid,
) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "UPDATE factory_requests SET status = 'cancelled'
         WHERE ticket_id = $1 AND status = 'open' RETURNING id",
    )
    .bind(ticket_id)
    .fetch_all(conn)
    .await
}

/// Records the user's answer on an open request. False when it was already
/// answered or cancelled. Refused while the run is paused, so an answer
/// can't start work the user asked to hold. Callers hold the run lock, which
/// pausing takes too.
pub(super) async fn record_answer(
    conn: &mut PgConnection,
    id: Uuid,
    answer: Option<&str>,
    choice: Option<&str>,
    via: AnswerVia,
) -> Result<bool, AnswerError> {
    let paused: Option<bool> = sqlx::query_scalar(
        "SELECT f.paused_at IS NOT NULL FROM factory_requests q
         JOIN factory_runs f ON f.id = q.run_id WHERE q.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    if paused == Some(true) {
        return Err(AnswerError::Paused);
    }
    let rows = sqlx::query(
        "UPDATE factory_requests
         SET status = 'answered', answer = $2, choice = $3,
             answered_by = 'user', answered_via = $4, answered_at = now()
         WHERE id = $1 AND status = 'open'",
    )
    .bind(id)
    .bind(answer)
    .bind(choice)
    .bind(via.as_str())
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// The bell item's body: a session's words labelled as theirs.
fn bell_body(request: &FactoryRequest) -> Option<String> {
    let body = request.body.as_deref()?;
    let mut text = match request.body_source().speaker() {
        None => body.to_string(),
        Some(speaker) if request.kind == RequestKind::Question => {
            format!("{speaker} asks: {body}")
        }
        Some(speaker) if request.kind == RequestKind::Gate => {
            format!("{speaker} wrote: {body}")
        }
        Some(speaker) => format!("{speaker} says: {body}"),
    };
    if let Some(notes) = request.checker_notes.as_deref() {
        let speaker = request
            .purpose()
            .and_then(RequestPurpose::notes_speaker)
            .unwrap_or("The reviewer");
        text.push_str(&format!("\n\n{speaker} says: {notes}"));
    }
    if let Some(note) = request.ending_note() {
        text.push_str(&format!("\n\n{note}"));
    }
    Some(text)
}

async fn raise_request_bell(db: &PgPool, request: &FactoryRequest) -> sqlx::Result<()> {
    raise_attention(
        db,
        RaiseAttention {
            body: bell_body(request),
            nav_target: Some(AttentionNavTarget::Factory {
                run_id: request.run_id.to_string(),
            }),
            dedupe_key: Some(request_dedupe_key(request.id)),
            ..RaiseAttention::new(
                AttentionCategory::Build,
                RaisableKind::Action,
                request.title.clone(),
            )
        },
    )
    .await?;
    Ok(())
}

/// Raises the bell for a request just filed. A run that ended in between has
/// already closed the request and may have cleared its bell before this
/// raised it, so the request is read again afterwards and the bell taken
/// down if it is no longer open. Logged rather than returned: the request is
/// stored and shows on the Factory page either way.
pub async fn ring_for(db: &PgPool, request_id: Uuid) {
    let rung = async {
        let Some(request) = get_request(db, request_id).await? else {
            return Ok(());
        };
        if request.status != "open" {
            return Ok(());
        }
        raise_request_bell(db, &request).await?;
        let still_open = get_request(db, request_id)
            .await?
            .is_some_and(|r| r.status == "open");
        if !still_open {
            resolve_raised_attention(db, &request_dedupe_key(request_id), AttentionSource::System)
                .await?;
        }
        Ok::<_, sqlx::Error>(())
    };
    if let Err(e) = rung.await {
        tracing::warn!("[factory] couldn't raise the bell for request {request_id}: {e}");
    }
}

#[derive(Debug)]
pub enum AnswerError {
    NotFound,
    /// Already answered or cancelled.
    Closed,
    /// The run is paused; resuming it lets the answer through.
    Paused,
    /// The answer has to pick one of these option labels.
    NeedsChoice(Vec<String>),
    Invalid(String),
    Db(sqlx::Error),
}

impl From<sqlx::Error> for AnswerError {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e)
    }
}

/// What answering did.
#[derive(Debug, PartialEq, Eq)]
pub enum Answered {
    /// The session was given the answer. False when it couldn't be reached;
    /// the step runs again anyway and the time limit covers it.
    Resumed { delivered: bool },
    /// The criteria checker runs again after failing twice.
    Restarted,
    /// The user approved the run's criteria at a gate; the build starts.
    Approved,
    /// The user failed the run, or the ticket the request was about.
    Failed,
    /// The PR goes to its ship stream.
    Shipped,
    /// The run ended as the user chose, without failing.
    Ended,
    /// The user chose to keep waiting on a stalled ship stream.
    KeptWaiting,
    /// The run ended and its ticket was queued again as a new run.
    Requeued { run_id: Uuid },
    /// The run ended as closed, but the queue refused the ticket, for this
    /// reason in the app's words.
    RequeueRefused { reason: String },
    /// The PR goes back to the PR reviewer.
    ReviewingAgain,
    /// The user took the PR over; the run ended as handed off.
    HandedOff,
    /// The user started a fed ticket; it builds when there is room.
    Started,
}

impl Answered {
    /// What answering did, as the answer route and the assistant's tool
    /// report it.
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::Resumed { delivered } => json!({ "ok": true, "delivered": delivered }),
            Self::Approved => json!({ "ok": true, "approved": true }),
            Self::Restarted => json!({ "ok": true, "restarted": true }),
            Self::ReviewingAgain => json!({ "ok": true, "reviewingAgain": true }),
            Self::Failed => json!({ "ok": true, "failed": true }),
            Self::Shipped => json!({ "ok": true, "shipped": true }),
            Self::Ended => json!({ "ok": true, "ended": true }),
            Self::KeptWaiting => json!({ "ok": true, "keptWaiting": true }),
            Self::Requeued { run_id } => json!({ "ok": true, "requeuedRunId": run_id }),
            Self::RequeueRefused { reason } => {
                json!({ "ok": true, "ended": true, "requeueRefused": reason })
            }
            Self::HandedOff => json!({ "ok": true, "ended": true, "handedOff": true }),
            Self::Started => json!({ "ok": true, "started": true }),
        }
    }
}

/// The refusal for an answer to a paused run.
pub const PAUSED_REFUSAL: &str = "This run is paused. Resume it to answer, or cancel the run.";

/// Where the user gave an answer, recorded on the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerVia {
    FactoryPage,
    /// Through the chat assistant's `factory_answer`, after the user
    /// confirmed it.
    Chat,
}

impl AnswerVia {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FactoryPage => "factory-page",
            Self::Chat => "chat",
        }
    }
}

/// The user's answer to a request: an option label, free text, or both.
pub struct Answer {
    pub choice: Option<String>,
    pub text: Option<String>,
    pub via: AnswerVia,
    /// A security key's signature, which only approving a PR takes.
    pub signature: Option<UncheckedApproval>,
}

/// The database pool for an answer handler, as an answer error.
pub(super) fn answer_pool(state: &AppState) -> Result<&PgPool, AnswerError> {
    state
        .db
        .pool()
        .map_err(|e| AnswerError::Invalid(e.to_string()))
}

/// The refusal for an answer that picked no option where one is needed.
pub(super) fn choose_one_of(request: &FactoryRequest) -> AnswerError {
    AnswerError::NeedsChoice(request.options.0.iter().map(|o| o.label.clone()).collect())
}

/// [`AnswerError::NeedsChoice`] as the page shows it. The labels go to the
/// assistant fenced instead, since a session can write them.
pub fn choose_one_of_text(labels: &[String]) -> String {
    let quoted: Vec<String> = labels.iter().map(|l| format!("\"{l}\"")).collect();
    format!("choose {}", quoted.join(" or "))
}

/// Records the user's answer and unblocks what the request held up.
pub async fn answer_request(
    state: &AppState,
    id: Uuid,
    answer: Answer,
) -> Result<Answered, AnswerError> {
    let db = state
        .db
        .pool()
        .map_err(|e| AnswerError::Invalid(e.to_string()))?;
    let request = get_request(db, id).await?.ok_or(AnswerError::NotFound)?;
    if request.status != "open" {
        return Err(AnswerError::Closed);
    }
    let text = answer
        .text
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if text.is_some_and(|t| t.chars().count() > MAX_ANSWER_CHARS) {
        return Err(AnswerError::Invalid(format!(
            "an answer is at most {MAX_ANSWER_CHARS} characters"
        )));
    }
    let choice = answer.choice.as_deref();
    if let Some(choice) = choice
        && !request.options.0.iter().any(|o| o.label == choice)
    {
        return Err(AnswerError::Invalid(format!(
            "\"{choice}\" isn't one of this request's options"
        )));
    }
    // Requests held between steps start the next step rather than resuming
    // a live one. Routed on what the app filed them as, never on the label
    // picked, which a session could otherwise have written.
    let escalation = request.kind == RequestKind::Escalation;
    match request.purpose() {
        Some(RequestPurpose::Gate) if request.kind == RequestKind::Gate => {
            return answer_gate(state, &request, choice, text, answer.via).await;
        }
        Some(RequestPurpose::GateB) if request.kind == RequestKind::Gate => {
            return answer_gate_b(state, &request, choice, text, answer.via).await;
        }
        Some(RequestPurpose::GateC) if request.kind == RequestKind::Gate => {
            return super::integration::answer_gate_c(state, &request, choice, text, answer.via)
                .await;
        }
        Some(RequestPurpose::VagueRefine) if escalation => {
            return answer_vague(state, &request, choice, text, answer.via).await;
        }
        Some(RequestPurpose::ReviewFailed)
            if escalation && request.body_source() == BodySource::App =>
        {
            return answer_review_failed(state, &request, choice, text, answer.via).await;
        }
        Some(RequestPurpose::ApprovePr)
            if request.kind == RequestKind::Gate && request.body_source() == BodySource::App =>
        {
            return super::app_identity::approve::answer_approval(
                state,
                &request,
                choice,
                text,
                answer.via,
                answer.signature,
            )
            .await;
        }
        Some(
            RequestPurpose::AppPrUnpublished
            | RequestPurpose::AppChecksFailed
            | RequestPurpose::AppHeadMoved
            | RequestPurpose::AppMergeRefused
            | RequestPurpose::AppMergeBlocked,
        ) if escalation && request.body_source() == BodySource::App => {
            return super::app_identity::approve::answer_app_pr(
                state, &request, choice, text, answer.via,
            )
            .await;
        }
        Some(RequestPurpose::PrReviewUnresolved | RequestPurpose::PrReviewFailed)
            if escalation && request.body_source() == BodySource::App =>
        {
            return answer_pr_review(state, &request, choice, text, answer.via).await;
        }
        Some(
            RequestPurpose::ShipStalled
            | RequestPurpose::PrClosed
            | RequestPurpose::StreamDropped
            | RequestPurpose::PrHeadChanged,
        ) if escalation && request.body_source() == BodySource::App => {
            return answer_ship(state, &request, choice, text, answer.via).await;
        }
        Some(RequestPurpose::FedConfirm)
            if request.kind == RequestKind::Gate && request.body_source() == BodySource::App =>
        {
            return answer_fed(state, &request, choice, text, answer.via).await;
        }
        _ => {}
    }
    let question = request.kind == RequestKind::Question;
    if question && choice.is_none() && text.is_none() {
        return Err(AnswerError::Invalid(
            "pick an option or write an answer".into(),
        ));
    }
    if !question && choice.is_none() {
        return Err(choose_one_of(&request));
    }

    let mut tx = db.begin().await?;
    lock_run(&mut tx, request.run_id).await?;
    let step_status = match request.step_id {
        Some(step_id) => lock_step(&mut tx, step_id).await?,
        None => None,
    };
    if !record_answer(&mut tx, id, text, choice, answer.via).await? {
        return Err(AnswerError::Closed);
    }

    if !question && choice == Some(FAIL_OPTION) {
        let mut bells = fail_for_request(&mut tx, &request, FAILED_BY_USER)
            .await?
            .unwrap_or_default();
        tx.commit().await?;
        bells.push(id);
        clear_request_bells(db, &bells).await;
        stop_after_failing(state, &request).await?;
        tick_soon(state);
        return Ok(Answered::Failed);
    }

    // What the user writes back to a blocked planner can change what they
    // accepted, so the planner may rewrite the criteria.
    if text.is_some() && request.purpose() == Some(RequestPurpose::Blocked) {
        sqlx::query(
            "UPDATE factory_runs SET criteria_accepted = false
             WHERE id = $1 AND stage = 'refine'",
        )
        .bind(request.run_id)
        .execute(&mut *tx)
        .await?;
    }

    // A session that asked and kept working is still running: it gets the
    // answer without a resume, and its turn count starts again.
    let live = match (request.step_id, step_status) {
        (Some(step_id), Some(StepStatus::Running)) => {
            reset_unreported_turns(&mut tx, step_id).await?;
            true
        }
        (Some(step_id), Some(StepStatus::Waiting)) => resume_step(&mut tx, step_id, true).await?,
        _ => false,
    };
    tx.commit().await?;
    clear_request_bells(db, &[id]).await;

    let step = match request.step_id {
        Some(step_id) if live => get_step(db, step_id).await?,
        _ => None,
    };
    let delivered = match step
        .as_ref()
        .and_then(|s| Some((s.workspace_id?, StepKind::parse(&s.kind)?)))
    {
        Some((workspace_id, work)) => {
            let message = resume_message(question, work, choice, text);
            let delivered = send_step_message(state, request.run_id, workspace_id, &message).await;
            let detail = if delivered {
                "delivered"
            } else {
                "not delivered"
            };
            let recorded = insert_event(
                db,
                request.run_id,
                request.ticket_id,
                "answer_sent",
                Some(detail),
            );
            if let Err(e) = recorded.await {
                tracing::warn!("[factory] couldn't record the answer's delivery: {e}");
            }
            delivered
        }
        None => false,
    };
    Ok(Answered::Resumed { delivered })
}

/// Fails what a request holds up: its ticket, or the whole run for one about
/// the plan. Under the caller's run lock. Returns the requests it cancelled, or
/// `None` when it had already moved on.
pub(super) async fn fail_for_request(
    conn: &mut PgConnection,
    request: &FactoryRequest,
    error: &str,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    match request.ticket_id {
        Some(ticket) => fail_ticket_in(conn, ticket, error).await,
        None => fail_run_in(conn, request.run_id, error).await,
    }
}

/// Stops the sessions of what [`fail_for_request`] failed, as Cancel does, so
/// they don't carry on.
pub(super) async fn stop_after_failing(
    state: &AppState,
    request: &FactoryRequest,
) -> sqlx::Result<()> {
    let db = super::review_run::pool(state)?;
    if let Some(run) = get_run_for(db, request.run_id, request.ticket_id).await? {
        stop_sessions_of(state, &run).await;
    }
    Ok(())
}

/// Locks a request's run and reads it from the request's ticket.
pub(super) async fn lock_run_of(
    conn: &mut PgConnection,
    request: &FactoryRequest,
) -> Result<FactoryRun, AnswerError> {
    lock_and_get_run_for(conn, request.run_id, request.ticket_id)
        .await?
        .ok_or(AnswerError::NotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ticket_label_names_an_issue_or_a_description_by_its_short_id() {
        let id: Uuid = "1a2b3c4d-0000-4000-8000-000000000000".parse().unwrap();
        assert_eq!(ticket_label("acme", "widget", Some(7), id), "acme/widget#7");
        assert_eq!(
            ticket_label("acme", "widget", None, id),
            "acme/widget description 1a2b3c4d"
        );
    }

    fn option(label: &str, recommended: bool) -> RequestOption {
        RequestOption {
            label: label.into(),
            recommended,
        }
    }

    #[test]
    fn options_are_few_distinct_one_line_and_at_most_one_recommended() {
        assert!(check_options(&[]).is_ok());
        assert!(check_options(&[option("A", true), option("B", false)]).is_ok());
        assert!(check_options(&[option("A", true), option("B", true)]).is_err());
        assert!(check_options(&[option("A", false), option("A", false)]).is_err());
        assert!(check_options(&[option(" ", false)]).is_err());
        assert!(check_options(&[option("Keep\nit", false)]).is_err());
        assert!(check_options(&[option("Keep\u{7}it", false)]).is_err());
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
