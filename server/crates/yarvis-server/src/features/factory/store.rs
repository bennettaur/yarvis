//! The factory's rows: runs and their events. A run's status changes here
//! together with its live step's (`steps.rs`), in one transaction.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{PgConnection, PgExecutor, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::breakdown::Breakdown;
use super::criteria_review::{CriteriaReview, reviews_for_runs};
use super::pr_review::{PrReview, pr_reviews_for_runs};
use super::requests::{
    cancel_run_requests, cancel_ticket_requests, numbered_label, plan_label, request_dedupe_key,
    ticket_label,
};
use super::steps::{
    FactoryStep, RefineVerdict, StepKind, StepStatus, end_run_steps, end_ticket_step, lock_run,
    start_step, steps_for_runs,
};
use crate::factory_lines::{
    CriteriaReviewMode, FactoryLine, GateMode, InFlight, InFlightMode, MAX_FACTORY_IN_FLIGHT,
    MAX_LINE_IN_FLIGHT, WARN_MAX_IN_FLIGHT,
};
use crate::features::attention::raise::resolve_raised_attention;
use crate::features::attention::service::AttentionSource;

pub const SOURCE_GITHUB_ISSUE: &str = "github_issue";
/// A ticket written in Yarvis, with no tracker issue behind it.
pub const SOURCE_DESCRIPTION: &str = "description";

/// A run, with its repo's name for display.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryRun {
    pub id: Uuid,
    /// Where the source ticket lives and the planner reads. The PR goes to
    /// the ticket's repo ([`FactoryTicket::repo_id`]).
    pub repo_id: Uuid,
    pub repo_owner: String,
    pub repo_name: String,
    /// `github_issue` or `description` ([`SOURCE_GITHUB_ISSUE`],
    /// [`SOURCE_DESCRIPTION`]).
    pub source_kind: String,
    /// The issue's number; `None` for a description.
    pub source_number: Option<i32>,
    pub source_title: String,
    /// Left out of the API: the list doesn't show it, and it can be long.
    #[serde(skip)]
    pub source_body: String,
    /// The issue's URL; `None` for a description.
    pub source_url: Option<String>,
    /// Where a description came from, when its writer said; one source has
    /// at most one live run.
    pub source_key: Option<String>,
    /// The line it was queued on. `None` only for runs queued before lines.
    pub line_id: Option<String>,
    /// The line as it was when the run was queued, which the build follows.
    /// Read with [`FactoryRun::line`].
    #[serde(skip)]
    pub line_config: Option<serde_json::Value>,
    /// The snapshot's name, so a run still shows its line after the line is
    /// renamed or deleted.
    pub line_name: Option<String>,
    /// `pr_open` means shipping: the PR passed review and its ship stream
    /// carries it. A run moves forward only: `queued` to `building` (in
    /// flight; `stage` says where), then `pr_open`, then `merged`, `closed`
    /// (the PR closed unmerged and the user accepted it) or `handed_off` (the
    /// user took the PR over). `failed` and `cancelled` can come from
    /// `queued`, `building` or `pr_open`. Past gate A it follows its tickets'
    /// ([`FactoryTicket::status`]): in progress while any is. Once all have
    /// ended the run has too, unless several merged: then the final check and
    /// gate C come first. They change in one transaction.
    pub status: String,
    /// Where a building run is: `refine`, `criteria_review`, `gate_a`,
    /// `breakdown`, `breakdown_review`, `gate_b`, `build_queued`, `build` or
    /// `pr_review`, `integration` or `gate_c` ([`Stage`]). Null outside
    /// `building`. `build_queued` to `pr_review` are its ticket's status; the
    /// run stores the rest.
    #[sqlx(rename = "current_stage")]
    pub stage: Option<String>,
    /// Where the planner reads the repo. It makes no PRs.
    pub planning_workspace_id: Option<Uuid>,
    /// How complete refine judged the ticket ([`RefineVerdict`]).
    ///
    /// [`RefineVerdict`]: super::steps::RefineVerdict
    pub refine_verdict: Option<String>,
    /// The planner's notes beside its criteria.
    pub refine_notes: Option<String>,
    /// Refine said the ticket is too big for one PR.
    pub too_big: bool,
    /// The shaping run whose accepted plan this builds.
    pub shaping_run_id: Option<Uuid>,
    /// The criteria are the ones the user accepted with that plan, so refine
    /// keeps them and gate A doesn't ask again.
    pub criteria_accepted: bool,
    /// Who let the criteria through gate A ([`GatePassedBy`]); `None` until
    /// they passed it.
    pub gate_a_passed_by: Option<String>,
    /// The split into tickets the planner last proposed. Its tickets are made
    /// once it passes gate B.
    pub breakdown: Option<Json<Breakdown>>,
    /// Who let the breakdown through gate B, as `gate_a_passed_by`. `None` on a
    /// run that was never broken down.
    pub gate_b_passed_by: Option<String>,
    pub priority: i32,
    pub position: f64,
    /// One of the run's tickets: the one the row was read for
    /// ([`get_ticket_run`]), or the run's first ([`get_run`]). Its fields sit
    /// beside the run's in the API, which is all a client needs for a run
    /// with one ticket.
    #[sqlx(flatten)]
    #[serde(flatten)]
    pub ticket: FactoryTicket,
    /// When the user paused the run. While set, the engine starts nothing new
    /// for it ([`set_paused`]).
    pub paused_at: Option<Timestamp>,
    /// `user`, or `feeder` for a ticket the line's feeder queued.
    pub queued_by: String,
    /// A fed ticket waiting for the user to start it. The engine passes it
    /// over until they do.
    pub awaiting_confirm: bool,
    /// Who opened the issue, and when it was opened and last edited, as the
    /// feeder read them. Unset on a run the user queued.
    pub source_author: Option<String>,
    pub source_opened_at: Option<Timestamp>,
    pub source_edited_at: Option<Timestamp>,
    /// How far the planner has read the user's notes (`notes.rs`).
    #[serde(skip)]
    pub notes_read_through: Option<Timestamp>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    /// When the run or any of its tickets last changed.
    #[sqlx(rename = "last_updated_at")]
    pub updated_at: Timestamp,
    /// Every ticket of the run, first to last, the replaced ones included.
    pub tickets: Json<Vec<TicketSummary>>,
    /// The purpose of the run's open request, if it has one, so the list can
    /// say what the run waits on. Filled by [`list_runs`]; `None` elsewhere.
    #[sqlx(skip)]
    pub open_request_purpose: Option<String>,
    /// The criteria checker's attempts, oldest first. Filled by
    /// [`list_runs`]; empty elsewhere.
    #[sqlx(skip)]
    pub criteria_reviews: Vec<CriteriaReview>,
    /// The PR reviewer's attempts, oldest first. Filled by [`list_runs`];
    /// empty elsewhere.
    #[sqlx(skip)]
    pub pr_reviews: Vec<PrReview>,
    /// Filled by [`list_runs`]; empty elsewhere.
    #[sqlx(skip)]
    pub steps: Vec<FactoryStep>,
}

/// One pull request's worth of a run's work: its build, its PR's review and
/// its shipping.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryTicket {
    #[sqlx(rename = "ticket_id")]
    #[serde(skip)]
    pub id: Uuid,
    /// The ticket's place in its run, from 0.
    #[sqlx(rename = "ticket_position")]
    #[serde(skip)]
    pub position: i32,
    /// The repo the PR goes to.
    #[sqlx(rename = "ticket_repo_id")]
    #[serde(skip)]
    pub repo_id: Uuid,
    #[sqlx(rename = "ticket_repo_owner")]
    #[serde(skip)]
    pub repo_owner: String,
    #[sqlx(rename = "ticket_repo_name")]
    #[serde(skip)]
    pub repo_name: String,
    /// What says whether the repo is in GitHub or Azure DevOps.
    #[sqlx(rename = "ticket_repo_clone_url")]
    #[serde(skip)]
    pub repo_clone_url: String,
    /// The ticket's number in the run's breakdown, from 1. `None` when the run
    /// wasn't broken down. A ticket built again keeps its number.
    #[sqlx(rename = "ticket_number")]
    #[serde(skip)]
    pub number: Option<i32>,
    /// What the planner called the ticket and what it covers, its words.
    #[sqlx(rename = "ticket_title")]
    #[serde(skip)]
    pub title: Option<String>,
    #[sqlx(rename = "ticket_scope")]
    #[serde(skip)]
    pub scope: Option<String>,
    /// `waiting` until the run's plan is approved, then `build_queued`, `build`,
    /// `pr_review` and `pr_open`, and last how it ended, in the run's words.
    #[sqlx(rename = "ticket_status")]
    #[serde(skip)]
    pub status: String,
    /// What this ticket's PR has to do: the criteria refine wrote, or the
    /// ones the user accepted for this repo with a plan.
    pub criteria: Option<Json<Vec<String>>>,
    /// The build's workspace.
    pub workspace_id: Option<Uuid>,
    pub pr_number: Option<i32>,
    pub pr_url: Option<String>,
    /// The ship stream carrying the PR once review passed. `None` before
    /// the hand-off, and after the stream was deleted.
    pub work_stream_id: Option<Uuid>,
    /// Whether the factory opened that stream, rather than taking over one
    /// already shipping the PR. Only a stream it opened is dropped when the
    /// run ends early.
    #[serde(skip)]
    pub work_stream_owned: bool,
    /// The ship stream's stage as the factory last saw it. Set at the
    /// hand-off, so a ticket with this and no stream lost its stream.
    pub ship_stage: Option<String>,
    #[serde(skip)]
    pub ship_stage_changed_at: Option<Timestamp>,
    /// The PR head the ticket ships: the one its last review read, or the one
    /// the user chose to ship after the PR changed.
    pub shipped_head_sha: Option<String>,
    #[serde(skip)]
    pub shipped_base_ref: Option<String>,
    #[serde(skip)]
    pub pr_checked_at: Option<Timestamp>,
    /// `user` or `app` ([`GithubIdentity`]), as the repo was when the build
    /// started. Null before then, which counts as `user`.
    ///
    /// [`GithubIdentity`]: super::app_identity::GithubIdentity
    pub github_identity: Option<String>,
    /// The branch the engine publishes to, on the app identity.
    pub pr_branch: Option<String>,
    /// The last commit the engine published there.
    pub published_head_sha: Option<String>,
    /// The approval the engine submitted for the user's tap, and the commit
    /// it approved. Only this approval lets the engine merge.
    pub approval_review_id: Option<i64>,
    pub approval_sha: Option<String>,
    /// When the engine took the PR out of draft. Only a check that finished
    /// after it counts toward the merge.
    pub pr_ready_at: Option<Timestamp>,
    /// `host`, `locked` or `container`, as resolved when the build started
    /// ([`super::isolation::snapshot_isolation`]). Null before then. Fix
    /// rounds and resumes read this and never resolve it again, so editing
    /// the line or the repo floor mid-run can't loosen a build.
    pub builder_isolation: Option<String>,
}

impl FactoryTicket {
    pub fn github_identity(&self) -> super::app_identity::GithubIdentity {
        super::app_identity::GithubIdentity::parse(self.github_identity.as_deref())
    }
}

