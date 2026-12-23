//! The factory's rows: runs and their events. A run's status changes here
//! together with its live step's (`steps.rs`), in one transaction.

use std::collections::HashMap;

use serde::Serialize;
use sqlx::types::Json;
use sqlx::{PgConnection, PgExecutor, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::criteria_review::{CriteriaReview, reviews_for_runs};
use super::pr_review::{PrReview, pr_reviews_for_runs};
use super::requests::{cancel_open_requests, request_dedupe_key, ticket_label};
use super::steps::{
    FactoryStep, RefineVerdict, StepKind, StepStatus, end_live_step, lock_run, start_step,
    steps_for_runs,
};
use crate::factory_lines::{
    FactoryLine, InFlight, InFlightMode, MAX_FACTORY_IN_FLIGHT, MAX_LINE_IN_FLIGHT,
    WARN_MAX_IN_FLIGHT,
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
    /// `queued`, `building` or `pr_open`. Past gate A it follows the ticket's
    /// own ([`FactoryTicket::status`]); both change in one transaction.
    pub status: String,
    /// Where a building run is: `refine`, `criteria_review`, `gate_a`,
    /// `build_queued`, `build` or `pr_review` ([`Stage`]). Null outside
    /// `building`. The run stores the first three; the rest are its ticket's
    /// status.
    #[sqlx(rename = "current_stage")]
    pub stage: Option<String>,
    /// Where the planner reads the repo. It makes no PRs.
    pub planning_workspace_id: Option<Uuid>,
    /// The acceptance criteria refine wrote, the planner's words.
    pub criteria: Option<Json<Vec<String>>>,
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
    /// Who let the criteria through gate A ([`GateAPassedBy`]); `None` until
    /// they passed it.
    pub gate_a_passed_by: Option<String>,
    pub priority: i32,
    pub position: f64,
    /// The run's one ticket. Its fields sit beside the run's in the API.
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
    /// How far the run's sessions have read the user's notes (`notes.rs`).
    #[serde(skip)]
    pub notes_read_through: Option<Timestamp>,
    pub error: Option<String>,
    pub created_at: Timestamp,
    pub started_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    /// When the run or its ticket last changed.
    #[sqlx(rename = "last_updated_at")]
    pub updated_at: Timestamp,
    /// Filled by [`list_runs`]; empty elsewhere.
    #[sqlx(skip)]
    pub tickets: Vec<TicketSummary>,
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
    /// `waiting` until the run passes gate A, then `build_queued`, `build`,
    /// `pr_review` and `pr_open`, and last how it ended, in the run's words.
    #[sqlx(rename = "ticket_status")]
    #[serde(skip)]
    pub status: String,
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

/// A ticket as the run's `tickets` list shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TicketSummary {
    pub id: Uuid,
    pub repo_id: Uuid,
    pub repo_owner: String,
    pub repo_name: String,
    /// [`FactoryTicket::status`].
    pub status: String,
    pub workspace_id: Option<Uuid>,
    pub pr_number: Option<i32>,
    pub pr_url: Option<String>,
    pub ship_stage: Option<String>,
}

impl From<&FactoryTicket> for TicketSummary {
    fn from(ticket: &FactoryTicket) -> Self {
        Self {
            id: ticket.id,
            repo_id: ticket.repo_id,
            repo_owner: ticket.repo_owner.clone(),
            repo_name: ticket.repo_name.clone(),
            status: ticket.status.clone(),
            workspace_id: ticket.workspace_id,
            pr_number: ticket.pr_number,
            pr_url: ticket.pr_url.clone(),
            ship_stage: ticket.ship_stage.clone(),
        }
    }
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

    pub fn criteria(&self) -> &[String] {
        self.criteria.as_ref().map_or(&[], |c| c.0.as_slice())
    }

    pub fn gate_a_passed_by(&self) -> Option<GateAPassedBy> {
        self.gate_a_passed_by
            .as_deref()
            .and_then(GateAPassedBy::parse)
    }

    /// The ticket as titles and the assistant's tools name it
    /// ([`ticket_label`]).
    pub fn ticket_label(&self) -> String {
        ticket_label(
            &self.repo_owner,
            &self.repo_name,
            self.source_number,
            self.id,
        )
    }

    /// The ticket as a planner's, checker's or reviewer's prompt names it.
    pub fn ticket_name(&self) -> String {
        if self.shaping_run_id.is_some() {
            return format!(
                "a requirements doc that may cover several repos. This run is only the part its \
                 criteria name, in {}/{}: other repos' parts are built separately, so they \
                 aren't missing here",
                self.repo_owner, self.repo_name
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
            criteria: None,
            refine_verdict: None,
            refine_notes: None,
            too_big: false,
            shaping_run_id: None,
            criteria_accepted: false,
            gate_a_passed_by: None,
            priority: 0,
            position: 1.0,
            ticket: FactoryTicket {
                id: Uuid::nil(),
                repo_id: Uuid::nil(),
                repo_owner: "o".into(),
                repo_name: "r".into(),
                status: "build".into(),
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
            tickets: Vec::new(),
            open_request_purpose: None,
            criteria_reviews: Vec::new(),
            pr_reviews: Vec::new(),
            steps: Vec::new(),
        }
    }
}

/// Where a building run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// The planner is writing the criteria.
    Refine,
    /// The criteria checker reviews the criteria.
    CriteriaReview,
    /// The criteria wait for the user's approval.
    GateA,
    /// Approved; the next tick starts the build. A separate stage so only
    /// one tick can claim the start ([`claim_build_start`]).
    BuildQueued,
    /// The builder works, first on the PR and then on any fixes.
    Build,
    /// The PR reviewer reviews the PR against the criteria.
    PrReview,
}

impl Stage {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "refine" => Some(Self::Refine),
            "criteria_review" => Some(Self::CriteriaReview),
            "gate_a" => Some(Self::GateA),
            "build_queued" => Some(Self::BuildQueued),
            "build" => Some(Self::Build),
            "pr_review" => Some(Self::PrReview),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Refine => "refine",
            Self::CriteriaReview => "criteria_review",
            Self::GateA => "gate_a",
            Self::BuildQueued => "build_queued",
            Self::Build => "build",
            Self::PrReview => "pr_review",
        }
    }

    /// Whether the stage is the ticket's status rather than the run's own
    /// `stage`.
    fn on_ticket(self) -> bool {
        matches!(self, Self::BuildQueued | Self::Build | Self::PrReview)
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryEvent {
    pub id: Uuid,
    pub run_id: Uuid,
    pub kind: String,
    pub detail: Option<String>,
    pub created_at: Timestamp,
}

macro_rules! select_run {
    ($rest:literal) => {
        concat!(
            "SELECT f.*, r.owner AS repo_owner, r.repo AS repo_name,
                    f.line_config->>'name' AS line_name,
                    COALESCE(f.stage,
                             CASE WHEN t.status IN ('build_queued', 'build', 'pr_review')
                                  THEN t.status END) AS current_stage,
                    GREATEST(f.updated_at, t.updated_at) AS last_updated_at,
                    t.id AS ticket_id, t.repo_id AS ticket_repo_id,
                    tr.owner AS ticket_repo_owner, tr.repo AS ticket_repo_name,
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
    /// The criteria the user accepted with that plan.
    pub accepted: Option<&'a [String]>,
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
             source_url, priority, line_id, line_config, repo_private,
             queued_by, awaiting_confirm, source_author, source_opened_at,
             source_edited_at, source_key, shaping_run_id, criteria, criteria_accepted, position)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
            $17, $18, $19,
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
    .bind(run.repo_private)
    .bind(if run.fed.is_some() { "feeder" } else { "user" })
    .bind(run.fed.is_some() && run.line.confirm_fed)
    .bind(run.fed.map(|f| f.author))
    .bind(run.fed.and_then(|f| f.opened_at))
    .bind(run.fed.and_then(|f| f.edited_at))
    .bind(run.source_key)
    .bind(run.shaping_run_id)
    .bind(run.accepted.map(Json))
    .bind(run.accepted.is_some())
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(id) = id {
        sqlx::query("INSERT INTO factory_tickets (run_id, repo_id) VALUES ($1, $2)")
            .bind(id)
            .bind(run.repo_id)
            .execute(&mut *conn)
            .await?;
        record_event(&mut *conn, id, "queued", None).await?;
    }
    Ok(id)
}

pub async fn get_run(db: &PgPool, id: Uuid) -> sqlx::Result<Option<FactoryRun>> {
    sqlx::query_as(select_run!("WHERE f.id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
}

/// Every shipping (`pr_open`) run that rides a ship stream, for the tick to
/// follow. App-identity runs have none: the engine merges them once the user
/// approves ([`follow_app_prs`]).
///
/// [`follow_app_prs`]: super::app_identity::approve::follow_app_prs
pub async fn shipping_runs(db: &PgPool) -> sqlx::Result<Vec<FactoryRun>> {
    sqlx::query_as(select_run!(
        "WHERE t.status = 'pr_open' AND t.github_identity IS DISTINCT FROM 'app'"
    ))
    .fetch_all(db)
    .await
}

/// Live runs in the order they run (building first, then shipping, then the
/// queue in `claim_next`'s order), then the most recent finished ones.
pub async fn list_runs(db: &PgPool, finished_limit: i64) -> sqlx::Result<Vec<FactoryRun>> {
    let mut live: Vec<FactoryRun> = sqlx::query_as(select_run!(
        "WHERE f.status IN ('building', 'pr_open', 'queued')
         ORDER BY CASE f.status WHEN 'building' THEN 0 WHEN 'pr_open' THEN 1 ELSE 2 END,
                  f.priority DESC, f.position, f.id"
    ))
    .fetch_all(db)
    .await?;
    let finished: Vec<FactoryRun> = sqlx::query_as(select_run!(
        "WHERE f.status NOT IN ('building', 'pr_open', 'queued')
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
    let mut open: HashMap<Uuid, String> = sqlx::query_as(
        "SELECT run_id, purpose FROM factory_requests
         WHERE run_id = ANY($1) AND status = 'open' AND purpose IS NOT NULL",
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
        run.tickets = vec![TicketSummary::from(&run.ticket)];
        run.steps = steps.remove(&run.id).unwrap_or_default();
        run.open_request_purpose = open.remove(&run.id);
        run.criteria_reviews = reviews.remove(&run.id).unwrap_or_default();
        run.pr_reviews = pr_reviews.remove(&run.id).unwrap_or_default();
    }
    Ok(())
}

pub async fn list_events(db: &PgPool, run_id: Uuid) -> sqlx::Result<Vec<FactoryEvent>> {
    sqlx::query_as("SELECT * FROM factory_events WHERE run_id = $1 ORDER BY created_at, id")
        .bind(run_id)
        .fetch_all(db)
        .await
}

pub async fn record_event<'e>(
    db: impl PgExecutor<'e>,
    run_id: Uuid,
    kind: &str,
    detail: Option<&str>,
) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO factory_events (run_id, kind, detail) VALUES ($1, $2, $3)")
        .bind(run_id)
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
/// full ([`admission_cap`]) is passed over for the next. Nothing starts while
/// [`MAX_FACTORY_IN_FLIGHT`] runs are building.
pub async fn claim_next(db: &PgPool, lines: &[FactoryLine]) -> sqlx::Result<Option<FactoryRun>> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CLAIM_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    // Keyed by line id; `None` counts runs queued before lines existed.
    let building: HashMap<Option<String>, i64> = sqlx::query_as::<_, (Option<String>, i64)>(
        "SELECT line_id, COUNT(*) FROM factory_runs WHERE status = 'building' GROUP BY line_id",
    )
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();
    if building.values().sum::<i64>() >= i64::from(MAX_FACTORY_IN_FLIGHT) {
        return Ok(None);
    }
    let queued: Vec<(Uuid, Option<String>, Option<serde_json::Value>)> = sqlx::query_as(
        // A paused run, or a fed one waiting for the user to start it, is
        // passed over, so it holds up neither its line nor the queue.
        "SELECT id, line_id, line_config FROM factory_runs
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
    for (id, line_id, snapshot) in queued {
        let cap = admission_cap(lines, line_id.as_deref(), snapshot.as_ref());
        let in_flight = building.get(&line_id).copied().unwrap_or(0);
        if in_flight >= i64::from(cap) {
            continue;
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

/// Records the workspace a building run got and starts its build step,
/// bound to the workspace's agent terminal. False when the run was cancelled
/// while the workspace was being created.
pub async fn set_workspace(db: &PgPool, id: Uuid, workspace_id: Uuid) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    lock_run(&mut tx, id).await?;
    let ticket: Option<Uuid> = sqlx::query_scalar(
        "UPDATE factory_tickets SET workspace_id = $2, updated_at = now()
         WHERE run_id = $1 AND status = 'build' RETURNING id",
    )
    .bind(id)
    .bind(workspace_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(ticket) = ticket else {
        return Ok(false);
    };
    start_step(&mut tx, id, Some(ticket), StepKind::Build, workspace_id).await?;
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

/// Moves a building run from one stage to the next, under the caller's run
/// lock. False when it isn't building in `from`.
pub async fn set_stage(
    conn: &mut PgConnection,
    id: Uuid,
    from: Stage,
    to: Stage,
) -> sqlx::Result<bool> {
    let moved = if from.on_ticket() {
        set_ticket_status(&mut *conn, id, from.as_str(), to.as_str()).await?
    } else {
        let left = sqlx::query(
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
        left && (!to.on_ticket()
            || set_ticket_status(&mut *conn, id, "waiting", to.as_str()).await?)
    };
    if moved {
        record_event(&mut *conn, id, to.as_str(), None).await?;
    }
    Ok(moved)
}

/// Moves the run's ticket from one status to another. False when it isn't
/// in `from`.
async fn set_ticket_status(
    conn: &mut PgConnection,
    run_id: Uuid,
    from: &str,
    to: &str,
) -> sqlx::Result<bool> {
    let rows = sqlx::query(
        "UPDATE factory_tickets SET status = $3, status_changed_at = now(), updated_at = now()
         WHERE run_id = $1 AND status = $2",
    )
    .bind(run_id)
    .bind(from)
    .bind(to)
    .execute(conn)
    .await?
    .rows_affected();
    Ok(rows == 1)
}

/// Ends the run's ticket the way its run ended.
async fn end_ticket(conn: &mut PgConnection, run_id: Uuid, status: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_tickets SET status = $2, status_changed_at = now(), updated_at = now()
         WHERE run_id = $1",
    )
    .bind(run_id)
    .bind(status)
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
        sqlx::query(
            "UPDATE factory_runs SET status = 'building', updated_at = now() WHERE id = $1",
        )
        .bind(run.id)
        .execute(conn)
        .await?;
    }
    Ok(reopened)
}

/// What refine decided: the planner's verdict, criteria and notes. Stored on
/// the run, and carried into gate A.
pub struct RefineResult<'a> {
    pub verdict: RefineVerdict,
    pub criteria: &'a [String],
    pub notes: Option<&'a str>,
}

impl<'a> RefineResult<'a> {
    /// What the run's last refine stored. `None` before refine reported.
    pub fn of_run(run: &'a FactoryRun) -> Option<Self> {
        Some(Self {
            verdict: RefineVerdict::parse(run.refine_verdict.as_deref()?)?,
            criteria: run.criteria(),
            notes: run.refine_notes.as_deref(),
        })
    }
}

/// Stores what refine decided, under the caller's run lock.
pub async fn record_refine_result(
    conn: &mut PgConnection,
    id: Uuid,
    result: &RefineResult<'_>,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE factory_runs
         SET refine_verdict = $2, criteria = $3, refine_notes = $4, too_big = $5,
             updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .bind(result.verdict.as_str())
    .bind((!result.criteria.is_empty()).then_some(Json(result.criteria)))
    .bind(result.notes)
    .bind(result.verdict == RefineVerdict::TooBig)
    .execute(conn)
    .await?;
    Ok(())
}

/// Who let a run's criteria through gate A.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateAPassedBy {
    /// The user approved them.
    User,
    /// The line's `gateA` is auto and the checker didn't run.
    Auto,
    /// The line's `gateA` is auto and the checker passed them.
    AutoAfterChecker,
}

impl GateAPassedBy {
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

/// Moves a run at gate A (or one passing it on its own) to the build queue
/// and records who let it through, under the caller's run lock. False when
/// it isn't building in `from`.
pub async fn pass_gate_a(
    conn: &mut PgConnection,
    id: Uuid,
    from: Stage,
    by: GateAPassedBy,
) -> sqlx::Result<bool> {
    if !set_stage(&mut *conn, id, from, Stage::BuildQueued).await? {
        return Ok(false);
    }
    sqlx::query("UPDATE factory_runs SET gate_a_passed_by = $2 WHERE id = $1")
        .bind(id)
        .bind(by.as_str())
        .execute(conn)
        .await?;
    Ok(true)
}

/// Claims the start of one approved build, moving it from `build_queued` to
/// `build`, so two ticks can't both create its workspace. The run is locked
/// too, so a build can't start on one that is being paused.
pub async fn claim_build_start(db: &PgPool) -> sqlx::Result<Option<FactoryRun>> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "UPDATE factory_tickets SET status = 'build', status_changed_at = now(), updated_at = now()
         WHERE id = (
            SELECT t.id FROM factory_tickets t JOIN factory_runs f ON f.id = t.run_id
            WHERE t.status = 'build_queued' AND f.paused_at IS NULL
            ORDER BY t.status_changed_at, t.id
            LIMIT 1 FOR UPDATE OF f, t SKIP LOCKED)
         RETURNING run_id",
    )
    .fetch_optional(db)
    .await?;
    match id {
        Some(id) => get_run(db, id).await,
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
    sqlx::query_as(select_run!("WHERE f.id = $1"))
        .bind(id)
        .fetch_optional(conn)
        .await
}

/// Moves a building run to `status`, ending its live step the same way and
/// cancelling its open requests. False when the run had already moved on.
/// Returns the cancelled requests so their bells can be cleared after commit.
async fn end_building_run(
    conn: &mut PgConnection,
    id: Uuid,
    status: &str,
    step_status: StepStatus,
    step_summary: Option<&str>,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let rows = sqlx::query(
        "UPDATE factory_runs SET status = $2, stage = NULL, finished_at = now(), updated_at = now()
         WHERE id = $1 AND status = 'building'",
    )
    .bind(id)
    .bind(status)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if rows != 1 {
        return Ok(None);
    }
    end_ticket(&mut *conn, id, status).await?;
    end_live_step(&mut *conn, id, step_status, step_summary).await?;
    Ok(Some(cancel_open_requests(conn, id).await?))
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

/// Ends a building run as failed, with its live step. False when it had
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
    let Some(cancelled) =
        end_building_run(conn, id, "failed", StepStatus::Failed, Some(error)).await?
    else {
        return Ok(None);
    };
    sqlx::query("UPDATE factory_runs SET error = $2 WHERE id = $1")
        .bind(id)
        .bind(error)
        .execute(&mut *conn)
        .await?;
    record_event(&mut *conn, id, "failed", Some(error)).await?;
    Ok(Some(cancelled))
}

/// Ends a build step with its PR and sends the run to PR review. `summary`
/// is the app's note for a step whose session never reported. False when
/// the run had already moved on.
pub async fn finish_build(
    db: &PgPool,
    id: Uuid,
    pr_number: i32,
    pr_url: Option<&str>,
    summary: Option<&str>,
) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    lock_run(&mut tx, id).await?;
    let Some(cancelled) = finish_build_in(&mut tx, id, pr_number, pr_url, summary).await? else {
        return Ok(false);
    };
    tx.commit().await?;
    clear_request_bells(db, &cancelled).await;
    Ok(true)
}

/// [`finish_build`] inside the caller's transaction, under its run lock.
/// Returns the requests it cancelled, for [`clear_request_bells`] after
/// commit, or `None` when the run isn't building. A fix round's report
/// keeps the PR the run already has; the caller refuses another.
pub async fn finish_build_in(
    conn: &mut PgConnection,
    id: Uuid,
    pr_number: i32,
    pr_url: Option<&str>,
    summary: Option<&str>,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let finished: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "UPDATE factory_tickets
         SET status = 'pr_review', status_changed_at = now(), updated_at = now(),
             pr_number = $2, pr_url = COALESCE($3, pr_url)
         WHERE run_id = $1 AND status = 'build'
           AND (pr_number IS NULL OR pr_number = $2)
         RETURNING id, workspace_id",
    )
    .bind(id)
    .bind(pr_number)
    .bind(pr_url)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((ticket, workspace)) = finished else {
        return Ok(None);
    };
    end_live_step(&mut *conn, id, StepStatus::Done, summary).await?;
    let cancelled = cancel_open_requests(&mut *conn, id).await?;
    // The review step has no session; the tick starts its reviewer. A run
    // that lost its build workspace fails there.
    if let Some(workspace) = workspace {
        start_step(&mut *conn, id, Some(ticket), StepKind::PrReview, workspace).await?;
    }
    record_event(&mut *conn, id, "pr_review", pr_url).await?;
    Ok(Some(cancelled))
}

/// Ends a building run's PR review as passed: the run is `pr_open`, its PR
/// ready for a ship stream. Under the caller's run lock. False when the run
/// had already moved on.
pub async fn pass_pr_review_in(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<bool> {
    let passed: Option<Option<String>> = sqlx::query_scalar(
        "UPDATE factory_tickets t
         SET status = 'pr_open', status_changed_at = now(), updated_at = now(),
             (shipped_head_sha, shipped_base_ref) = (
                 SELECT head_sha, base_ref FROM factory_pr_reviews
                 WHERE ticket_id = t.id AND verdict IS NOT NULL
                 ORDER BY created_at DESC, id DESC LIMIT 1)
         WHERE run_id = $1 AND status = 'pr_review'
         RETURNING pr_url",
    )
    .bind(id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(pr_url) = passed else {
        return Ok(false);
    };
    // Shipping runs can't be paused or resumed, so a pause can't carry into
    // pr_open and hold its requests there.
    sqlx::query(
        "UPDATE factory_runs SET status = 'pr_open', paused_at = NULL, updated_at = now()
         WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *conn)
    .await?;
    end_live_step(&mut *conn, id, StepStatus::Done, None).await?;
    record_event(&mut *conn, id, "pr_open", pr_url.as_deref()).await?;
    Ok(true)
}

/// How a shipping run ended.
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

/// Ends a shipping (`pr_open`) run and cancels its open requests. Under the
/// caller's run lock. Returns the cancelled requests, or `None` when the run
/// isn't shipping.
pub async fn end_shipping_run_in(
    conn: &mut PgConnection,
    id: Uuid,
    end: ShipEnd,
    error: Option<&str>,
) -> sqlx::Result<Option<Vec<Uuid>>> {
    let rows = sqlx::query(
        "UPDATE factory_runs
         SET status = $2, error = COALESCE($3, error), finished_at = now(), updated_at = now()
         WHERE id = $1 AND status = 'pr_open'",
    )
    .bind(id)
    .bind(end.as_str())
    .bind(error)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if rows != 1 {
        return Ok(None);
    }
    end_ticket(&mut *conn, id, end.as_str()).await?;
    let cancelled = cancel_open_requests(&mut *conn, id).await?;
    record_event(&mut *conn, id, end.as_str(), error).await?;
    Ok(Some(cancelled))
}

/// A run `cancel_run` cancelled.
pub struct Cancelled {
    /// The workspace of a run that was building, whose session the caller
    /// stops. The workspace itself stays, for the user to look at or archive.
    pub workspace_id: Option<Uuid>,
    /// The planner's workspace, whose session the caller stops. The engine
    /// archives it ([`planning_workspaces_to_archive`]).
    pub planning_workspace_id: Option<Uuid>,
    /// The ship stream the factory opened for a run that was shipping, which
    /// the caller drops. `None` for a stream it took over, which stays.
    /// The PR itself is left alone.
    pub owned_stream_id: Option<Uuid>,
    /// The run as it was under the lock, just before it was cancelled: what
    /// the caller reads an app run's approval from.
    pub run: FactoryRun,
}

/// Cancels a queued, building or shipping run. `None` when the run had
/// already finished.
pub async fn cancel_run(db: &PgPool, id: Uuid) -> sqlx::Result<Option<Cancelled>> {
    let mut tx = db.begin().await?;
    let Some(run) = lock_and_get_run(&mut tx, id).await? else {
        return Ok(None);
    };
    let cancelled = sqlx::query(
        "UPDATE factory_runs
         SET status = 'cancelled', stage = NULL, finished_at = now(), updated_at = now()
         WHERE id = $1 AND status IN ('queued', 'building', 'pr_open')",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if cancelled != 1 {
        return Ok(None);
    }
    end_ticket(&mut tx, id, "cancelled").await?;
    end_live_step(&mut tx, id, StepStatus::Cancelled, None).await?;
    let requests = cancel_open_requests(&mut tx, id).await?;
    record_event(&mut *tx, id, "cancelled", None).await?;
    tx.commit().await?;
    clear_request_bells(db, &requests).await;
    Ok(Some(Cancelled {
        workspace_id: run.ticket.workspace_id,
        planning_workspace_id: run.planning_workspace_id,
        owned_stream_id: run
            .ticket
            .work_stream_id
            .filter(|_| run.ticket.work_stream_owned),
        run,
    }))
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

/// What the engine needs to know about a building run's workspace.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct BuildProgress {
    pub run_id: Uuid,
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
    /// The run has an open request, such as the one for a vague ticket that
    /// holds a run between refine steps.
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

/// Every building run, with its stage's workspace and that workspace's
/// status, its live step and the lowest-numbered PR linked to its build
/// workspace for the run's repo; once the run has a PR, only that one. A PR
/// the user dismissed doesn't count.
pub async fn building_progress(db: &PgPool) -> sqlx::Result<Vec<BuildProgress>> {
    sqlx::query_as(
        "SELECT f.id AS run_id, COALESCE(f.stage, t.status) AS stage, sw.workspace_id,
                w.status::text AS workspace_status, w.error AS workspace_error,
                pr.pr_number, pr.pr_url,
                COALESCE(s.running_since,
                         CASE WHEN f.stage IS NULL THEN t.status_changed_at
                              ELSE f.stage_changed_at END,
                         f.started_at) AS started_at,
                s.status AS step_status,
                COALESCE(s.unreported_turns, 0) AS unreported_turns,
                EXISTS (SELECT 1 FROM factory_requests q
                        WHERE q.run_id = f.id AND q.status = 'open') AS open_request,
                f.paused_at IS NOT NULL AS paused
         FROM factory_runs f
         JOIN factory_tickets t ON t.run_id = f.id
         CROSS JOIN LATERAL (
            SELECT CASE WHEN f.stage IN ('refine', 'criteria_review') THEN f.planning_workspace_id
                        ELSE t.workspace_id END AS workspace_id
         ) sw
         LEFT JOIN workspaces w ON w.id = sw.workspace_id
         LEFT JOIN factory_steps s
            ON s.run_id = f.id AND s.status IN ('running', 'waiting')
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
         WHERE f.status = 'building'",
    )
    .fetch_all(db)
    .await
}

/// Pauses or resumes a queued or building run. Resuming gives a running step
/// a fresh clock, as an answer does, so the pause doesn't count toward its
/// time limit. False when the run is unknown, finished or shipping, or
/// already paused or running as asked.
pub async fn set_paused(db: &PgPool, id: Uuid, paused: bool) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    if lock_run(&mut tx, id).await?.is_none() {
        return Ok(false);
    }
    let changed = sqlx::query(
        "UPDATE factory_runs
         SET paused_at = CASE WHEN $2 THEN now() END, updated_at = now()
         WHERE id = $1 AND status IN ('queued', 'building')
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