/// A ticket as the run's `tickets` list shows it. Read as JSON, with the names
/// `select_run!` gives the fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TicketSummary {
    pub id: Uuid,
    pub repo_id: Uuid,
    pub repo_owner: String,
    pub repo_name: String,
    /// [`FactoryTicket::number`].
    #[serde(default)]
    pub number: Option<i32>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    /// Numbers of the tickets that have to merge before this one is built.
    #[serde(default)]
    pub depends_on: Vec<i32>,
    #[serde(default)]
    pub expected_paths: Vec<String>,
    /// [`FactoryTicket::status`].
    pub status: String,
    pub criteria: Vec<String>,
    pub workspace_id: Option<Uuid>,
    pub pr_number: Option<i32>,
    pub pr_url: Option<String>,
    /// The issue or work item it is filed as in its line's tracker.
    #[serde(default)]
    pub tracker_url: Option<String>,
    pub ship_stage: Option<String>,
    /// [`FactoryTicket::builder_isolation`].
    pub builder_isolation: Option<String>,
    /// `app` or `user`; null before the build starts.
    pub github_identity: Option<String>,
    /// [`FactoryTicket::shipped_head_sha`]: the commit the review passed.
    pub shipped_head_sha: Option<String>,
    /// Yarvis holds the user's approval of the bot's PR.
    pub approved: bool,
    /// The engine took the bot's PR out of draft, and merges it once CI passes.
    pub marked_ready: bool,
    /// Why the ticket failed, or why it couldn't be queued again.
    pub error: Option<String>,
    /// The user queued this repo's part again, so a later ticket stands in
    /// for this one and it no longer counts toward the run.
    pub replaced: bool,
}

impl TicketSummary {
    /// `owner/name`.
    pub fn repo(&self) -> String {
        format!("{}/{}", self.repo_owner, self.repo_name)
    }

    /// The ticket as the app names it among its run's: its repo, and its
    /// number when the run was broken down.
    pub fn name(&self) -> String {
        match self.number {
            Some(number) => format!("{} ticket {number}", self.repo()),
            None => self.repo(),
        }
    }

    /// Whether the two hold the same place in the run's plan, as a ticket and
    /// the one it replaced do.
    pub fn same_place(&self, other: &Self) -> bool {
        self.repo_id == other.repo_id && self.number == other.number
    }
}

/// Whether a ticket or run in `status` has ended.
pub fn has_ended(status: &str) -> bool {
    matches!(
        status,
        "merged" | "closed" | "handed_off" | "failed" | "cancelled"
    )
}

impl FactoryRun {
    /// The line snapshot, or `None` for a run queued before lines or one whose
    /// snapshot no longer parses.
    pub fn line(&self) -> Option<FactoryLine> {
        serde_json::from_value(self.line_config.clone()?).ok()
    }

    /// Why the run's line snapshot can't be used, when it has one this build
    /// can't read: written by a newer build, or with a value this build
    /// doesn't know. A stage that starts on such a run fails it, since
    /// [`Self::line`] would otherwise give the defaults, which can be less
    /// careful than what the line asked for.
    pub fn unreadable_line(&self) -> Option<String> {
        let config = self.line_config.clone()?;
        serde_json::from_value::<FactoryLine>(config)
            .err()
            .map(|e| format!("the run's line settings can't be read by this build: {e}"))
    }

    pub fn stage(&self) -> Option<Stage> {
        self.stage.as_deref().and_then(Stage::parse)
    }

    /// The criteria of the ticket this row was read for.
    pub fn criteria(&self) -> &[String] {
        self.ticket
            .criteria
            .as_ref()
            .map_or(&[], |c| c.0.as_slice())
    }

    /// The run's tickets that count toward it, in the plan's order. One built
    /// again keeps its repo's place, so the criteria numbers a running builder
    /// was told stay right.
    pub fn current_tickets(&self) -> impl Iterator<Item = &TicketSummary> {
        self.tickets.0.iter().filter(|t| !t.replaced)
    }

    /// Whether the run opens more than one PR.
    pub fn has_many_tickets(&self) -> bool {
        self.current_tickets().count() > 1
    }

    /// How many criteria the run has across its tickets.
    pub fn criteria_count(&self) -> usize {
        if self.has_many_tickets() {
            self.current_tickets().map(|t| t.criteria.len()).sum()
        } else {
            self.criteria().len()
        }
    }

    /// Names this ticket's build: its container, its quarantine folder and
    /// its private refs. A run's first ticket goes by the run's id and any
    /// other by its own. `ticket_of_build` and `build_key_sql!` read it back.
    pub fn build_key(&self) -> Uuid {
        if self.ticket.position == 0 {
            self.id
        } else {
            self.ticket.id
        }
    }

    pub fn gate_a_passed_by(&self) -> Option<GatePassedBy> {
        self.gate_a_passed_by
            .as_deref()
            .and_then(GatePassedBy::parse)
    }

    /// `None` as well for a run whose work wasn't split.
    pub fn gate_b_passed_by(&self) -> Option<GatePassedBy> {
        self.gate_b_passed_by
            .as_deref()
            .and_then(GatePassedBy::parse)
    }

    /// The ticket as titles and the assistant's tools name it
    /// ([`ticket_label`]).
    pub fn ticket_label(&self) -> String {
        let (owner, repo) = if self.has_many_tickets() {
            (&self.ticket.repo_owner, &self.ticket.repo_name)
        } else {
            (&self.repo_owner, &self.repo_name)
        };
        let label = ticket_label(owner, repo, self.source_number, self.id);
        numbered_label(
            label,
            self.ticket.number.filter(|_| self.has_many_tickets()),
        )
    }

    /// What this ticket's PR is called: the planner's title for it when the
    /// run was broken down, else the source's.
    pub fn build_title(&self) -> &str {
        self.ticket.title.as_deref().unwrap_or(&self.source_title)
    }

    /// Whether this ticket fixes what the final check found.
    pub fn is_fix(&self) -> bool {
        self.ticket.title.as_deref() == Some(FIX_TITLE)
    }

    /// Whether the source's work is split over several tickets, so none of
    /// their PRs finishes it alone.
    pub fn is_split(&self) -> bool {
        self.ticket.number.is_some() && self.has_many_tickets()
    }

    /// The repos the run changes, each once, in the plan's order.
    pub fn repos(&self) -> Vec<String> {
        let mut repos: Vec<String> = Vec::new();
        for ticket in self.current_tickets() {
            let repo = ticket.repo();
            if !repos.contains(&repo) {
                repos.push(repo);
            }
        }
        repos
    }

    /// The whole run as a title about its plan names it: its repo, or for
    /// several, the first and how many more.
    pub fn plan_label(&self) -> String {
        plan_label(
            &self.repo_owner,
            &self.repo_name,
            self.source_number,
            self.id,
            self.repos().len(),
        )
    }

    /// How many of the plan's criteria come before a ticket's own. Its
    /// builder and reviewer number only theirs, from 1; wherever the plan's
    /// criteria are listed together, they are numbered straight through. A
    /// replaced ticket counts as the one that took its place.
    pub fn criteria_before(&self, ticket_id: Uuid) -> usize {
        if !self.has_many_tickets() {
            return 0;
        }
        let Some(own) = self.tickets.iter().find(|t| t.id == ticket_id) else {
            return 0;
        };
        self.current_tickets()
            .take_while(|t| !t.same_place(own))
            .map(|t| t.criteria.len())
            .sum()
    }

    /// The run's repos as a prompt lists them: `a/b, c/d and e/f`.
    pub fn repo_list(&self) -> String {
        let mut repos = self.repos();
        match repos.pop() {
            None => format!("{}/{}", self.repo_owner, self.repo_name),
            Some(last) if repos.is_empty() => last,
            Some(last) => format!("{} and {last}", repos.join(", ")),
        }
    }

    /// The whole run as the criteria checker's prompt names it.
    pub fn plan_name(&self) -> String {
        if !self.has_many_tickets() {
            return self.ticket_name();
        }
        format!(
            "a requirements doc covering {}. Each repo's part becomes its own pull request, with \
             the criteria listed under that repo",
            self.repo_list()
        )
    }

    /// This ticket as a PR reviewer's prompt names it.
    pub fn ticket_name(&self) -> String {
        if self.is_fix() {
            return format!(
                "a follow-up in {}/{} to the work below. The rest of that work has merged, and \
                 this is only the part its criteria name: fixing what a check of the merged code \
                 found",
                self.ticket.repo_owner, self.ticket.repo_name
            );
        }
        if let Some(number) = self.ticket.number.filter(|_| self.is_split()) {
            return format!(
                "ticket {number} of the {count} a planner split the work below into. This is only \
                 the part its criteria name, in {}/{}: the other tickets are built separately, so \
                 their parts aren't missing here",
                self.ticket.repo_owner,
                self.ticket.repo_name,
                count = self.current_tickets().count(),
            );
        }
        if self.shaping_run_id.is_some() {
            return format!(
                "a requirements doc that may cover several repos. This is only the part its \
                 criteria name, in {}/{}: other repos' parts are built separately, so they \
                 aren't missing here",
                self.ticket.repo_owner, self.ticket.repo_name
            );
        }
        match self.source_number {
            Some(number) => format!("{}/{} issue #{number}", self.repo_owner, self.repo_name),
            None => format!(
                "a description queued in Yarvis for {}/{}, with no tracker issue",
                self.repo_owner, self.repo_name
            ),
        }
    }
}

#[cfg(test)]
impl TicketSummary {
    /// A ticket of a run in several repos, for unit tests.
    pub fn for_tests(repo: &str) -> Self {
        Self {
            id: Uuid::new_v4(),
            repo_id: Uuid::new_v4(),
            repo_owner: "o".into(),
            repo_name: repo.into(),
            number: None,
            title: None,
            scope: None,
            depends_on: Vec::new(),
            expected_paths: Vec::new(),
            status: "build".into(),
            criteria: vec![format!("{repo} works")],
            workspace_id: None,
            pr_number: None,
            pr_url: None,
            tracker_url: None,
            ship_stage: None,
            builder_isolation: None,
            github_identity: None,
            shipped_head_sha: None,
            approved: false,
            marked_ready: false,
            error: None,
            replaced: false,
        }
    }
}

#[cfg(test)]
impl FactoryRun {
    /// A building run at its build stage, for unit tests.
    pub fn for_tests() -> Self {
        FactoryRun {
            id: Uuid::nil(),
            repo_id: Uuid::nil(),
            repo_owner: "o".into(),
            repo_name: "r".into(),
            source_kind: SOURCE_GITHUB_ISSUE.into(),
            source_number: Some(7),
            source_title: "Fix the thing".into(),
            source_body: "It is broken.".into(),
            source_url: Some("https://github.com/o/r/issues/7".into()),
            source_key: None,
            line_id: None,
            line_config: None,
            line_name: None,
            status: "building".into(),
            stage: Some("build".into()),
            planning_workspace_id: None,
            refine_verdict: None,
            refine_notes: None,
            too_big: false,
            shaping_run_id: None,
            criteria_accepted: false,
            gate_a_passed_by: None,
            breakdown: None,
            gate_b_passed_by: None,
            priority: 0,
            position: 1.0,
            ticket: FactoryTicket {
                id: Uuid::nil(),
                position: 0,
                repo_id: Uuid::nil(),
                repo_owner: "o".into(),
                repo_name: "r".into(),
                repo_clone_url: "https://github.com/o/r.git".into(),
                number: None,
                title: None,
                scope: None,
                status: "build".into(),
                criteria: None,
                workspace_id: None,
                pr_number: None,
                pr_url: None,
                work_stream_id: None,
                work_stream_owned: false,
                ship_stage: None,
                ship_stage_changed_at: None,
                shipped_head_sha: None,
                shipped_base_ref: None,
                pr_checked_at: None,
                github_identity: None,
                pr_branch: None,
                published_head_sha: None,
                approval_review_id: None,
                approval_sha: None,
                pr_ready_at: None,
                builder_isolation: None,
            },
            error: None,
            created_at: Timestamp(chrono::Utc::now()),
            started_at: None,
            finished_at: None,
            updated_at: Timestamp(chrono::Utc::now()),
            paused_at: None,
            queued_by: "user".into(),
            awaiting_confirm: false,
            source_author: None,
            source_opened_at: None,
            source_edited_at: None,
            notes_read_through: None,
            tickets: Json(Vec::new()),
            open_request_purpose: None,
            criteria_reviews: Vec::new(),
            pr_reviews: Vec::new(),
            steps: Vec::new(),
        }
    }
}

/// The title of a ticket for what the final check found.
pub const FIX_TITLE: &str = "Fix what the final check found";

/// Where a building run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The planner is writing the criteria.
    Refine,
    /// The criteria checker reviews the criteria.
    CriteriaReview,
    /// The criteria wait for the user's approval.
    GateA,
    /// The planner is splitting the work into tickets.
    Breakdown,
    /// The checker reviews the split.
    BreakdownReview,
    /// The tickets wait for the user's approval.
    GateB,
    /// Approved; the next tick starts the build. A separate stage so only
    /// one tick can claim the start ([`claim_build_start`]).
    BuildQueued,
    /// The builder works, first on the PR and then on any fixes.
    Build,
    /// The PR reviewer reviews the PR against the criteria.
    PrReview,
    /// Every ticket has merged, and a checker reads the result.
    Integration,
    /// The finished run waits for the user to sign it off.
    GateC,
}

impl Stage {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "refine" => Some(Self::Refine),
            "criteria_review" => Some(Self::CriteriaReview),
            "gate_a" => Some(Self::GateA),
            "breakdown" => Some(Self::Breakdown),
            "breakdown_review" => Some(Self::BreakdownReview),
            "gate_b" => Some(Self::GateB),
            "build_queued" => Some(Self::BuildQueued),
            "build" => Some(Self::Build),
            "pr_review" => Some(Self::PrReview),
            "integration" => Some(Self::Integration),
            "gate_c" => Some(Self::GateC),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Refine => "refine",
            Self::CriteriaReview => "criteria_review",
            Self::GateA => "gate_a",
            Self::Breakdown => "breakdown",
            Self::BreakdownReview => "breakdown_review",
            Self::GateB => "gate_b",
            Self::BuildQueued => "build_queued",
            Self::Build => "build",
            Self::PrReview => "pr_review",
            Self::Integration => "integration",
            Self::GateC => "gate_c",
        }
    }

    /// Whether the run has nothing left to build, so it doesn't count toward
    /// its line's limit ([`claim_next`]).
    pub fn after_builds(self) -> bool {
        matches!(self, Self::Integration | Self::GateC)
    }

    /// Whether the stage is the ticket's status rather than the run's own
    /// `stage`.
    pub(super) fn on_ticket(self) -> bool {
        matches!(self, Self::BuildQueued | Self::Build | Self::PrReview)
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryEvent {
    pub id: Uuid,
    pub run_id: Uuid,
    /// The ticket it is about; `None` for one about the whole run.
    pub ticket_id: Option<Uuid>,
    pub kind: String,
    pub detail: Option<String>,
    pub created_at: Timestamp,
}

/// A row per ticket, each with its run.
macro_rules! select_run {
    ($rest:expr) => {
        concat!(
            "SELECT f.*, r.owner AS repo_owner, r.repo AS repo_name,
                    f.line_config->>'name' AS line_name,
                    COALESCE(f.stage,
                             CASE WHEN t.status IN ('build_queued', 'build', 'pr_review')
                                  THEN t.status END) AS current_stage,
                    GREATEST(f.updated_at,
                             (SELECT max(a.updated_at) FROM factory_tickets a
                              WHERE a.run_id = f.id)) AS last_updated_at,
                    (SELECT jsonb_agg(jsonb_build_object(
                                'id', a.id, 'repoId', a.repo_id,
                                'repoOwner', ar.owner, 'repoName', ar.repo,
                                'number', a.number, 'title', a.title, 'scope', a.scope,
                                'dependsOn', to_jsonb(a.depends_on),
                                'expectedPaths', to_jsonb(a.expected_paths),
                                'status', a.status,
                                'criteria', COALESCE(a.criteria, '[]'::jsonb),
                                'workspaceId', a.workspace_id,
                                'prNumber', a.pr_number, 'prUrl', a.pr_url,
                                'trackerUrl', a.tracker_url,
                                'shipStage', a.ship_stage,
                                'builderIsolation', a.builder_isolation,
                                'githubIdentity', a.github_identity,
                                'shippedHeadSha', a.shipped_head_sha,
                                'approved', a.approval_review_id IS NOT NULL,
                                'markedReady', a.pr_ready_at IS NOT NULL,
                                'error', a.error,
                                'replaced', a.replaced_at IS NOT NULL)
                              ORDER BY (SELECT min(p.position) FROM factory_tickets p
                                        WHERE p.run_id = a.run_id AND p.repo_id = a.repo_id
                                          AND p.number IS NOT DISTINCT FROM a.number),
                                       a.position)
                     FROM factory_tickets a JOIN repos ar ON ar.id = a.repo_id
                     WHERE a.run_id = f.id) AS tickets,
                    t.id AS ticket_id, t.position AS ticket_position, t.criteria,
                    t.repo_id AS ticket_repo_id, t.number AS ticket_number,
                    t.title AS ticket_title, t.scope AS ticket_scope,
                    tr.owner AS ticket_repo_owner, tr.repo AS ticket_repo_name,
                    tr.clone_url AS ticket_repo_clone_url,
                    t.status AS ticket_status,
                    t.workspace_id, t.pr_number, t.pr_url, t.work_stream_id,
                    t.work_stream_owned, t.ship_stage, t.ship_stage_changed_at,
                    t.shipped_head_sha, t.shipped_base_ref, t.pr_checked_at,
                    t.github_identity, t.pr_branch, t.published_head_sha,
                    t.approval_review_id, t.approval_sha, t.pr_ready_at,
                    t.builder_isolation
             FROM factory_runs f JOIN repos r ON r.id = f.repo_id
             JOIN factory_tickets t ON t.run_id = f.id
             JOIN repos tr ON tr.id = t.repo_id ",
            $rest
        )
    };
}

/// A row per run, with its first ticket that still counts. `$and` continues
/// the condition.
macro_rules! select_whole_run {
    ($and:literal) => {
        select_run!(concat!(
            "WHERE t.id = (SELECT a.id FROM factory_tickets a WHERE a.run_id = f.id
                           ORDER BY a.replaced_at IS NOT NULL, a.position LIMIT 1) ",
            $and
        ))
    };
}

/// [`FactoryRun::build_key`] in SQL, on a ticket named `t`.
macro_rules! build_key_sql {
    () => {
        "CASE WHEN t.position = 0 THEN t.run_id ELSE t.id END"
    };
}
pub(super) use build_key_sql;

/// Statuses of a ticket whose build or review is still to come or under way.
/// While a run has one, it is `building`.
const IN_PROGRESS: [&str; 4] = ["waiting", "build_queued", "build", "pr_review"];

/// A ticket to queue, copied from the tracker at the moment it is queued,
/// or a description written in Yarvis.
pub struct NewRun<'a> {
    pub repo_id: Uuid,
    pub source_kind: &'a str,
    /// Set for an issue, `None` for a description.
    pub source_number: Option<i32>,
    pub source_title: &'a str,
    pub source_body: &'a str,
    /// Set for an issue, `None` for a description.
    pub source_url: Option<&'a str>,
    /// A description's source, which keeps it to one live run.
    pub source_key: Option<&'a str>,
    pub priority: i32,
    pub line: &'a FactoryLine,
    /// What GitHub said about the repo's visibility; `None` when unknown.
    pub repo_private: Option<bool>,
    /// Set when the line's feeder queued it rather than the user. A line that
    /// confirms fed tickets holds it until the user starts it.
    pub fed: Option<FedSource<'a>>,
    /// The shaping run whose plan this builds.
    pub shaping_run_id: Option<Uuid>,
    /// The criteria the user accepted with that plan for `repo_id`.
    pub accepted: Option<&'a [String]>,
    /// The plan's other repos, each a ticket of its own after the first.
    pub more_tickets: &'a [NewTicket],
}

/// Another repo a new run builds in.
pub struct NewTicket {
    pub repo_id: Uuid,
    pub criteria: Vec<String>,
    /// As [`NewRun::repo_private`].
    pub repo_private: Option<bool>,
}

/// What the feeder read about an issue beside its text, shown on the run's
/// Start request.
#[derive(Clone, Copy)]
pub struct FedSource<'a> {
    pub author: &'a str,
    pub opened_at: Option<chrono::DateTime<chrono::Utc>>,
    pub edited_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// Queues a ticket at the back of the queue. `None` when the ticket, or the
/// description's source, already has a run that is queued, building or
/// shipping its PR.
pub async fn enqueue(db: &PgPool, run: &NewRun<'_>) -> sqlx::Result<Option<FactoryRun>> {
    let mut tx = db.begin().await?;
    let id = enqueue_in(&mut tx, run).await?;
    tx.commit().await?;
    match id {
        Some(id) => get_run(db, id).await,
        None => Ok(None),
    }
}

/// [`enqueue`] inside the caller's transaction, returning the new run's id.
pub async fn enqueue_in(conn: &mut PgConnection, run: &NewRun<'_>) -> sqlx::Result<Option<Uuid>> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "INSERT INTO factory_runs
            (repo_id, source_kind, source_number, source_title, source_body,
             source_url, priority, line_id, line_config,
             queued_by, awaiting_confirm, source_author, source_opened_at,
             source_edited_at, source_key, shaping_run_id, criteria_accepted, position)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17,
            (SELECT COALESCE(MAX(position), 0) + 1 FROM factory_runs))
         -- No target: an issue conflicts on factory_runs_live_source_idx and
         -- a description on factory_runs_live_source_key_idx.
         ON CONFLICT DO NOTHING
         RETURNING id",
    )
    .bind(run.repo_id)
    .bind(run.source_kind)
    .bind(run.source_number)
    .bind(run.source_title)
    .bind(run.source_body)
    .bind(run.source_url)
    .bind(run.priority)
    .bind(&run.line.id)
    .bind(Json(run.line))
    .bind(if run.fed.is_some() { "feeder" } else { "user" })
    .bind(run.fed.is_some() && run.line.confirm_fed)
    .bind(run.fed.map(|f| f.author))
    .bind(run.fed.and_then(|f| f.opened_at))
    .bind(run.fed.and_then(|f| f.edited_at))
    .bind(run.source_key)
    .bind(run.shaping_run_id)
    .bind(run.accepted.is_some())
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(id) = id {
        add_ticket(
            &mut *conn,
            id,
            0,
            run.repo_id,
            run.accepted,
            run.repo_private,
        )
        .await?;
        for (place, ticket) in (1..).zip(run.more_tickets) {
            add_ticket(
                &mut *conn,
                id,
                place,
                ticket.repo_id,
                Some(&ticket.criteria),
                ticket.repo_private,
            )
            .await?;
        }
        record_event(&mut *conn, id, "queued", None).await?;
    }
    Ok(id)
}

async fn add_ticket(
    conn: &mut PgConnection,
    run_id: Uuid,
    position: i32,
    repo_id: Uuid,
    criteria: Option<&[String]>,
    repo_private: Option<bool>,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO factory_tickets (run_id, position, repo_id, criteria, repo_private)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(run_id)
    .bind(position)
    .bind(repo_id)
    .bind(criteria.map(Json))
    .bind(repo_private)
    .execute(conn)
    .await?;
    Ok(())
}

/// A run, seen from its first ticket. For what belongs to the whole run.
pub async fn get_run(db: &PgPool, id: Uuid) -> sqlx::Result<Option<FactoryRun>> {
    sqlx::query_as(select_whole_run!("AND f.id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
}

/// A ticket with its run.
pub async fn get_ticket_run(db: &PgPool, ticket_id: Uuid) -> sqlx::Result<Option<FactoryRun>> {
    sqlx::query_as(select_run!("WHERE t.id = $1"))
        .bind(ticket_id)
        .fetch_optional(db)
        .await
}

/// [`get_ticket_run`] when there is a ticket, else [`get_run`]: for a step or
/// request, which has a ticket unless it is about the whole run.
pub async fn get_run_for(
    db: &PgPool,
    run_id: Uuid,
    ticket_id: Option<Uuid>,
) -> sqlx::Result<Option<FactoryRun>> {
    match ticket_id {
        Some(ticket) => get_ticket_run(db, ticket).await,
        None => get_run(db, run_id).await,
    }
}

/// The ticket whose build goes by `key` ([`FactoryRun::build_key`]).
pub async fn ticket_of_build(db: &PgPool, key: Uuid) -> sqlx::Result<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT id FROM factory_tickets
         WHERE (run_id = $1 AND position = 0) OR (id = $1 AND position > 0)",
    )
    .bind(key)
    .fetch_optional(db)
    .await
}

/// Every shipping (`pr_open`) ticket that rides a ship stream, for the tick to
/// follow. App-identity ones have none: the engine merges them once the user
/// approves ([`follow_app_prs`]).
///
/// [`follow_app_prs`]: super::app_identity::approve::follow_app_prs
pub async fn shipping_runs(db: &PgPool) -> sqlx::Result<Vec<FactoryRun>> {
    sqlx::query_as(select_run!(
        "WHERE t.status = 'pr_open' AND t.github_identity IS DISTINCT FROM 'app'
           AND f.paused_at IS NULL"
    ))
    .fetch_all(db)
    .await
}

/// Live runs in the order they run (building first, then shipping, then the
/// queue in `claim_next`'s order), then the most recent finished ones.
pub async fn list_runs(db: &PgPool, finished_limit: i64) -> sqlx::Result<Vec<FactoryRun>> {
    let mut live: Vec<FactoryRun> = sqlx::query_as(select_whole_run!(
        "AND f.status IN ('building', 'pr_open', 'queued')
         ORDER BY CASE f.status WHEN 'building' THEN 0 WHEN 'pr_open' THEN 1 ELSE 2 END,
                  f.priority DESC, f.position, f.id"
    ))
    .fetch_all(db)
    .await?;
    let finished: Vec<FactoryRun> = sqlx::query_as(select_whole_run!(
        "AND f.status NOT IN ('building', 'pr_open', 'queued')
         ORDER BY last_updated_at DESC LIMIT $1"
    ))
    .bind(finished_limit)
    .fetch_all(db)
    .await?;
    live.extend(finished);
    fill_children(db, &mut live).await?;
    Ok(live)
}

/// One run with its steps and reviews, as the run page shows it.
pub async fn get_run_detail(db: &PgPool, id: Uuid) -> sqlx::Result<Option<FactoryRun>> {
    let Some(run) = get_run(db, id).await? else {
        return Ok(None);
    };
    let mut runs = [run];
    fill_children(db, &mut runs).await?;
    let [run] = runs;
    Ok(Some(run))
}

async fn fill_children(db: &PgPool, runs: &mut [FactoryRun]) -> sqlx::Result<()> {
    let ids: Vec<Uuid> = runs.iter().map(|r| r.id).collect();
    let mut steps: HashMap<Uuid, Vec<FactoryStep>> = HashMap::new();
    let mut reviews: HashMap<Uuid, Vec<CriteriaReview>> = HashMap::new();
    let mut pr_reviews: HashMap<Uuid, Vec<PrReview>> = HashMap::new();
    for review in reviews_for_runs(db, &ids).await? {
        reviews.entry(review.run_id).or_default().push(review);
    }
    for review in pr_reviews_for_runs(db, &ids).await? {
        pr_reviews.entry(review.run_id).or_default().push(review);
    }
    // Newest first, so collecting keeps each run's oldest open request: the
    // one the user is asked to answer first.
    let mut open: HashMap<Uuid, String> = sqlx::query_as(
        "SELECT run_id, purpose FROM factory_requests
         WHERE run_id = ANY($1) AND status = 'open' AND purpose IS NOT NULL
         ORDER BY created_at DESC, id DESC",
    )
    .bind(&ids)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    for step in steps_for_runs(db, &ids).await? {
        steps.entry(step.run_id).or_default().push(step);
    }
    for run in runs.iter_mut() {
        if run.stage.is_none() && run.status == "building" {
            run.stage = earliest_stage(run.current_tickets());
        }
        run.steps = steps.remove(&run.id).unwrap_or_default();
        run.open_request_purpose = open.remove(&run.id);
        run.criteria_reviews = reviews.remove(&run.id).unwrap_or_default();
        run.pr_reviews = pr_reviews.remove(&run.id).unwrap_or_default();
    }
    Ok(())
}

/// The stage of the ticket least far along, which is where a run past gate A
/// is.
fn earliest_stage<'a>(tickets: impl Iterator<Item = &'a TicketSummary>) -> Option<String> {
    tickets
        .filter_map(|t| {
            let place = IN_PROGRESS.iter().position(|s| *s == t.status)?;
            Some((place, &t.status))
        })
        .min()
        .map(|(_, status)| status.clone())
}

pub async fn list_events(db: &PgPool, run_id: Uuid) -> sqlx::Result<Vec<FactoryEvent>> {
    sqlx::query_as("SELECT * FROM factory_events WHERE run_id = $1 ORDER BY created_at, id")
        .bind(run_id)
        .fetch_all(db)
        .await
}

/// Records an event about the whole run.
pub async fn record_event<'e>(
    db: impl PgExecutor<'e>,
    run_id: Uuid,
    kind: &str,
    detail: Option<&str>,
) -> sqlx::Result<()> {
    insert_event(db, run_id, None, kind, detail).await
}

/// Records an event about the ticket `run` was read for.
pub async fn record_ticket_event<'e>(
    db: impl PgExecutor<'e>,
    run: &FactoryRun,
    kind: &str,
    detail: Option<&str>,
) -> sqlx::Result<()> {
    insert_event(db, run.id, Some(run.ticket.id), kind, detail).await
}

pub(super) async fn insert_event<'e>(
    db: impl PgExecutor<'e>,
    run_id: Uuid,
    ticket_id: Option<Uuid>,
    kind: &str,
    detail: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO factory_events (run_id, ticket_id, kind, detail) VALUES ($1, $2, $3, $4)",
    )
    .bind(run_id)
    .bind(ticket_id)
    .bind(kind)
    .bind(detail)
    .execute(db)
    .await?;
    Ok(())
}

/// Serializes claims across every server sharing the database, so two of
/// them can't both see a free slot and start a build each past the limit.
const CLAIM_LOCK_KEY: i64 = 0x0066_6163_746f_7279; // "factory" in ASCII

/// A run queued before lines existed is held to one building at a time, the
/// factory's limit before lines.
const PRE_LINES_RULE: InFlight = InFlight {
    limit: 1,
    mode: InFlightMode::Hold,
};

/// How many runs of a queued run's line may build at once. The rule comes
/// from, in order: the line as saved now, so raising a limit frees the queue
/// behind it; the run's snapshot, for a line since deleted; and
/// [`PRE_LINES_RULE`] for a run queued before lines. `hold` allows the line's
/// limit and `warn` allows [`WARN_MAX_IN_FLIGHT`]. The limit is clamped here
/// because a hand-edited settings.json never passed `validate_shape`.
fn admission_cap(
    lines: &[FactoryLine],
    line_id: Option<&str>,
    snapshot: Option<&serde_json::Value>,
) -> u32 {
    let rule = match line_id {
        None => PRE_LINES_RULE,
        Some(line_id) => match lines.iter().find(|l| l.id == line_id) {
            Some(line) => line.in_flight,
            None => snapshot
                .and_then(|s| serde_json::from_value::<FactoryLine>(s.clone()).ok())
                .map_or(PRE_LINES_RULE, |line| line.in_flight),
        },
    };
    match rule.mode {
        InFlightMode::Hold => rule.limit.clamp(1, MAX_LINE_IN_FLIGHT),
        InFlightMode::Warn => WARN_MAX_IN_FLIGHT,
    }
}

/// Takes the first queued run its line admits and marks it building, or
/// `None` when nothing queued may start. Runs are considered highest
/// priority first, then by position, across every line; a run whose line is
/// full ([`admission_cap`]) is passed over for the next. A line's limit counts
/// runs. Every ticket of a run is built, so the factory's own,
/// [`MAX_FACTORY_IN_FLIGHT`], counts tickets.
pub async fn claim_next(db: &PgPool, lines: &[FactoryLine]) -> sqlx::Result<Option<FactoryRun>> {
    let mut tx = db.begin().await?;
    lock_claims(&mut tx).await?;
    // Keyed by line id; `None` counts runs queued before lines existed.
    let building: HashMap<Option<String>, i64> = sqlx::query_as::<_, (Option<String>, i64)>(
        // One whose tickets have all merged builds nothing, and can wait at gate C
        // for days.
        "SELECT line_id, COUNT(*) FROM factory_runs
         WHERE status = 'building' AND COALESCE(stage, '') NOT IN ('integration', 'gate_c')
         GROUP BY line_id",
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();
    let tickets_building = tickets_in_progress(&mut tx).await?;
    if tickets_building >= i64::from(MAX_FACTORY_IN_FLIGHT) {
        return Ok(None);
    }
    type Queued = (Uuid, Option<String>, Option<serde_json::Value>, i64);
    let queued: Vec<Queued> = sqlx::query_as(
        // A paused run, or a fed one waiting for the user to start it, is
        // passed over, so it holds up neither its line nor the queue.
        "SELECT id, line_id, line_config,
                GREATEST(1, (SELECT COUNT(*) FROM factory_tickets t WHERE t.run_id = f.id))
         FROM factory_runs f
         WHERE status = 'queued' AND paused_at IS NULL AND NOT awaiting_confirm
         ORDER BY priority DESC, position, id",
    )
    .fetch_all(&mut *tx)
    .await?;
    // An older server on the same database queues runs with no ticket.
    sqlx::query(
        "INSERT INTO factory_tickets (run_id, repo_id)
         SELECT id, repo_id FROM factory_runs f
         WHERE status = 'queued'
           AND NOT EXISTS (SELECT 1 FROM factory_tickets t WHERE t.run_id = f.id)
         ON CONFLICT DO NOTHING",
    )
    .execute(&mut *tx)
    .await?;
    for (id, line_id, snapshot, tickets) in queued {
        let cap = admission_cap(lines, line_id.as_deref(), snapshot.as_ref());
        let in_flight = building.get(&line_id).copied().unwrap_or(0);
        if in_flight >= i64::from(cap) {
            continue;
        }
        // The next run waits for room rather than being passed over, or small
        // runs behind it could keep a big one waiting for good.
        if tickets_building + tickets > i64::from(MAX_FACTORY_IN_FLIGHT) {
            return Ok(None);
        }
        // Guarded on status and pause: neither cancel nor pause takes the claim
        // lock, so the run may have been cancelled or paused since it was read.
        let claimed = sqlx::query(
            "UPDATE factory_runs
             SET status = 'building', stage = 'refine', stage_changed_at = now(),
                 started_at = now(), updated_at = now()
             WHERE id = $1 AND status = 'queued' AND paused_at IS NULL
               AND NOT awaiting_confirm",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
            == 1;
        if claimed {
            tx.commit().await?;
            return get_run(db, id).await;
        }
    }
    Ok(None)
}

/// Held by whatever starts building tickets, so two of them can't both take
/// the factory's last place. Taken before any run's lock.
pub async fn lock_claims(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CLAIM_LOCK_KEY)
        .execute(conn)
        .await?;
    Ok(())
}

/// Whether ticket `t` has to wait for `o`, another of its run's that counts,
/// which it depends on. Merging `o` frees it. So does the user building `t`
/// again after `o` ended some other way: they have seen how it ended.
macro_rules! waits_for_sql {
    () => {
        "(o.run_id = t.run_id AND o.replaced_at IS NULL AND o.number = ANY(t.depends_on)
          AND o.status <> 'merged'
          AND (o.status NOT IN ('closed', 'handed_off', 'failed', 'cancelled')
               OR t.created_at <= o.status_changed_at))"
    };
}

/// How many tickets are planned, built or reviewed right now, across every
/// building run. A ticket waiting for another to merge doesn't count:
/// that can take days, and nothing runs for it meanwhile.
async fn tickets_in_progress(conn: &mut PgConnection) -> sqlx::Result<i64> {
    sqlx::query_scalar(concat!(
        "SELECT COUNT(*) FROM factory_tickets t JOIN factory_runs f ON f.id = t.run_id
         WHERE f.status = 'building' AND t.replaced_at IS NULL AND t.status = ANY($1)
           AND NOT (t.status = 'build_queued'
                    AND EXISTS (SELECT 1 FROM factory_tickets o WHERE ",
        waits_for_sql!(),
        "))"
    ))
    .bind(IN_PROGRESS.as_slice())
    .fetch_one(conn)
    .await
}

/// Records the workspace a building ticket got and starts its build step,
/// bound to the workspace's agent terminal. False when the run was cancelled
/// while the workspace was being created.
pub async fn set_workspace(db: &PgPool, ticket_id: Uuid, workspace_id: Uuid) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let Some(run_id) = lock_ticket(&mut tx, ticket_id).await? else {
        return Ok(false);
    };
    let recorded = sqlx::query(
        "UPDATE factory_tickets SET workspace_id = $2, updated_at = now()
         WHERE id = $1 AND status = 'build'",
    )
    .bind(ticket_id)
    .bind(workspace_id)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if !recorded {
        return Ok(false);
    }
    start_step(
        &mut tx,
        run_id,
        Some(ticket_id),
        StepKind::Build,
        workspace_id,
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Records the planning workspace a refining run got and starts its refine
/// step, bound to the planner's terminal. False when the run was cancelled
/// while the workspace was being created.
pub async fn set_planning_workspace(
    db: &PgPool,
    id: Uuid,
    workspace_id: Uuid,
) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let rows = sqlx::query(
        "UPDATE factory_runs SET planning_workspace_id = $2, updated_at = now()
         WHERE id = $1 AND status = 'building' AND stage = 'refine'",
    )
    .bind(id)
    .bind(workspace_id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if rows != 1 {
        return Ok(false);
    }
    start_step(&mut tx, id, None, StepKind::Refine, workspace_id).await?;
    tx.commit().await?;
    Ok(true)
}

/// Moves a building run from one planning stage to the next, or past its plan,
/// where every one of its tickets joins the build queue. Under the caller's
/// run lock. False when it isn't building in `from`.
pub async fn set_stage(
    conn: &mut PgConnection,
    id: Uuid,
    from: Stage,
    to: Stage,
) -> sqlx::Result<bool> {
    let moved = sqlx::query(
        "UPDATE factory_runs SET stage = $3, stage_changed_at = now(), updated_at = now()
         WHERE id = $1 AND status = 'building' AND stage = $2",
    )
    .bind(id)
    .bind(from.as_str())
    .bind((!to.on_ticket()).then(|| to.as_str()))
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1;
    if !moved {
        return Ok(false);
    }
    if to.on_ticket() {
        sqlx::query(
            "UPDATE factory_tickets
             SET status = $2, status_changed_at = now(), updated_at = now()
             WHERE run_id = $1 AND status = 'waiting'",
        )
        .bind(id)
        .bind(to.as_str())
        .execute(&mut *conn)
        .await?;
    }
    record_event(&mut *conn, id, to.as_str(), None).await?;
    Ok(true)
}

/// Sends a ticket whose PR was reviewed back to its builder, under the
/// caller's run lock. False when it isn't in review.
pub async fn back_to_build(conn: &mut PgConnection, run: &FactoryRun) -> sqlx::Result<bool> {
    let moved = sqlx::query(
        "UPDATE factory_tickets
         SET status = 'build', status_changed_at = now(), updated_at = now()
         WHERE id = $1 AND status = 'pr_review'",
    )
    .bind(run.ticket.id)
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1;
    if moved {
        record_ticket_event(conn, run, "build", None).await?;
    }
    Ok(moved)
}

/// How a run whose tickets are all past planning stands: `building` while any
/// is still built or reviewed, then `pr_open` while any ships. Once all have
/// ended it is as the one that went worst, so a failure shows on the run.
fn status_from_tickets(tickets: &[String]) -> &'static str {
    let any = |status: &str| tickets.iter().any(|t| t == status);
    if IN_PROGRESS.into_iter().any(any) {
        return "building";
    }
    ["pr_open", "failed", "closed", "cancelled", "handed_off"]
        .into_iter()
        .find(|status| any(status))
        .unwrap_or("merged")
}

/// Sets a run's own status after one of its tickets changed, under the
/// caller's run lock. When the last of several merged, the run goes on to its
/// final check rather than ending, unless its line has that and gate C off.
async fn follow_tickets(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<()> {
    let tickets: Vec<String> = sqlx::query_scalar(
        "SELECT status FROM factory_tickets WHERE run_id = $1 AND replaced_at IS NULL",
    )
    .bind(run_id)
    .fetch_all(&mut *conn)
    .await?;
    let status = status_from_tickets(&tickets);
    if status == "merged" && tickets.len() > 1 && start_final_check(&mut *conn, run_id).await? {
        return Ok(());
    }
    set_run_status(conn, run_id, status).await
}

/// Moves a run whose tickets have all merged to `integration`, where the tick
/// picks it up. False when its line has nothing for it there.
async fn start_final_check(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<bool> {
    let config: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT line_config FROM factory_runs WHERE id = $1")
            .bind(run_id)
            .fetch_one(&mut *conn)
            .await?;
    let line: Option<FactoryLine> = config.and_then(|c| serde_json::from_value(c).ok());
    if line.is_some_and(|l| l.final_check == CriteriaReviewMode::Skip && l.gate_c == GateMode::Auto)
    {
        return Ok(false);
    }
    sqlx::query(
        "UPDATE factory_runs
         SET status = 'building', stage = 'integration', stage_changed_at = now(),
             updated_at = now()
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(&mut *conn)
    .await?;
    record_event(conn, run_id, Stage::Integration.as_str(), None).await?;
    Ok(true)
}

/// Ends a run whose tickets have all merged, once it is through its final
/// check. Under the caller's run lock.
pub(super) async fn finish_run_in(conn: &mut PgConnection, run_id: Uuid) -> sqlx::Result<()> {
    set_run_status(&mut *conn, run_id, "merged").await?;
    record_event(conn, run_id, "run_finished", None).await
}

/// Adds a ticket to a run whose tickets have all merged, in the repo of
/// `beside`, one of them. The run is building again. Under the caller's run
/// lock.
pub(super) async fn add_fix_ticket(
    conn: &mut PgConnection,
    run_id: Uuid,
    beside: Uuid,
    title: &str,
    scope: &str,
    criteria: &[String],
) -> sqlx::Result<()> {
    let ticket: Uuid = sqlx::query_scalar(
        "INSERT INTO factory_tickets
            (run_id, position, repo_id, criteria, repo_private, status, number, title, scope)
         SELECT $1, n.position, b.repo_id, $3, b.repo_private, 'build_queued', n.number, $4, $5
         FROM factory_tickets b,
              -- A run in several repos that was never split has no numbers.
              (SELECT max(position) + 1 AS position,
                      GREATEST(COALESCE(max(number), 0), COUNT(*))::int + 1 AS number
               FROM factory_tickets WHERE run_id = $1) n
         WHERE b.id = $2
         RETURNING id",
    )
    .bind(run_id)
    .bind(beside)
    .bind(Json(criteria))
    .bind(title)
    .bind(scope)
    .fetch_one(&mut *conn)
    .await?;
    follow_tickets(&mut *conn, run_id).await?;
    insert_event(conn, run_id, Some(ticket), "fix_queued", None).await
}

async fn set_run_status(conn: &mut PgConnection, run_id: Uuid, status: &str) -> sqlx::Result<()> {
    sqlx::query(
        // A pause outlasts the last build and holds the PRs that ship: only the
        // user's Resume or the run's end lifts it.
        "UPDATE factory_runs f
         SET status = $2, stage = NULL, updated_at = now(),
             paused_at = CASE WHEN NOT $3 THEN paused_at END,
             finished_at = CASE WHEN $3 THEN COALESCE(finished_at, now()) END,
             error = CASE WHEN $3 THEN COALESCE(
                 (SELECT t.error FROM factory_tickets t
                  WHERE t.run_id = f.id AND t.replaced_at IS NULL AND t.error IS NOT NULL
                  ORDER BY (t.status = $2) DESC, t.position LIMIT 1), error) END
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(status)
    .bind(has_ended(status))
    .execute(conn)
    .await?;
    Ok(())
}

/// Ends one ticket as `status` and sets the run's own status from what is
/// left. Under the caller's run lock.
async fn end_ticket(
    conn: &mut PgConnection,
    ticket_id: Uuid,
    status: &str,
    error: Option<&str>,
) -> sqlx::Result<Uuid> {
    let run_id: Uuid = sqlx::query_scalar(
        "UPDATE factory_tickets
         SET status = $2, error = $3, status_changed_at = now(), updated_at = now()
         WHERE id = $1 RETURNING run_id",
    )
    .bind(ticket_id)
    .bind(status)
    .bind(error)
    .fetch_one(&mut *conn)
    .await?;
    follow_tickets(conn, run_id).await?;
    Ok(run_id)
}

/// Ends every ticket the run still has open with the run itself.
async fn end_all_tickets(
    conn: &mut PgConnection,
    run_id: Uuid,
    status: &str,
    error: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_tickets
         SET status = $2, error = $3, status_changed_at = now(), updated_at = now()
         WHERE run_id = $1
           AND status NOT IN ('merged', 'closed', 'handed_off', 'failed', 'cancelled')",
    )
    .bind(run_id)
    .bind(status)
    .bind(error)
    .execute(conn)
    .await?;
    Ok(())
}

/// Takes a shipping ticket back to its build or its PR review, under the
/// caller's run lock. An approval made before goes with the old head, and
/// only checks after the PR is marked ready again count. False when it isn't
/// shipping.
pub async fn reopen_shipping(
    conn: &mut PgConnection,
    run: &FactoryRun,
    to: Stage,
) -> sqlx::Result<bool> {
    let reopened = sqlx::query(
        "UPDATE factory_tickets
         SET status = $2, status_changed_at = now(), updated_at = now(),
             approval_review_id = NULL, approval_sha = NULL, approved_at = NULL,
             pr_ready_at = NULL
         WHERE id = $1 AND status = 'pr_open'",
    )
    .bind(run.ticket.id)
    .bind(to.as_str())
    .execute(&mut *conn)
    .await?
    .rows_affected()
        == 1;
    if reopened {
        follow_tickets(conn, run.id).await?;
    }
    Ok(reopened)
}

/// What refine decided: the planner's verdict, criteria and notes. Stored on
/// the run, and carried into gate A.
pub struct RefineResult {
    pub verdict: RefineVerdict,
    pub criteria: Vec<TicketCriteria>,
    pub notes: Option<String>,
}

/// One ticket's acceptance criteria.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketCriteria {
    pub ticket_id: Uuid,
    /// `owner/name`, with the ticket's number once the run is broken down
    /// ([`TicketSummary::name`]).
    pub repo: String,
    pub criteria: Vec<String>,
}

impl FactoryRun {
    /// Each of the run's tickets with its criteria as they are stored.
    pub fn plan_criteria(&self) -> Vec<TicketCriteria> {
        self.current_tickets()
            .map(|t| TicketCriteria {
                ticket_id: t.id,
                repo: t.name(),
                criteria: t.criteria.clone(),
            })
            .collect()
    }
}

impl RefineResult {
    /// What the run's last refine stored. `None` before refine reported.
    pub fn of_run(run: &FactoryRun) -> Option<Self> {
        Some(Self {
            verdict: RefineVerdict::parse(run.refine_verdict.as_deref()?)?,
            criteria: run.plan_criteria(),
            notes: run.refine_notes.clone(),
        })
    }
}

/// Stores what refine decided, under the caller's run lock.
pub async fn record_refine_result(
    conn: &mut PgConnection,
    id: Uuid,
    result: &RefineResult,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_runs
         SET refine_verdict = $2, refine_notes = $3, too_big = $4, updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(result.verdict.as_str())
    .bind(&result.notes)
    .bind(result.verdict == RefineVerdict::TooBig)
    .execute(&mut *conn)
    .await?;
    for ticket in &result.criteria {
        sqlx::query("UPDATE factory_tickets SET criteria = $3 WHERE id = $2 AND run_id = $1")
            .bind(id)
            .bind(ticket.ticket_id)
            .bind((!ticket.criteria.is_empty()).then_some(Json(&ticket.criteria)))
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Who let a run's plan through gate A or gate B.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatePassedBy {
    /// The user approved it.
    User,
    /// The line's gate is auto and the checker didn't run.
    Auto,
    /// The line's gate is auto and the checker passed it.
    AutoAfterChecker,
}

impl GatePassedBy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Auto => "auto",
            Self::AutoAfterChecker => "auto_after_checker",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "user" => Some(Self::User),
            "auto" => Some(Self::Auto),
            "auto_after_checker" => Some(Self::AutoAfterChecker),
            _ => None,
        }
    }
}

/// Moves a run at gate A (or one passing it on its own) to `to`, the breakdown
/// or the build queue, and records who let it through, under the caller's run
/// lock. False when it isn't building in `from`.
pub async fn pass_gate_a(
    conn: &mut PgConnection,
    id: Uuid,
    from: Stage,
    to: Stage,
    by: GatePassedBy,
) -> sqlx::Result<bool> {
    if !set_stage(&mut *conn, id, from, to).await? {
        return Ok(false);
    }
    sqlx::query("UPDATE factory_runs SET gate_a_passed_by = $2 WHERE id = $1")
        .bind(id)
        .bind(by.as_str())
        .execute(conn)
        .await?;
    Ok(true)
}

/// Fails each queued ticket that waits for one which ended without merging,
/// since its code will never be there to build on. The user can build either
/// again. Runs until none is left, as failing one can leave another waiting.
pub async fn fail_stranded_tickets(db: &PgPool) -> sqlx::Result<u32> {
    let mut count = 0;
    loop {
        let found = stranded_ticket(&mut *db.acquire().await?, None).await?;
        let Some((id, _, _)) = found else {
            return Ok(count);
        };
        let mut tx = db.begin().await?;
        lock_ticket(&mut tx, id).await?;
        // Read again under the lock: the user may have just built the other
        // one again.
        let Some((_, number, status)) = stranded_ticket(&mut tx, Some(id)).await? else {
            continue;
        };
        let how = match status.as_str() {
            "closed" => "whose PR was closed",
            "handed_off" => "which you took over",
            "cancelled" => "which was cancelled",
            _ => "which failed",
        };
        let error = format!(
            "It builds on ticket {number}, {how}. Build it again once that work is merged."
        );
        let Some(cancelled) = fail_ticket_in(&mut tx, id, &error).await? else {
            return Ok(count);
        };
        tx.commit().await?;
        clear_request_bells(db, &cancelled).await;
        count += 1;
    }
}

/// A queued ticket, or `only` that one, that waits for one which ended without
/// merging, with that one's number and status.
async fn stranded_ticket(
    conn: &mut PgConnection,
    only: Option<Uuid>,
) -> sqlx::Result<Option<(Uuid, i32, String)>> {
    sqlx::query_as(concat!(
        "SELECT t.id, o.number, o.status
         FROM factory_tickets t
         JOIN factory_runs f ON f.id = t.run_id
         JOIN factory_tickets o ON ",
        waits_for_sql!(),
        " WHERE t.status = 'build_queued' AND f.status = 'building' AND f.paused_at IS NULL
           AND o.status IN ('closed', 'handed_off', 'failed', 'cancelled')
           AND ($1::uuid IS NULL OR t.id = $1)
         LIMIT 1"
    ))
    .bind(only)
    .fetch_optional(conn)
    .await
}

/// Claims the start of one approved build, moving it from `build_queued` to
/// `build`, so two ticks can't both create its workspace. The run is locked
/// too, so a build can't start on one that is being paused.
///
/// A ticket of a breakdown is passed over while one it depends on hasn't
/// merged, or while one that has started expects to change the same files. All
/// are passed over once the factory builds [`MAX_FACTORY_IN_FLIGHT`] tickets,
/// since a breakdown adds tickets that weren't there when its run was let in.
pub async fn claim_build_start(db: &PgPool) -> sqlx::Result<Option<FactoryRun>> {
    let mut tx = db.begin().await?;
    // Two claims at once would each miss the ticket the other is starting.
    lock_claims(&mut tx).await?;
    let id: Option<Uuid> = sqlx::query_scalar(concat!(
        "UPDATE factory_tickets SET status = 'build', status_changed_at = now(), updated_at = now()
         WHERE id = (
            SELECT t.id FROM factory_tickets t JOIN factory_runs f ON f.id = t.run_id
            WHERE t.status = 'build_queued' AND f.paused_at IS NULL
              AND (SELECT COUNT(*) FROM factory_tickets b
                   WHERE b.status IN ('build', 'pr_review') AND b.replaced_at IS NULL) < $1
              AND NOT EXISTS (SELECT 1 FROM factory_tickets o WHERE ",
        waits_for_sql!(),
        ")
              AND NOT EXISTS (
                SELECT 1 FROM factory_tickets o,
                     unnest(o.expected_paths) theirs, unnest(t.expected_paths) ours
                WHERE o.run_id = t.run_id AND o.repo_id = t.repo_id AND o.id <> t.id
                  AND o.replaced_at IS NULL AND o.status IN ('build', 'pr_review', 'pr_open')
                  AND (ours = theirs OR starts_with(ours, theirs || '/')
                       OR starts_with(theirs, ours || '/')))
            ORDER BY t.status_changed_at, t.run_id, t.position
            LIMIT 1 FOR UPDATE OF f, t SKIP LOCKED)
         RETURNING id"
    ))
    .bind(i64::from(MAX_FACTORY_IN_FLIGHT))
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    match id {
        Some(id) => get_ticket_run(db, id).await,
        None => Ok(None),
    }
}

/// Locks a run and reads it whole, for a transaction that decides from what
/// the run holds. `None` when it doesn't exist.
pub async fn lock_and_get_run(
    conn: &mut PgConnection,
    id: Uuid,
) -> sqlx::Result<Option<FactoryRun>> {
    if lock_run(&mut *conn, id).await?.is_none() {
        return Ok(None);
    }
    sqlx::query_as(select_whole_run!("AND f.id = $1"))
        .bind(id)
        .fetch_optional(conn)
        .await
}

/// Locks a ticket's run, and every ticket of it, and returns the run's id.
/// `None` when the ticket doesn't exist.
pub async fn lock_ticket(conn: &mut PgConnection, ticket_id: Uuid) -> sqlx::Result<Option<Uuid>> {
    let run_id: Option<Uuid> =
        sqlx::query_scalar("SELECT run_id FROM factory_tickets WHERE id = $1")
            .bind(ticket_id)
            .fetch_optional(&mut *conn)
            .await?;
    if let Some(run_id) = run_id {
        lock_run(conn, run_id).await?;
    }
    Ok(run_id)
}

/// [`get_run_for`], under the run's lock.
pub async fn lock_and_get_run_for(
    conn: &mut PgConnection,
    run_id: Uuid,
    ticket_id: Option<Uuid>,
) -> sqlx::Result<Option<FactoryRun>> {
    match ticket_id {
        Some(ticket) => lock_and_get_ticket_run(conn, ticket).await,
        None => lock_and_get_run(conn, run_id).await,
    }
}

/// [`lock_and_get_run`], seen from one of the run's tickets.
pub async fn lock_and_get_ticket_run(
    conn: &mut PgConnection,
    ticket_id: Uuid,
) -> sqlx::Result<Option<FactoryRun>> {
    if lock_ticket(&mut *conn, ticket_id).await?.is_none() {
        return Ok(None);
    }
    sqlx::query_as(select_run!("WHERE t.id = $1"))
        .bind(ticket_id)
        .fetch_optional(conn)
        .await
}

/// Clears the bells of requests a run's end cancelled. Logged rather than
/// returned: the requests are already closed, which is what matters.
pub async fn clear_request_bells(db: &PgPool, ids: &[Uuid]) {
    for id in ids {
        if let Err(e) =
            resolve_raised_attention(db, &request_dedupe_key(*id), AttentionSource::System).await
        {
            tracing::warn!("[factory] couldn't clear the bell for request {id}: {e}");
        }
    }
}

/// Ends a building run as failed, with every ticket and step it has open:
/// for a failure of its planning, which every ticket needs. False when it had
/// already moved on.
pub async fn fail_run(db: &PgPool, id: Uuid, error: &str) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let Some(cancelled) = fail_run_in(&mut tx, id, error).await? else {
        return Ok(false);
    };
    tx.commit().await?;
    clear_request_bells(db, &cancelled).await;
    Ok(true)
}

/// [`fail_run`] inside the caller's transaction. Returns the requests it
/// cancelled, for [`clear_request_bells`] after commit, or `None` when the
/// run had already moved on.
pub async fn fail_run_in(
    conn: &mut PgConnection,
    id: Uuid,
    error: &str,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let rows = sqlx::query(
        "UPDATE factory_runs
         SET status = 'failed', stage = NULL, error = $2, paused_at = NULL,
             finished_at = now(), updated_at = now()
         WHERE id = $1 AND status = 'building'",
    )
    .bind(id)
    .bind(error)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if rows != 1 {
        return Ok(None);
    }
    end_all_tickets(&mut *conn, id, "failed", Some(error)).await?;
    end_run_steps(&mut *conn, id, StepStatus::Failed, Some(error)).await?;
    let cancelled = cancel_run_requests(&mut *conn, id).await?;
    record_event(conn, id, "failed", Some(error)).await?;
    Ok(Some(cancelled))
}

/// Ends a ticket's build or PR review as failed, with its live step. The
/// run's other tickets carry on. False when the ticket had already moved on.
pub async fn fail_ticket(db: &PgPool, ticket_id: Uuid, error: &str) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    lock_ticket(&mut tx, ticket_id).await?;
    let Some(cancelled) = fail_ticket_in(&mut tx, ticket_id, error).await? else {
        return Ok(false);
    };
    tx.commit().await?;
    clear_request_bells(db, &cancelled).await;
    Ok(true)
}

/// [`fail_ticket`] inside the caller's transaction, under its run lock.
/// Returns the requests it cancelled, for [`clear_request_bells`] after
/// commit, or `None` when the ticket had already moved on.
pub async fn fail_ticket_in(
    conn: &mut PgConnection,
    ticket_id: Uuid,
    error: &str,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let in_progress: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_tickets t JOIN factory_runs f ON f.id = t.run_id
                        WHERE t.id = $1 AND f.status = 'building' AND f.stage IS NULL
                          AND t.status = ANY($2))",
    )
    .bind(ticket_id)
    .bind(IN_PROGRESS.as_slice())
    .fetch_one(&mut *conn)
    .await?;
    if !in_progress {
        return Ok(None);
    }
    let run_id = end_ticket(&mut *conn, ticket_id, "failed", Some(error)).await?;
    end_ticket_step(&mut *conn, ticket_id, StepStatus::Failed, Some(error)).await?;
    let cancelled = cancel_ticket_requests(&mut *conn, ticket_id).await?;
    insert_event(conn, run_id, Some(ticket_id), "failed", Some(error)).await?;
    Ok(Some(cancelled))
}

/// Ends a build step with its PR and sends the ticket to PR review. `summary`
/// is the app's note for a step whose session never reported. False when
/// the ticket had already moved on.
pub async fn finish_build(
    db: &PgPool,
    ticket_id: Uuid,
    pr_number: i32,
    pr_url: Option<&str>,
    summary: Option<&str>,
) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    lock_ticket(&mut tx, ticket_id).await?;
    let Some(cancelled) = finish_build_in(&mut tx, ticket_id, pr_number, pr_url, summary).await?
    else {
        return Ok(false);
    };
    tx.commit().await?;
    clear_request_bells(db, &cancelled).await;
    Ok(true)
}

/// [`finish_build`] inside the caller's transaction, under its run lock.
/// Returns the requests it cancelled, for [`clear_request_bells`] after
/// commit, or `None` when the ticket isn't building. A fix round's report
/// keeps the PR the ticket already has; the caller refuses another.
pub async fn finish_build_in(
    conn: &mut PgConnection,
    ticket_id: Uuid,
    pr_number: i32,
    pr_url: Option<&str>,
    summary: Option<&str>,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let finished: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "UPDATE factory_tickets
         SET status = 'pr_review', status_changed_at = now(), updated_at = now(),
             pr_number = $2, pr_url = COALESCE($3, pr_url)
         WHERE id = $1 AND status = 'build'
           AND (pr_number IS NULL OR pr_number = $2)
         RETURNING run_id, workspace_id",
    )
    .bind(ticket_id)
    .bind(pr_number)
    .bind(pr_url)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((run_id, workspace)) = finished else {
        return Ok(None);
    };
    end_ticket_step(&mut *conn, ticket_id, StepStatus::Done, summary).await?;
    let cancelled = cancel_ticket_requests(&mut *conn, ticket_id).await?;
    // The review step has no session; the tick starts its reviewer. A ticket
    // that lost its build workspace fails there.
    if let Some(workspace) = workspace {
        start_step(
            &mut *conn,
            run_id,
            Some(ticket_id),
            StepKind::PrReview,
            workspace,
        )
        .await?;
    }
    insert_event(conn, run_id, Some(ticket_id), "pr_review", pr_url).await?;
    Ok(Some(cancelled))
}

/// Ends a ticket's PR review as passed: it is `pr_open`, its PR ready for a
/// ship stream. Under the caller's run lock. False when the ticket had
/// already moved on.
pub async fn pass_pr_review_in(conn: &mut PgConnection, ticket_id: Uuid) -> sqlx::Result<bool> {
    let passed: Option<(Uuid, Option<String>)> = sqlx::query_as(
        "UPDATE factory_tickets t
         SET status = 'pr_open', status_changed_at = now(), updated_at = now(),
             (shipped_head_sha, shipped_base_ref) = (
                 SELECT head_sha, base_ref FROM factory_pr_reviews
                 WHERE ticket_id = t.id AND verdict IS NOT NULL
                 ORDER BY created_at DESC, id DESC LIMIT 1)
         WHERE id = $1 AND status = 'pr_review'
         RETURNING run_id, pr_url",
    )
    .bind(ticket_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((run_id, pr_url)) = passed else {
        return Ok(false);
    };
    follow_tickets(&mut *conn, run_id).await?;
    end_ticket_step(&mut *conn, ticket_id, StepStatus::Done, None).await?;
    insert_event(conn, run_id, Some(ticket_id), "pr_open", pr_url.as_deref()).await?;
    Ok(true)
}

/// How a shipping ticket ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShipEnd {
    Merged,
    /// The PR closed unmerged, and the user accepted it.
    Closed,
    /// The user took the PR over.
    HandedOff,
    Failed,
}

impl ShipEnd {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merged => "merged",
            Self::Closed => "closed",
            Self::HandedOff => "handed_off",
            Self::Failed => "failed",
        }
    }
}

/// Ends a shipping (`pr_open`) ticket and cancels its open requests. Under the
/// caller's run lock. Returns the cancelled requests, or `None` when the
/// ticket isn't shipping.
pub async fn end_shipping_in(
    conn: &mut PgConnection,
    ticket_id: Uuid,
    end: ShipEnd,
    error: Option<&str>,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let shipping: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_tickets WHERE id = $1 AND status = 'pr_open')",
    )
    .bind(ticket_id)
    .fetch_one(&mut *conn)
    .await?;
    if !shipping {
        return Ok(None);
    }
    let run_id = end_ticket(&mut *conn, ticket_id, end.as_str(), error).await?;
    let cancelled = cancel_ticket_requests(&mut *conn, ticket_id).await?;
    insert_event(conn, run_id, Some(ticket_id), end.as_str(), error).await?;
    Ok(Some(cancelled))
}

/// Ends a ticket whose PR was merged before its review could read it. Under
/// the caller's run lock. Returns the cancelled requests, or `None` when the
/// ticket isn't in review.
pub async fn end_merged_in_review_in(
    conn: &mut PgConnection,
    ticket_id: Uuid,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let reviewing: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_tickets WHERE id = $1 AND status = 'pr_review')",
    )
    .bind(ticket_id)
    .fetch_one(&mut *conn)
    .await?;
    if !reviewing {
        return Ok(None);
    }
    let merged = ShipEnd::Merged.as_str();
    let run_id = end_ticket(&mut *conn, ticket_id, merged, None).await?;
    end_ticket_step(&mut *conn, ticket_id, StepStatus::Done, None).await?;
    let cancelled = cancel_ticket_requests(&mut *conn, ticket_id).await?;
    insert_event(conn, run_id, Some(ticket_id), merged, None).await?;
    Ok(Some(cancelled))
}

/// Why a ticket can't be built again now.
#[derive(Debug, PartialEq, Eq)]
pub enum RetryRefusal {
    /// It isn't a failed or closed ticket of a run with others.
    NotEnded,
    /// The factory builds as much as it may already.
    Full,
    /// The run ended, and its source has been queued again since.
    QueuedAgain,
}

/// Puts a fresh ticket for the same work in the build queue, in
/// place of one of a several-ticket run's that failed or closed. The old one
/// keeps its steps and PR for the record. The run is building again.
pub async fn replace_ticket_in(
    conn: &mut PgConnection,
    run: &FactoryRun,
) -> sqlx::Result<Result<Uuid, RetryRefusal>> {
    let old = run.tickets.0.iter().find(|t| t.id == run.ticket.id);
    // A run that ended while its work was being split still has the tickets
    // from before, which nobody approved.
    let unfinished_split: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_steps WHERE run_id = $1 AND kind = 'breakdown')
            AND $2::text IS NULL",
    )
    .bind(run.id)
    .bind(run.gate_b_passed_by.as_deref())
    .fetch_one(&mut *conn)
    .await?;
    let can_retry = run.has_many_tickets()
        && !unfinished_split
        && run.status != "cancelled"
        && run.gate_a_passed_by.is_some()
        && old.is_some_and(|t| !t.replaced)
        && matches!(run.ticket.status.as_str(), "failed" | "closed");
    if !can_retry {
        return Ok(Err(RetryRefusal::NotEnded));
    }
    if tickets_in_progress(&mut *conn).await? >= i64::from(MAX_FACTORY_IN_FLIGHT) {
        return Ok(Err(RetryRefusal::Full));
    }
    // A finished run gave its source up, so another may hold it now.
    let source_taken: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_runs f
                        WHERE f.id <> $1
                          AND (f.source_key = $2
                               OR (f.repo_id = $3 AND f.source_kind = $4 AND f.source_number = $5))
                          AND f.status IN ('queued', 'building', 'pr_open'))",
    )
    .bind(run.id)
    .bind(&run.source_key)
    .bind(run.repo_id)
    .bind(&run.source_kind)
    .bind(run.source_number)
    .fetch_one(&mut *conn)
    .await?;
    if source_taken {
        return Ok(Err(RetryRefusal::QueuedAgain));
    }
    sqlx::query("UPDATE factory_tickets SET replaced_at = now(), updated_at = now() WHERE id = $1")
        .bind(run.ticket.id)
        .execute(&mut *conn)
        .await?;
    let ticket_id: Uuid = sqlx::query_scalar(
        "INSERT INTO factory_tickets
            (run_id, position, repo_id, criteria, repo_private, status,
             number, title, scope, depends_on, expected_paths,
             tracker_kind, tracker_number, tracker_url, tracker_tried_at)
         SELECT run_id, (SELECT max(position) + 1 FROM factory_tickets WHERE run_id = $2),
                repo_id, criteria, repo_private, 'build_queued',
                number, title, scope, depends_on, expected_paths,
                tracker_kind, tracker_number, tracker_url, tracker_tried_at
         FROM factory_tickets WHERE id = $1
         RETURNING id",
    )
    .bind(run.ticket.id)
    .bind(run.id)
    .fetch_one(&mut *conn)
    .await?;
    follow_tickets(&mut *conn, run.id).await?;
    // Written once per ended run, so it is taken back until this one ends again.
    sqlx::query("DELETE FROM factory_run_metrics WHERE run_id = $1")
        .bind(run.id)
        .execute(&mut *conn)
        .await?;
    insert_event(conn, run.id, Some(ticket_id), "ticket_queued_again", None).await?;
    Ok(Ok(ticket_id))
}

/// Cancels a queued, building or shipping run and every ticket of it that is
/// still open. Returns those as they were under the lock just before, for the
/// caller to stop their sessions and drop the ship streams the factory opened;
/// their workspaces and PRs stay, for the user. `None` when the run had
/// already finished.
pub async fn cancel_run(db: &PgPool, id: Uuid) -> sqlx::Result<Option<Vec<FactoryRun>>> {
    let mut tx = db.begin().await?;
    if lock_run(&mut tx, id).await?.is_none() {
        return Ok(None);
    }
    let tickets: Vec<FactoryRun> = sqlx::query_as(select_run!(
        "WHERE f.id = $1
           AND t.status NOT IN ('merged', 'closed', 'handed_off', 'failed', 'cancelled')
         ORDER BY t.position"
    ))
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let cancelled = sqlx::query(
        "UPDATE factory_runs
         SET status = 'cancelled', stage = NULL, paused_at = NULL,
             finished_at = now(), updated_at = now()
         WHERE id = $1 AND status IN ('queued', 'building', 'pr_open')",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if cancelled != 1 {
        return Ok(None);
    }
    end_all_tickets(&mut tx, id, "cancelled", None).await?;
    end_run_steps(&mut tx, id, StepStatus::Cancelled, None).await?;
    let requests = cancel_run_requests(&mut tx, id).await?;
    record_event(&mut *tx, id, "cancelled", None).await?;
    tx.commit().await?;
    clear_request_bells(db, &requests).await;
    Ok(Some(tickets))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

/// Swaps a queued run with its neighbour in the same priority. False when
/// the run isn't queued or is already at that end.
pub async fn move_run(db: &PgPool, id: Uuid, direction: Direction) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let me: Option<(i32, f64)> = sqlx::query_as(
        "SELECT priority, position FROM factory_runs
         WHERE id = $1 AND status = 'queued' FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((priority, position)) = me else {
        return Ok(false);
    };
    let neighbour_sql = match direction {
        Direction::Up => {
            "SELECT id, position FROM factory_runs
             WHERE status = 'queued' AND priority = $1 AND position < $2
             ORDER BY position DESC LIMIT 1 FOR UPDATE"
        }
        Direction::Down => {
            "SELECT id, position FROM factory_runs
             WHERE status = 'queued' AND priority = $1 AND position > $2
             ORDER BY position LIMIT 1 FOR UPDATE"
        }
    };
    let neighbour: Option<(Uuid, f64)> = sqlx::query_as(neighbour_sql)
        .bind(priority)
        .bind(position)
        .fetch_optional(&mut *tx)
        .await?;
    let Some((other, other_position)) = neighbour else {
        return Ok(false);
    };
    for (run, new_position) in [(id, other_position), (other, position)] {
        sqlx::query("UPDATE factory_runs SET position = $2, updated_at = now() WHERE id = $1")
            .bind(run)
            .bind(new_position)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// What the engine needs to know about the workspace of a building run's
/// planning, or of one of its tickets.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct BuildProgress {
    pub run_id: Uuid,
    /// The ticket being built or reviewed; `None` while the run is planned.
    pub ticket_id: Option<Uuid>,
    /// Where the run is ([`Stage`]).
    pub stage: Option<String>,
    /// The workspace of the run's stage: the planning workspace during
    /// refine, the build's workspace after.
    pub workspace_id: Option<Uuid>,
    pub workspace_status: Option<String>,
    pub workspace_error: Option<String>,
    /// Only ever the build workspace's: the factory never reads a PR from
    /// the planning workspace.
    pub pr_number: Option<i32>,
    pub pr_url: Option<String>,
    /// When the live step last started running, else when the stage began.
    pub started_at: Option<Timestamp>,
    /// The live step's status: running, waiting (held for the user), or
    /// `None` before the workspace exists or between steps.
    pub step_status: Option<StepStatus>,
    /// Turns the session ended without reporting since it last reported or
    /// was answered.
    pub unreported_turns: i32,
    /// The planning, or the ticket, has an open request, such as the one for
    /// a vague ticket that holds a run between refine steps.
    pub open_request: bool,
    /// The user paused the run.
    pub paused: bool,
}

impl BuildProgress {
    pub fn stage(&self) -> Option<Stage> {
        self.stage.as_deref().and_then(Stage::parse)
    }

    /// Held for the user: its step waits on them, or it has no live step and
    /// waits on a request. The time limit doesn't run while the user is the
    /// one being waited on.
    pub fn held_for_user(&self) -> bool {
        match self.step_status {
            Some(StepStatus::Waiting) => true,
            None => self.open_request,
            Some(_) => false,
        }
    }
}

/// Every building run still being planned, and every ticket being built or
/// reviewed, each with its workspace and that workspace's status, its live
/// step, and for a ticket the lowest-numbered PR linked to its build
/// workspace for its repo; once the ticket has a PR, only that one. A PR the
/// user dismissed doesn't count.
pub async fn building_progress(db: &PgPool) -> sqlx::Result<Vec<BuildProgress>> {
    sqlx::query_as(
        "SELECT f.id AS run_id, t.id AS ticket_id, COALESCE(f.stage, t.status) AS stage,
                sw.workspace_id,
                w.status::text AS workspace_status, w.error AS workspace_error,
                pr.pr_number, pr.pr_url,
                COALESCE(s.running_since,
                         CASE WHEN f.stage IS NULL THEN t.status_changed_at
                              ELSE f.stage_changed_at END,
                         f.started_at) AS started_at,
                s.status AS step_status,
                COALESCE(s.unreported_turns, 0) AS unreported_turns,
                EXISTS (SELECT 1 FROM factory_requests q
                        WHERE q.run_id = f.id AND q.status = 'open'
                          AND q.ticket_id IS NOT DISTINCT FROM t.id) AS open_request,
                f.paused_at IS NOT NULL AS paused
         FROM factory_runs f
         LEFT JOIN factory_tickets t
            ON t.run_id = f.id AND f.stage IS NULL AND t.status = ANY($1)
         CROSS JOIN LATERAL (
            SELECT CASE WHEN f.stage IN ('refine', 'criteria_review', 'breakdown', 'breakdown_review')
                        THEN f.planning_workspace_id
                        ELSE t.workspace_id END AS workspace_id
         ) sw
         LEFT JOIN workspaces w ON w.id = sw.workspace_id
         LEFT JOIN factory_steps s
            ON s.run_id = f.id AND s.status IN ('running', 'waiting')
           AND s.ticket_id IS NOT DISTINCT FROM t.id
         LEFT JOIN LATERAL (
            SELECT p.pr_number, p.pr_url
            FROM workspace_repo_pr p
            JOIN workspace_repos wr ON wr.id = p.workspace_repo_id
            WHERE wr.workspace_id = t.workspace_id
              AND wr.repo_id = t.repo_id
              AND NOT p.dismissed
              AND (t.pr_number IS NULL OR p.pr_number = t.pr_number)
              -- On the app identity the engine opens the PR itself, so a PR
              -- the builder linked never finishes the build.
              AND t.github_identity IS DISTINCT FROM 'app'
            ORDER BY p.pr_number
            LIMIT 1
         ) pr ON true
         WHERE f.status = 'building' AND (f.stage IS NOT NULL OR t.id IS NOT NULL)",
    )
    .bind(IN_PROGRESS.as_slice())
    .fetch_all(db)
    .await
}

/// Pauses a queued or building run, or resumes a paused one, which may have
/// gone on to ship. Resuming gives a running step and a ship stream's stall
/// limit a fresh clock, as an answer does, so the pause counts toward
/// neither. False when the run is unknown or finished, when a pause finds it
/// only shipping, or when it is already paused or running as asked.
pub async fn set_paused(db: &PgPool, id: Uuid, paused: bool) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    if lock_run(&mut tx, id).await?.is_none() {
        return Ok(false);
    }
    let changed = sqlx::query(
        "UPDATE factory_runs
         SET paused_at = CASE WHEN $2 THEN now() END, updated_at = now()
         WHERE id = $1
           AND (status IN ('queued', 'building') OR (status = 'pr_open' AND NOT $2))
           AND (paused_at IS NULL) = $2",
    )
    .bind(id)
    .bind(paused)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if !changed {
        return Ok(false);
    }
    if !paused {
        sqlx::query(
            "UPDATE factory_steps SET running_since = now(), updated_at = now()
             WHERE run_id = $1 AND status = 'running'",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE factory_tickets SET ship_stage_changed_at = now(), updated_at = now()
             WHERE run_id = $1 AND status = 'pr_open' AND ship_stage_changed_at IS NOT NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    record_event(
        &mut *tx,
        id,
        if paused { "paused" } else { "resumed" },
        None,
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_ends_only_when_its_tickets_have_and_as_the_worst_of_them() {
        for (tickets, run) in [
            (&["merged", "build"][..], "building"),
            (&["failed", "waiting"], "building"),
            (&["failed", "pr_open"], "pr_open"),
            (&["merged", "closed", "failed"], "failed"),
            (&["merged", "closed"], "closed"),
            (&["merged", "handed_off"], "handed_off"),
            (&["merged", "merged"], "merged"),
        ] {
            let of: Vec<String> = tickets.iter().map(|t| t.to_string()).collect();
            assert_eq!(status_from_tickets(&of), run, "{tickets:?}");
        }
    }

    #[test]
    fn only_a_runs_first_ticket_builds_under_the_runs_id() {
        let mut run = FactoryRun::for_tests();
        run.ticket.id = Uuid::new_v4();
        assert_eq!(run.build_key(), run.id);
        run.ticket.position = 1;
        assert_eq!(run.build_key(), run.ticket.id);
    }
}
