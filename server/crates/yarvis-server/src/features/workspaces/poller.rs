//! Background poller that keeps each active workspace repo's PR and checks
//! cache (`workspace_repo_pr`) fresh from its provider. The UI reads the cached
//! rows (through `get_workspace`) and never calls a provider on render. A
//! repo's provider comes from its clone URL, so GitHub and Azure DevOps repos
//! are both refreshed in one cycle.
//!
//! A workspace repo can have many PRs: one per layer of a stack, several on one
//! branch over time, or ones linked by number. A cycle has two kinds of read.
//! Branch searches (the repo's own branch and those of worktrees an agent
//! added) find new PRs; they run on a fast timer only while their workspace is
//! on screen. Every known, unmerged PR is re-read by number on a slow timer
//! whether or not anyone is looking, so every badge stays current. GitHub reads
//! are batched GraphQL queries. The workspace routes record which reads the UI
//! made. Views are tracked in memory per process, so a named instance's UI
//! doesn't trigger polling in the main instance.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, SubsecRound, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::azure::{AzureBranchPr, AzureDevOpsClient, AzureRef, ClientError as AzureError};
use yarvis_forge::github::{
    BranchRef, ClientError as GithubClientError, FailureReason, GithubClient, POLL_BATCH_SIZE,
    PolledPr, PrNumberRef, summarize_check_items,
};
use yarvis_forge::types::pr::{ChecksSummary, ReviewDecision};
use yarvis_llm::error::redact_secrets;

use super::service::{CheckRollup, Repo, RepoRemote, WorkspaceRepo, get_repo, parse_repo_remote};
use crate::AppState;
use crate::features::work_streams::service::OPEN_STREAM_STATUSES;
use crate::features::work_streams::types::ShipStage;

/// How often the poller checks which repos are due a refresh.
const TICK: StdDuration = StdDuration::from_secs(30);
const TICK_MS: i64 = 30_000;
/// A repo in the workspace the user has open.
const FOCUSED_POLL_MS: i64 = 60_000;
/// Every known PR that isn't merged, and a branch with no PR yet seen in the
/// workspace list. Also a merged or closed PR in the open workspace, which has
/// little left to change.
const BACKGROUND_POLL_MS: i64 = 15 * 60_000;
/// How long a read keeps a workspace counted as viewed. The UI re-reads every
/// 20s while the window has focus, so this survives a slow tick but lapses
/// within a minute of the user switching away or to another workspace.
const VIEW_WINDOW_MS: i64 = 60_000;
/// A repo polled during one tick is a little under an interval old by the tick
/// an interval later, since its timestamp is taken after the provider answers.
/// Without this slack the focused cadence would slip to 90s.
const DUE_SLACK_MS: i64 = TICK_MS / 2;

/// On startup, workspaces stuck in a transient state older than this are an
/// interrupted run (the server died mid-provision or archive) and get flipped
/// to `error` so the UI offers a retry. The margin avoids racing a fresh create.
const ORPHAN_AGE: Duration = Duration::minutes(2);

/// GraphQL's `Int` is 32-bit, so a larger PR number can only fail at the provider.
pub const MAX_PR_NUMBER: i64 = 2_147_483_647;

/// How many PRs a workspace repo may have before the agent's links are refused.
pub const MAX_AGENT_LINKED_PRS: usize = 100;

/// How recent a poll a caller asking for fresh PR state accepts instead of
/// reading the provider again, so an agent asking twice in a row spends one
/// read, not two.
pub const FRESH_ENOUGH: Duration = Duration::seconds(30);

/// Why a PR link, unlink or lookup didn't happen.
#[derive(Debug, thiserror::Error)]
pub enum PrLinkError {
    /// A request that can't be met, as opposed to a provider failure: 400.
    #[error("{0}")]
    Refused(String),
    /// An unlink naming a PR the repo doesn't have: 404.
    #[error("{0}")]
    NotLinked(String),
    /// The provider failed. The message is redacted and safe to show: 502.
    #[error("{0}")]
    Provider(String),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

// --- Views -------------------------------------------------------------------

/// When the UI last read each workspace's detail, and when it last read the
/// workspace list (whose rows show PR badges), in epoch milliseconds. The
/// poller reads these to decide which PRs are due a refresh.
#[derive(Debug, Clone, Default)]
pub struct Views {
    workspaces: HashMap<String, i64>,
    list: Option<i64>,
}

impl Views {
    pub fn mark_workspace(&mut self, workspace_id: &str, now_ms: i64) {
        self.workspaces.insert(workspace_id.to_string(), now_ms);
    }

    pub fn mark_list(&mut self, now_ms: i64) {
        self.list = Some(now_ms);
    }
}

static VIEWS: LazyLock<Mutex<Views>> = LazyLock::new(Mutex::default);

fn views() -> std::sync::MutexGuard<'static, Views> {
    VIEWS.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// Records that the UI read one workspace's detail while the user was looking at it.
pub fn mark_workspace_viewed(workspace_id: &str) {
    views().mark_workspace(workspace_id, now_ms());
}

/// Records that the UI read the workspace list while the user was looking at it.
pub fn mark_workspace_list_viewed() {
    views().mark_list(now_ms());
}

/// When the UI last read this workspace's detail, in epoch milliseconds, if ever.
pub fn workspace_viewed_at(workspace_id: &str) -> Option<i64> {
    views().workspaces.get(workspace_id).copied()
}

/// When the UI last read the workspace list, in epoch milliseconds, if ever.
pub fn workspace_list_viewed_at() -> Option<i64> {
    views().list
}

/// Forgets every recorded view. For tests.
pub fn reset_workspace_views() {
    *views() = Views::default();
}

// --- When something is due ---------------------------------------------------

/// What decides whether something is due a read: the workspace it belongs to
/// and when it was last read. A branch search has no PR number or state; a
/// known PR has both.
#[derive(Debug, Clone, Copy)]
pub struct PollCandidate<'a> {
    pub workspace_id: Uuid,
    pub pr_number: Option<i32>,
    pub pr_state: Option<&'a str>,
    pub last_polled_at: Option<DateTime<Utc>>,
}

/// How a due candidate is read. `Branch` searches a workspace repo's branches,
/// which is how a new PR is found; `Number` re-reads a PR already known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
    Branch,
    Number,
}

/// A candidate read longer ago than this, measured from its last poll, is due.
fn due_after(candidate: &PollCandidate, interval_ms: i64, now: i64) -> bool {
    match candidate.last_polled_at {
        None => true,
        Some(at) => now - at.timestamp_millis() >= interval_ms - DUE_SLACK_MS,
    }
}

/// Whether a known PR's 15-minute window has turned since its last read. Known
/// PRs are read on wall-clock windows rather than each on its own timer, so
/// they all come due on the same tick and share one request; timers that
/// drifted apart would split them into many small ones.
fn window_turned(candidate: &PollCandidate, now: i64) -> bool {
    match candidate.last_polled_at {
        None => true,
        Some(at) => {
            at.timestamp_millis().div_euclid(BACKGROUND_POLL_MS)
                < now.div_euclid(BACKGROUND_POLL_MS)
        }
    }
}

/// How a candidate should be read at `now` (epoch milliseconds) given what the
/// UI has on screen, or `None` when it isn't due.
pub fn due_refresh_in(views: &Views, candidate: &PollCandidate, now: i64) -> Option<RefreshMode> {
    let focused = views
        .workspaces
        .get(&candidate.workspace_id.to_string())
        .is_some_and(|viewed| now - viewed < VIEW_WINDOW_MS);
    let mode = if candidate.pr_number.is_none() {
        RefreshMode::Branch
    } else {
        RefreshMode::Number
    };
    // A merged PR won't change again, wherever it is shown.
    if candidate.pr_number.is_some() && candidate.pr_state == Some("merged") {
        return None;
    }
    let settled = matches!(candidate.pr_state, Some("merged" | "closed"));
    // The workspace the user has open is searched and re-read every minute, so
    // a PR opened on it shows up quickly. A settled PR there has little left to change.
    if focused {
        let interval = if settled {
            BACKGROUND_POLL_MS
        } else {
            FOCUSED_POLL_MS
        };
        return due_after(candidate, interval, now).then_some(mode);
    }
    // Every other known PR is re-read by number, whether or not anyone is
    // looking, so every badge stays current.
    if candidate.pr_number.is_some() {
        return window_turned(candidate, now).then_some(RefreshMode::Number);
    }
    // Other workspaces' branches are only searched while their badges are on
    // screen. On the same windows as the number reads, so a PR a search just
    // read isn't read again by number in the same cycle.
    let list_visible = views.list.is_some_and(|at| now - at < VIEW_WINDOW_MS);
    (list_visible && window_turned(candidate, now)).then_some(RefreshMode::Branch)
}

/// [`due_refresh_in`] against what this process's UI has on screen.
pub fn due_refresh(candidate: &PollCandidate, now: i64) -> Option<RefreshMode> {
    due_refresh_in(&views(), candidate, now)
}

/// Whether a candidate is older than its refresh interval.
pub fn is_due_for_refresh(candidate: &PollCandidate, now: i64) -> bool {
    due_refresh(candidate, now).is_some()
}

// --- What a read found ---------------------------------------------------------

/// Pending wins over failure: while any check on the latest commit is still
/// running, the PR's outcome is not finalized. Showing "failure" the moment one
/// check went red would hide that fresh checks are queued after a follow-up
/// push, which is the most common reason users come back to a "failing" PR.
/// The per-bucket counts on the row still let the UI show the failing count.
fn derive_rollup(checks: &ChecksSummary) -> CheckRollup {
    if checks.total == 0 {
        CheckRollup::None
    } else if checks.pending > 0 {
        CheckRollup::Pending
    } else if checks.failure > 0 {
        CheckRollup::Failure
    } else {
        CheckRollup::Success
    }
}

/// What the PR cache holds for one PR, minus the bookkeeping columns.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchPr {
    pub pr_number: i32,
    pub pr_url: Option<String>,
    pub pr_state: Option<String>,
    pub head_sha: Option<String>,
    pub head_branch: Option<String>,
    pub is_draft: Option<bool>,
    pub mergeable: Option<String>,
    pub check_rollup: CheckRollup,
    pub checks: Option<ChecksSummary>,
    pub review_decision: Option<String>,
}

/// A PR found on a branch: its cache values, and when it closed (`None` while open).
#[derive(Debug, Clone)]
struct FoundPr {
    pr: BranchPr,
    closed_at: Option<String>,
}

/// A serde-renamed enum's wire string, as the cache stores it.
fn wire_name(value: impl Serialize) -> Option<String> {
    serde_json::to_value(value)
        .ok()?
        .as_str()
        .map(str::to_string)
}

fn non_empty(text: String) -> Option<String> {
    (!text.is_empty()).then_some(text)
}

/// The cache values for a GitHub PR the poller read.
fn to_found_pr(pr: PolledPr) -> FoundPr {
    let state = if pr.status.merged {
        "merged".to_string()
    } else {
        pr.status.state
    };
    FoundPr {
        pr: BranchPr {
            pr_number: pr.number as i32,
            pr_url: Some(pr.url),
            pr_state: Some(state),
            head_sha: pr.status.head_sha,
            head_branch: non_empty(pr.head_branch),
            is_draft: Some(pr.draft),
            mergeable: Some(pr.status.mergeable_state),
            check_rollup: derive_rollup(&pr.status.checks),
            checks: Some(pr.status.checks),
            review_decision: pr.review_decision.and_then(wire_name),
        },
        closed_at: pr.closed_at,
    }
}

/// Whether a PR closed or merged before `since`; false while open or with no `since`.
fn settled_before(closed_at: Option<&str>, since: Option<DateTime<Utc>>) -> bool {
    match (closed_at.and_then(Timestamp::parse), since) {
        (Some(closed), Some(since)) => closed.0 < since,
        _ => false,
    }
}

/// Which of a branch's PRs a one-at-a-time search reads in full. Each costs a
/// status read (and a review read, or a policy read on Azure), so a PR that
/// settled before the branch joined the workspace is dropped first, and only
/// the newest `limit` are read: the same five the batched search reads.
#[derive(Debug, Clone, Copy)]
struct BranchSearch {
    since: Option<DateTime<Utc>>,
    limit: usize,
}

const BRANCH_SEARCH_LIMIT: usize = 5;

// --- Provider errors -----------------------------------------------------------

/// A provider call that failed, from either client.
#[derive(Debug, thiserror::Error)]
enum PollError {
    #[error(transparent)]
    Github(#[from] GithubClientError),
    #[error(transparent)]
    Azure(#[from] AzureError),
}

impl PollError {
    /// Whether the provider's rate limit is spent, so the rest of the cycle should wait.
    fn is_rate_limited(&self) -> bool {
        match self {
            // GitHub's errors name the reason; Azure's only carry the status,
            // where 403 (secondary) and 429 mean a limit.
            Self::Github(GithubClientError::Github(e)) => e.reason == FailureReason::RateLimited,
            Self::Azure(AzureError::Status { status, .. }) => matches!(status, 403 | 429),
            _ => false,
        }
    }

    /// Whether the provider has no such PR or repo.
    fn is_not_found(&self) -> bool {
        match self {
            Self::Github(GithubClientError::Github(e)) => e.reason == FailureReason::NotFound,
            Self::Azure(AzureError::Status { status, .. }) => *status == 404,
            _ => false,
        }
    }

    /// GraphQL couldn't answer at all: an outage, or a GitHub Enterprise server
    /// that can't run the batch.
    fn is_upstream(&self) -> bool {
        matches!(self, Self::Github(GithubClientError::Github(e)) if e.reason == FailureReason::UpstreamError)
    }

    /// The message stored on the row and shown to the user.
    fn client_message(&self) -> String {
        redact_secrets(&self.to_string())
    }
}

// --- Provider reads ----------------------------------------------------------

/// The provider clients a poll cycle has available (whichever tokens are set).
#[derive(Default)]
pub struct PollerClients {
    pub github: Option<GithubClient>,
    pub azure: Option<AzureDevOpsClient>,
}

impl PollerClients {
    pub fn is_empty(&self) -> bool {
        self.github.is_none() && self.azure.is_none()
    }
}

/// The provider clients the configured tokens allow.
pub async fn poller_clients(state: &AppState) -> PollerClients {
    let (github, azure) = tokio::join!(
        crate::features::github::github_client(state),
        crate::features::azure::azure_client(state),
    );
    let github = github.unwrap_or_else(|e| {
        tracing::error!("[workspace poller] couldn't read the GitHub token: {e}");
        None
    });
    let azure = match azure {
        Ok(Ok(client)) => Some(client),
        Ok(Err(_)) => None,
        Err(e) => {
            tracing::error!("[workspace poller] couldn't read the Azure DevOps settings: {e}");
            None
        }
    };
    PollerClients { github, azure }
}

/// A GitHub PR's status and review verdict, read one PR at a time (REST-capable).
async fn github_pr_status(
    gh: &GithubClient,
    owner: &str,
    repo: &str,
    summary: PolledSummary,
) -> Result<FoundPr, PollError> {
    let status = gh.pr_status(owner, repo, summary.number).await?;
    // The verdict costs an extra request, so only ask where it can change what
    // the user does next: a draft or an already-closed PR isn't waiting on
    // review. It is also the one enrichment a narrower token may not be allowed
    // to make, so a failure drops the verdict rather than the whole refresh;
    // otherwise a repo-scoped 403 would freeze that repo's checks and, read as
    // a rate limit, abandon the rest of the cycle.
    let awaiting_review = !status.merged && status.state == "open" && !summary.draft;
    let review_decision = if awaiting_review {
        gh.pr_review_decision(owner, repo, summary.number)
            .await
            .ok()
    } else {
        None
    };
    Ok(to_found_pr(PolledPr {
        number: summary.number,
        url: summary.url,
        draft: summary.draft,
        head_branch: summary.head_ref,
        closed_at: summary.closed_at,
        status,
        review_decision,
    }))
}

/// The parts of a PR summary [`github_pr_status`] needs.
struct PolledSummary {
    number: i64,
    url: String,
    draft: bool,
    head_ref: String,
    closed_at: Option<String>,
}

/// The PRs on one GitHub branch and where their checks stand, read one at a
/// time so each read can fall back to REST. Backs the worktree PR lookup, and
/// the poller's branch searches when GraphQL can't run its batched read.
async fn github_branch_prs(
    gh: &GithubClient,
    owner: &str,
    repo: &str,
    branch: &str,
    wanted: BranchSearch,
) -> Result<Vec<FoundPr>, PollError> {
    let candidates: Vec<_> = gh
        .find_prs_by_branch(owner, repo, branch)
        .await?
        .into_iter()
        .filter(|pr| !settled_before(pr.closed_at.clone().flatten().as_deref(), wanted.since))
        .take(wanted.limit)
        .collect();
    let mut found = Vec::with_capacity(candidates.len());
    for pr in candidates {
        let summary = PolledSummary {
            number: pr.number,
            url: pr.url,
            draft: pr.draft,
            head_ref: pr.head_ref.unwrap_or_else(|| branch.to_string()),
            closed_at: pr.closed_at.flatten(),
        };
        found.push(github_pr_status(gh, owner, repo, summary).await?);
    }
    Ok(found)
}

/// An Azure DevOps PR with where its CI policies stand, as the cache holds it.
async fn azure_polled_pr(az: &AzureDevOpsClient, project: &str, pr: AzureBranchPr) -> FoundPr {
    let awaiting_review = pr.state == "open" && !pr.draft;
    // Policy evaluations are a separate read a PAT may lack the scope for. As
    // with GitHub's review verdict, a failure drops the checks rather than the
    // refresh: a 403 here would otherwise be read as a rate limit and end the
    // cycle. Without a project id they can't be addressed at all, which is
    // "unknown", not "no checks". A settled PR's checks can't change.
    let checks = if !pr.project_id.is_empty() && pr.state == "open" {
        az.pr_ci_checks(project, &pr.project_id, pr.number)
            .await
            .ok()
            .map(|items| summarize_check_items(&items))
    } else {
        None
    };
    FoundPr {
        pr: BranchPr {
            pr_number: pr.number as i32,
            pr_url: Some(pr.url),
            pr_state: Some(pr.state),
            head_sha: pr.head_sha,
            head_branch: non_empty(pr.head_branch),
            is_draft: Some(pr.draft),
            mergeable: wire_name(pr.mergeable),
            check_rollup: checks.as_ref().map_or(CheckRollup::None, derive_rollup),
            checks,
            review_decision: awaiting_review
                .then_some(pr.review_decision)
                .and_then(|d: ReviewDecision| wire_name(d)),
        },
        closed_at: pr.closed_at,
    }
}

/// A GitHub repo's owner and name, from its clone URL or, when that doesn't
/// parse, the ones stored on the row at registration.
pub(crate) fn github_repo_of(repo: &Repo) -> (String, String) {
    match parse_repo_remote(&repo.clone_url) {
        Some(RepoRemote::Github { owner, repo }) => (owner, repo),
        _ => (repo.owner.clone(), repo.repo.clone()),
    }
}

/// The Azure DevOps client that can read `repo`, with its project and repo
/// names, or `None` for a repo on another org or provider.
fn azure_for<'c>(
    clients: &'c PollerClients,
    repo: &Repo,
) -> Option<(&'c AzureDevOpsClient, String, String)> {
    let Some(RepoRemote::Azure { org, project, repo }) = parse_repo_remote(&repo.clone_url) else {
        return None;
    };
    let az = clients.azure.as_ref()?;
    // A lookup on an org other than the configured one would only 404.
    (az.org().to_lowercase() == org.to_lowercase()).then_some((az, project, repo))
}

pub(crate) fn is_azure_repo(repo: &Repo) -> bool {
    matches!(
        parse_repo_remote(&repo.clone_url),
        Some(RepoRemote::Azure { .. })
    )
}

/// The PRs on one of a repo's branches, newest first, from whichever provider
/// its clone URL names. `None` when no client can reach that provider.
async fn branch_prs(
    clients: &PollerClients,
    repo: &Repo,
    branch: &str,
    wanted: BranchSearch,
) -> Result<Option<Vec<FoundPr>>, PollError> {
    if is_azure_repo(repo) {
        let Some((az, project, name)) = azure_for(clients, repo) else {
            return Ok(None);
        };
        let prs: Vec<_> = az
            .find_prs_by_branch(&project, &name, branch, None)
            .await?
            .into_iter()
            .filter(|pr| !settled_before(pr.closed_at.as_deref(), wanted.since))
            .take(wanted.limit)
            .collect();
        let mut found = Vec::with_capacity(prs.len());
        for pr in prs {
            found.push(azure_polled_pr(az, &project, pr).await);
        }
        return Ok(Some(found));
    }
    let Some(gh) = &clients.github else {
        return Ok(None);
    };
    let (owner, name) = github_repo_of(repo);
    github_branch_prs(gh, &owner, &name, branch, wanted)
        .await
        .map(Some)
}

/// One of a repo's PRs, read by number from whichever provider its clone URL
/// names. `None` when no client can reach that provider. Fails when the
/// provider has no such PR.
async fn number_pr(
    clients: &PollerClients,
    repo: &Repo,
    number: i64,
) -> Result<Option<FoundPr>, PollError> {
    if is_azure_repo(repo) {
        let Some((az, project, name)) = azure_for(clients, repo) else {
            return Ok(None);
        };
        let pr = az
            .branch_pr_by_id(&AzureRef {
                project: project.clone(),
                repo: name,
                pr_id: number,
            })
            .await?;
        return Ok(Some(azure_polled_pr(az, &project, pr).await));
    }
    let Some(gh) = &clients.github else {
        return Ok(None);
    };
    let (owner, repo) = github_repo_of(repo);
    let results = gh
        .pr_statuses_by_number(&[PrNumberRef {
            owner,
            repo,
            number,
        }])
        .await?;
    match results.into_iter().next() {
        None => Ok(None),
        Some(Ok(pr)) => Ok(Some(to_found_pr(pr))),
        Some(Err(e)) => Err(GithubClientError::Github(e).into()),
    }
}

/// The newest PR on a branch, read live for the right column's view of one
/// worktree. `None` when no configured provider can answer for this repo; the
/// PR's `prNumber` is null when the branch has no PR.
pub async fn lookup_branch_pr(
    state: &AppState,
    repo: &Repo,
    branch: &str,
) -> Result<Option<Value>, PrLinkError> {
    let clients = poller_clients(state).await;
    let wanted = BranchSearch {
        since: None,
        limit: 1,
    };
    let prs = branch_prs(&clients, repo, branch, wanted)
        .await
        .map_err(|e| PrLinkError::Provider(e.client_message()))?;
    let Some(prs) = prs else { return Ok(None) };
    Ok(Some(match prs.into_iter().next() {
        Some(found) => serde_json::to_value(found.pr).unwrap_or(Value::Null),
        None => json!({
            "prNumber": null,
            "prUrl": null,
            "prState": null,
            "headSha": null,
            "headBranch": null,
            "isDraft": null,
            "mergeable": null,
            "checkRollup": "none",
            "checks": null,
            "reviewDecision": null,
        }),
    }))
}

// --- Writing the cache -------------------------------------------------------

/// Writes one PR's cache row as freshly polled, adding it if the repo didn't
/// have it yet. A PR the user unlinked stays unlinked unless `relink`; a read
/// that came back without a head branch keeps the one already known, since
/// archive decides which branch a merged PR landed from by it.
async fn upsert_pr(
    db: &PgPool,
    workspace_repo_id: Uuid,
    pr: &BranchPr,
    relink: bool,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_url, pr_state, head_sha,
             head_branch, is_draft, mergeable, check_rollup, checks, review_decision,
             last_polled_at, last_error, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, NULL, $12)
         ON CONFLICT (workspace_repo_id, pr_number) DO UPDATE SET
             pr_url = EXCLUDED.pr_url,
             pr_state = EXCLUDED.pr_state,
             head_sha = EXCLUDED.head_sha,
             head_branch = coalesce(EXCLUDED.head_branch, workspace_repo_pr.head_branch),
             is_draft = EXCLUDED.is_draft,
             mergeable = EXCLUDED.mergeable,
             check_rollup = EXCLUDED.check_rollup,
             checks = EXCLUDED.checks,
             review_decision = EXCLUDED.review_decision,
             last_polled_at = EXCLUDED.last_polled_at,
             last_error = NULL,
             updated_at = EXCLUDED.updated_at,
             dismissed = workspace_repo_pr.dismissed AND NOT $13",
    )
    .bind(workspace_repo_id)
    .bind(pr.pr_number)
    .bind(&pr.pr_url)
    .bind(&pr.pr_state)
    .bind(&pr.head_sha)
    .bind(&pr.head_branch)
    .bind(pr.is_draft)
    .bind(&pr.mergeable)
    .bind(pr.check_rollup)
    .bind(pr.checks.as_ref().map(|c| sqlx::types::Json(c.clone())))
    .bind(&pr.review_decision)
    .bind(Utc::now())
    .bind(relink)
    .execute(db)
    .await?;
    Ok(())
}

/// Links a PR to a workspace made for it, before anything has read the PR. The
/// row is left unpolled so the next tick reads the rest. Linking it again
/// undoes an earlier unlink.
pub async fn seed_workspace_pr(
    db: &PgPool,
    workspace_repo_id: Uuid,
    number: i64,
    head_branch: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, head_branch)
         VALUES ($1, $2, $3)
         ON CONFLICT (workspace_repo_id, pr_number)
         DO UPDATE SET dismissed = false, updated_at = now()",
    )
    .bind(workspace_repo_id)
    .bind(number as i32)
    .bind(head_branch)
    .execute(db)
    .await?;
    Ok(())
}

// --- One cycle ---------------------------------------------------------------

/// A workspace repo whose branches are searched for PRs: its own branch and
/// those of the worktrees an agent added, each with when it joined the workspace.
struct SearchTarget {
    wr: WorkspaceRepo,
    repo: Repo,
    branches: Vec<(String, DateTime<Utc>)>,
}

/// A known PR re-read by number.
struct KnownPr {
    wr_id: Uuid,
    repo: Repo,
    pr_number: i32,
}

/// What a run of searches found, by workspace repo id in search order, and
/// whether a rate limit cut it short.
#[derive(Default)]
struct SearchOutcome {
    results: Vec<(Uuid, Vec<FoundPr>)>,
    finished: bool,
}

/// Stores what a search of one repo's branches found. A PR on two of its
/// branches is stored once, and one that closed or merged before its branch
/// joined the workspace is an earlier use of the branch name, so it's left
/// out. The search time is recorded even when nothing was found, which is how
/// "no PR yet" differs from "not looked".
async fn record_search(
    db: &PgPool,
    target: &SearchTarget,
    found: Vec<(FoundPr, DateTime<Utc>)>,
    error: Option<&PollError>,
) -> sqlx::Result<Vec<FoundPr>> {
    let mut seen = HashSet::new();
    let kept: Vec<FoundPr> = found
        .into_iter()
        .filter(|(pr, since)| !settled_before(pr.closed_at.as_deref(), Some(*since)))
        .filter(|(pr, _)| seen.insert(pr.pr.pr_number))
        .map(|(pr, _)| pr)
        .collect();
    for found in &kept {
        upsert_pr(db, target.wr.id, &found.pr, false).await?;
    }
    sqlx::query("UPDATE workspace_repos SET prs_polled_at = $2, prs_poll_error = $3 WHERE id = $1")
        .bind(target.wr.id)
        .bind(Utc::now())
        .bind(error.map(PollError::client_message))
        .execute(db)
        .await?;
    Ok(kept)
}

/// Caches why a known PR's read failed, and when, so it waits its interval
/// before the next try.
async fn record_pr_error(db: &PgPool, known: &KnownPr, e: &PollError) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE workspace_repo_pr SET last_polled_at = now(), last_error = $3, updated_at = now()
         WHERE workspace_repo_id = $1 AND pr_number = $2",
    )
    .bind(known.wr_id)
    .bind(known.pr_number)
    .bind(e.client_message())
    .execute(db)
    .await?;
    Ok(())
}

/// Searches each target's branches one at a time, recording each target's
/// search as it goes. `finished` is false when a rate limit stopped the loop.
async fn search_each(
    db: &PgPool,
    clients: &PollerClients,
    targets: &[SearchTarget],
) -> sqlx::Result<SearchOutcome> {
    let mut outcome = SearchOutcome::default();
    for target in targets {
        let mut found = Vec::new();
        let mut error = None;
        let mut readable = true;
        for (branch, since) in &target.branches {
            let wanted = BranchSearch {
                since: Some(*since),
                limit: BRANCH_SEARCH_LIMIT,
            };
            match branch_prs(clients, &target.repo, branch, wanted).await {
                Ok(None) => {
                    readable = false;
                    break;
                }
                Ok(Some(prs)) => found.extend(prs.into_iter().map(|pr| (pr, *since))),
                // One branch's failure is recorded on the repo; the others still count.
                Err(e) if e.is_rate_limited() => {
                    record_search(db, target, found, Some(&e)).await?;
                    tracing::warn!("[workspace poller] rate limited, backing off this cycle");
                    return Ok(outcome);
                }
                Err(e) => error = Some(e),
            }
        }
        if !readable {
            continue;
        }
        let kept = record_search(db, target, found, error.as_ref()).await?;
        outcome.results.push((target.wr.id, kept));
    }
    outcome.finished = true;
    Ok(outcome)
}

/// Searches GitHub targets' branches in batched reads, one alias per branch.
/// Each batch is stored as soon as it's read. A batch GraphQL can't answer at
/// all is searched one branch at a time instead, which can use REST; a spent
/// rate limit ends the cycle.
async fn search_github(
    db: &PgPool,
    clients: &PollerClients,
    gh: &GithubClient,
    targets: &[SearchTarget],
) -> sqlx::Result<SearchOutcome> {
    let mut outcome = SearchOutcome::default();
    // Batched by branch, but stored by repo, so a repo's branches stay in one
    // batch. add_worktree caps a repo at 10 added worktrees, so a repo's own 11
    // branches always fit in one.
    let mut batches: Vec<&[SearchTarget]> = Vec::new();
    let mut start = 0;
    let mut size = 0;
    for (i, target) in targets.iter().enumerate() {
        if i > start && size + target.branches.len() > POLL_BATCH_SIZE {
            batches.push(&targets[start..i]);
            start = i;
            size = 0;
        }
        size += target.branches.len();
    }
    if start < targets.len() {
        batches.push(&targets[start..]);
    }

    for batch in batches {
        let refs: Vec<BranchRef> = batch
            .iter()
            .flat_map(|t| {
                let (owner, repo) = github_repo_of(&t.repo);
                t.branches.iter().map(move |(branch, _)| BranchRef {
                    owner: owner.clone(),
                    repo: repo.clone(),
                    branch: branch.clone(),
                })
            })
            .collect();
        let answers = match gh.branch_pr_statuses(&refs).await {
            Ok(answers) => answers,
            Err(e) => {
                let e = PollError::from(e);
                if e.is_rate_limited() {
                    // No REST fallback here: a background read waits out
                    // GraphQL's limit rather than spending the REST budget
                    // the PR pages need.
                    tracing::warn!(
                        "[workspace poller] GitHub rate limited, backing off this cycle"
                    );
                    return Ok(outcome);
                }
                if e.is_upstream() {
                    let fallback = search_each(db, clients, batch).await?;
                    outcome.results.extend(fallback.results);
                    if !fallback.finished {
                        return Ok(outcome);
                    }
                    continue;
                }
                // Anything else (a revoked token, SSO) is every repo's answer.
                for target in batch {
                    let kept = record_search(db, target, Vec::new(), Some(&e)).await?;
                    outcome.results.push((target.wr.id, kept));
                }
                continue;
            }
        };
        // Answers come back in `refs` order: each target's branches in turn.
        let mut answers = answers.into_iter();
        for target in batch {
            let mut found = Vec::new();
            let mut error = None;
            for (_, since) in &target.branches {
                match answers.next() {
                    None => {}
                    Some(Ok(prs)) => {
                        found.extend(prs.into_iter().map(|pr| (to_found_pr(pr), *since)));
                    }
                    Some(Err(e)) => error = Some(PollError::from(GithubClientError::Github(e))),
                }
            }
            let kept = record_search(db, target, found, error.as_ref()).await?;
            outcome.results.push((target.wr.id, kept));
        }
    }
    outcome.finished = true;
    Ok(outcome)
}

/// Re-reads known GitHub PRs by number in batched reads, storing each batch as it's read.
async fn refresh_github_by_number(
    db: &PgPool,
    gh: &GithubClient,
    known: &[KnownPr],
) -> sqlx::Result<()> {
    for items in known.chunks(POLL_BATCH_SIZE) {
        let refs: Vec<PrNumberRef> = items
            .iter()
            .map(|k| {
                let (owner, repo) = github_repo_of(&k.repo);
                PrNumberRef {
                    owner,
                    repo,
                    number: i64::from(k.pr_number),
                }
            })
            .collect();
        let results = match gh.pr_statuses_by_number(&refs).await {
            Ok(results) => results,
            Err(e) => {
                let e = PollError::from(e);
                if e.is_rate_limited() {
                    tracing::warn!(
                        "[workspace poller] GitHub rate limited, backing off this cycle"
                    );
                    return Ok(());
                }
                // An outage leaves known PRs for the next window; nobody is waiting on them.
                for item in items {
                    record_pr_error(db, item, &e).await?;
                }
                continue;
            }
        };
        for (item, result) in items.iter().zip(results) {
            match result {
                Ok(pr) => upsert_pr(db, item.wr_id, &to_found_pr(pr).pr, false).await?,
                Err(e) => {
                    let e = PollError::from(GithubClientError::Github(e));
                    record_pr_error(db, item, &e).await?;
                }
            }
        }
    }
    Ok(())
}

/// Re-reads known Azure DevOps PRs one at a time, stopping at the first rate limit.
async fn refresh_azure_by_number(
    db: &PgPool,
    clients: &PollerClients,
    known: &[KnownPr],
) -> sqlx::Result<()> {
    for item in known {
        match number_pr(clients, &item.repo, i64::from(item.pr_number)).await {
            Ok(None) => {}
            Ok(Some(found)) => upsert_pr(db, item.wr_id, &found.pr, false).await?,
            Err(e) => {
                record_pr_error(db, item, &e).await?;
                if e.is_rate_limited() {
                    tracing::warn!(
                        "[workspace poller] Azure DevOps rate limited, backing off this cycle"
                    );
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

/// The registered repos with these ids, by id, in one query.
async fn repos_by_id(db: &PgPool, ids: Vec<Uuid>) -> sqlx::Result<HashMap<Uuid, Repo>> {
    let repos: Vec<Repo> = sqlx::query_as("SELECT * FROM repos WHERE id = ANY($1)")
        .bind(ids)
        .fetch_all(db)
        .await?;
    Ok(repos.into_iter().map(|r| (r.id, r)).collect())
}

/// The ready repos of active workspaces, with the branches of their added worktrees.
async fn search_candidates(
    db: &PgPool,
    workspace_ids: Option<&[Uuid]>,
) -> sqlx::Result<Vec<SearchTarget>> {
    let rows: Vec<WorkspaceRepo> = sqlx::query_as(
        "SELECT wr.* FROM workspace_repos wr
         JOIN workspaces w ON w.id = wr.workspace_id
         WHERE w.status = 'active' AND wr.status = 'ready'
           AND ($1::uuid[] IS NULL OR w.id = ANY($1))
         ORDER BY wr.created_at, wr.id",
    )
    .bind(workspace_ids)
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let wr_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let extras: Vec<(Uuid, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT workspace_repo_id, branch, created_at FROM workspace_extra_worktrees
         WHERE workspace_repo_id = ANY($1) ORDER BY created_at DESC",
    )
    .bind(&wr_ids)
    .fetch_all(db)
    .await?;
    let repos = repos_by_id(db, rows.iter().map(|r| r.repo_id).collect()).await?;
    Ok(rows
        .into_iter()
        .filter_map(|wr| {
            let mut branches = vec![(wr.branch.clone(), wr.created_at.0)];
            for (wr_id, branch, created_at) in &extras {
                if *wr_id == wr.id && !branches.iter().any(|(b, _)| b == branch) {
                    branches.push((branch.clone(), *created_at));
                }
            }
            let repo = repos.get(&wr.repo_id).cloned()?;
            Some(SearchTarget { wr, repo, branches })
        })
        .collect())
}

/// A PR linked to an active workspace's ready repo, as the cycle filters it.
#[derive(sqlx::FromRow)]
struct KnownRow {
    workspace_repo_id: Uuid,
    workspace_id: Uuid,
    repo_id: Uuid,
    pr_number: i32,
    pr_state: Option<String>,
    last_polled_at: Option<DateTime<Utc>>,
}

/// The PRs linked to active workspaces' ready repos, minus the ones the user unlinked.
async fn known_pr_candidates(
    db: &PgPool,
    workspace_ids: Option<&[Uuid]>,
) -> sqlx::Result<Vec<KnownRow>> {
    sqlx::query_as(
        "SELECT p.workspace_repo_id, wr.workspace_id, wr.repo_id, p.pr_number, p.pr_state,
                p.last_polled_at
         FROM workspace_repo_pr p
         JOIN workspace_repos wr ON wr.id = p.workspace_repo_id
         JOIN workspaces w ON w.id = wr.workspace_id
         WHERE w.status = 'active' AND wr.status = 'ready' AND NOT p.dismissed
           AND ($1::uuid[] IS NULL OR w.id = ANY($1))
         ORDER BY wr.created_at, p.pr_number",
    )
    .bind(workspace_ids)
    .fetch_all(db)
    .await
}

/// Decides how each candidate is read this cycle, or that it isn't.
pub type ModeFor<'a> = &'a (dyn Fn(&PollCandidate) -> Option<RefreshMode> + Send + Sync);

/// One poll cycle: searches the branches of every repo `mode_for` names a
/// branch read for (which finds new PRs and refreshes the ones on those
/// branches), then re-reads by number every known PR it names that the search
/// didn't just read. A known PR is read for any mode, so a caller that answers
/// `Number` for everything gets number reads alone. Only active workspaces'
/// ready repos are read. Each provider has its own rate limit, so one running
/// out doesn't hold up the other.
pub async fn poll_once(
    db: &PgPool,
    clients: &PollerClients,
    mode_for: ModeFor<'_>,
    workspace_ids: Option<&[Uuid]>,
) -> sqlx::Result<()> {
    let cycle_start = Utc::now().trunc_subsecs(6);
    let (azure_targets, github_targets): (Vec<_>, Vec<_>) = search_candidates(db, workspace_ids)
        .await?
        .into_iter()
        .filter(|t| {
            mode_for(&PollCandidate {
                workspace_id: t.wr.workspace_id,
                pr_number: None,
                pr_state: None,
                last_polled_at: t.wr.prs_polled_at.map(|at| at.0),
            }) == Some(RefreshMode::Branch)
        })
        .partition(|t| is_azure_repo(&t.repo));
    // A spent GitHub limit ends this cycle's GitHub reads, number reads included.
    let mut github_limited = false;
    if let Some(gh) = &clients.github
        && !github_targets.is_empty()
    {
        github_limited = !search_github(db, clients, gh, &github_targets)
            .await?
            .finished;
    }
    let mut azure_limited = false;
    if !azure_targets.is_empty() {
        azure_limited = !search_each(db, clients, &azure_targets).await?.finished;
    }

    // Read after the searches, so a PR a search just refreshed isn't read twice.
    let rows: Vec<KnownRow> = known_pr_candidates(db, workspace_ids)
        .await?
        .into_iter()
        .filter(|row| {
            row.last_polled_at.is_none_or(|at| at < cycle_start)
                && mode_for(&PollCandidate {
                    workspace_id: row.workspace_id,
                    pr_number: Some(row.pr_number),
                    pr_state: row.pr_state.as_deref(),
                    last_polled_at: row.last_polled_at,
                })
                .is_some()
        })
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    let repos = repos_by_id(db, rows.iter().map(|r| r.repo_id).collect()).await?;
    let (azure_known, github_known): (Vec<_>, Vec<_>) = rows
        .into_iter()
        .filter_map(|row| {
            Some(KnownPr {
                wr_id: row.workspace_repo_id,
                repo: repos.get(&row.repo_id)?.clone(),
                pr_number: row.pr_number,
            })
        })
        .partition(|k| is_azure_repo(&k.repo));
    if let Some(gh) = &clients.github
        && !github_known.is_empty()
        && !github_limited
    {
        refresh_github_by_number(db, gh, &github_known).await?;
    }
    if !azure_known.is_empty() && !azure_limited {
        refresh_azure_by_number(db, clients, &azure_known).await?;
    }
    Ok(())
}

/// Searches the named workspaces' branches and re-reads their known PRs now,
/// for a caller that needs the current state rather than the last poll.
/// Anything read since `fresh_since` is left as it is. Like every poll, this
/// reads only active workspaces' ready repos. Whatever couldn't be read keeps
/// its cached state: with the failure in `last_error` (or `prs_poll_error`),
/// or untouched when a rate limit stopped the read first.
pub async fn refresh_workspace_prs_with(
    db: &PgPool,
    clients: &PollerClients,
    workspace_ids: &[Uuid],
    fresh_since: DateTime<Utc>,
) -> sqlx::Result<()> {
    if workspace_ids.is_empty() {
        return Ok(());
    }
    let mode_for = move |candidate: &PollCandidate| {
        // A merged PR won't change again, so the cached state is already current.
        let changeable = candidate.pr_number.is_none() || candidate.pr_state != Some("merged");
        let stale = candidate.last_polled_at.is_none_or(|at| at < fresh_since);
        (changeable && stale).then_some(RefreshMode::Branch)
    };
    poll_once(db, clients, &mode_for, Some(workspace_ids)).await
}

/// [`refresh_workspace_prs_with`] through the configured providers.
pub async fn refresh_workspace_prs(
    state: &AppState,
    workspace_ids: &[Uuid],
    fresh_since: DateTime<Utc>,
) -> sqlx::Result<()> {
    let db = state.db.pool().map_err(|_| sqlx::Error::PoolClosed)?;
    let clients = poller_clients(state).await;
    refresh_workspace_prs_with(db, &clients, workspace_ids, fresh_since).await
}

/// Refreshes everything that is due at `now` (epoch milliseconds), given what
/// the UI has on screen.
pub async fn poll_due_repos_in(
    db: &PgPool,
    clients: &PollerClients,
    views: &Views,
    now: i64,
) -> sqlx::Result<()> {
    let mode_for = |candidate: &PollCandidate| due_refresh_in(views, candidate, now);
    poll_once(db, clients, &mode_for, None).await
}

/// Refreshes everything that is due at `now`, against this process's views.
pub async fn poll_due_repos(db: &PgPool, clients: &PollerClients, now: i64) -> sqlx::Result<()> {
    let snapshot = views().clone();
    poll_due_repos_in(db, clients, &snapshot, now).await
}

// --- Ship merges -------------------------------------------------------------

/// Open, unpaused ship streams still in their merge stage whose PR the cache
/// shows merged: merged by someone else since the stream last looked. The
/// same repo name and number are the same PR in any workspace's cache, and so is
/// one at the same URL, which is how one in Azure DevOps is known.
async fn merged_ship_streams(db: &PgPool) -> sqlx::Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "SELECT DISTINCT s.id FROM work_streams s
         JOIN workspace_repo_pr p ON p.pr_number = (s.ship->>'number')::bigint
         JOIN workspace_repos wr ON wr.id = p.workspace_repo_id
         JOIN repos r ON r.id = wr.repo_id
         WHERE s.ship->>'stage' = $1 AND s.paused_at IS NULL
           AND s.status = ANY($2)
           AND p.pr_state = 'merged'
           AND (lower(r.owner || '/' || r.repo) = lower(s.ship->>'repo')
                OR lower(s.ship->>'url') = lower(p.pr_url))",
    )
    .bind(ShipStage::Merge.as_str())
    .bind(OPEN_STREAM_STATUSES.to_vec())
    .fetch_all(db)
    .await
}

/// Wakes heads-down when a ship stream is newly found waiting on a merge that
/// already happened, so its deploy stages start without waiting out the
/// loop's sleep. Once per tick however many are new, since one pass sees
/// them all. `woken_for` holds the streams already woken for, so each merge
/// counts once; one that has left the merge stage drops out of it.
pub async fn wake_for_ship_merges(
    state: &AppState,
    db: &PgPool,
    woken_for: &mut HashSet<Uuid>,
) -> sqlx::Result<()> {
    let merged: HashSet<Uuid> = merged_ship_streams(db).await?.into_iter().collect();
    if !merged.is_subset(woken_for) {
        state.heads_down.wake_for_merge();
    }
    *woken_for = merged;
    Ok(())
}

// --- Linking -----------------------------------------------------------------

/// A workspace repo and its registered repo, checked to belong to `workspace_id`.
async fn workspace_repo_in(
    db: &PgPool,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
) -> Result<(WorkspaceRepo, Repo), PrLinkError> {
    let wr: Option<WorkspaceRepo> =
        sqlx::query_as("SELECT * FROM workspace_repos WHERE id = $1 AND workspace_id = $2")
            .bind(workspace_repo_id)
            .bind(workspace_id)
            .fetch_optional(db)
            .await?;
    let Some(wr) = wr else {
        return Err(PrLinkError::Refused(
            "that repo is not part of this workspace".into(),
        ));
    };
    let status: String = sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
        .bind(workspace_id)
        .fetch_one(db)
        .await?;
    if status == "archived" {
        return Err(PrLinkError::Refused("the workspace is archived".into()));
    }
    let repo = get_repo(db, wr.repo_id)
        .await?
        .ok_or_else(|| PrLinkError::Refused("that repo is not part of this workspace".into()))?;
    Ok((wr, repo))
}

/// Links one of a workspace repo's PRs by number, beside any it already has.
/// Reads the PR first, so a number the provider doesn't know is refused rather
/// than stored. A PR the user unlinked is linked again only with `relink`,
/// which only the user's own request sets: the workspace's agent may add PRs
/// but must not undo the user's choice.
pub async fn link_workspace_pr_with(
    db: &PgPool,
    clients: &PollerClients,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
    number: i64,
    relink: bool,
) -> Result<BranchPr, PrLinkError> {
    let (wr, repo) = workspace_repo_in(db, workspace_id, workspace_repo_id).await?;
    if !relink {
        let unlinked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM workspace_repo_pr
             WHERE workspace_repo_id = $1 AND pr_number = $2 AND dismissed)",
        )
        .bind(wr.id)
        .bind(number as i32)
        .fetch_one(db)
        .await?;
        if unlinked {
            return Err(PrLinkError::Refused(format!(
                "the user unlinked #{number} from {}; only they can link it again",
                repo.name
            )));
        }
    }
    let found = match number_pr(clients, &repo, number).await {
        Ok(found) => found,
        Err(e) if e.is_not_found() => {
            return Err(PrLinkError::Refused(format!(
                "{} has no pull request #{number}",
                repo.name
            )));
        }
        Err(e) => return Err(PrLinkError::Provider(e.client_message())),
    };
    let Some(found) = found else {
        return Err(PrLinkError::Refused(format!(
            "no GitHub or Azure DevOps token can read {}'s pull requests",
            repo.name
        )));
    };
    let pr = found.pr;
    if !relink {
        // The agent may link the work it opened, not a fork's PR, and not
        // without limit: every linked PR is re-read on the user's provider
        // rate limit.
        if pr.head_branch.as_deref().is_some_and(|b| b.contains(':')) {
            return Err(PrLinkError::Refused(format!(
                "#{number} comes from a fork; only the user can link it"
            )));
        }
        let linked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM workspace_repo_pr WHERE workspace_repo_id = $1 AND NOT dismissed",
        )
        .bind(wr.id)
        .fetch_one(db)
        .await?;
        if linked as usize >= MAX_AGENT_LINKED_PRS {
            return Err(PrLinkError::Refused(format!(
                "{} already has {linked} linked PRs; ask the user to unlink some first",
                repo.name
            )));
        }
    }
    upsert_pr(db, wr.id, &pr, relink).await?;
    Ok(pr)
}

/// Links one of a workspace repo's PRs by number, beside any it already has.
/// `relink` undoes the user's earlier unlink, so only the user's own request
/// sets it. Answers the PR's cache values (`prUrl`, `prState`, ...).
pub async fn link_workspace_pr(
    state: &AppState,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
    number: i64,
    relink: bool,
) -> Result<Value, PrLinkError> {
    let db = state.db.pool().map_err(|_| sqlx::Error::PoolClosed)?;
    let clients = poller_clients(state).await;
    let pr = link_workspace_pr_with(
        db,
        &clients,
        workspace_id,
        workspace_repo_id,
        number,
        relink,
    )
    .await?;
    Ok(serde_json::to_value(pr).unwrap_or(Value::Null))
}

/// Unlinks one of a workspace repo's PRs. The row is kept, marked dismissed,
/// so the next search of its branch doesn't add it back.
pub async fn unlink_workspace_pr(
    db: &PgPool,
    workspace_id: Uuid,
    workspace_repo_id: Uuid,
    number: i64,
) -> Result<(), PrLinkError> {
    let (wr, _) = workspace_repo_in(db, workspace_id, workspace_repo_id).await?;
    let unlinked = sqlx::query(
        "UPDATE workspace_repo_pr SET dismissed = true, updated_at = now()
         WHERE workspace_repo_id = $1 AND pr_number = $2",
    )
    .bind(wr.id)
    .bind(number as i32)
    .execute(db)
    .await?;
    if unlinked.rows_affected() == 0 {
        return Err(PrLinkError::NotLinked(format!(
            "#{number} is not linked to this repo"
        )));
    }
    Ok(())
}

/// Searches every branch of the workspace's repos now, rather than on the
/// poller's schedule, and adds each PR found. It never removes a PR: one the
/// user unlinked stays unlinked. A repo no configured provider can read is
/// left out; one whose search failed records why in `prs_poll_error`. One
/// entry per searched repo: `{ workspaceRepoId, prs: [{ number, url, branch }] }`,
/// the unlinked PRs included.
pub async fn detect_workspace_prs_with(
    db: &PgPool,
    clients: &PollerClients,
    workspace_id: Uuid,
) -> Result<Vec<Value>, PrLinkError> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status::text FROM workspaces WHERE id = $1")
            .bind(workspace_id)
            .fetch_optional(db)
            .await?;
    match status.as_deref() {
        None => return Err(PrLinkError::Refused("workspace not found".into())),
        Some("archived") => return Err(PrLinkError::Refused("the workspace is archived".into())),
        Some(_) => {}
    }
    // GitHub repos are searched in batches, as the poller does; Azure has no
    // batched read.
    let (azure_targets, github_targets): (Vec<_>, Vec<_>) =
        search_candidates(db, Some(&[workspace_id]))
            .await?
            .into_iter()
            .partition(|t| is_azure_repo(&t.repo));
    let mut results = Vec::new();
    if let Some(gh) = &clients.github
        && !github_targets.is_empty()
    {
        results.extend(
            search_github(db, clients, gh, &github_targets)
                .await?
                .results,
        );
    }
    results.extend(search_each(db, clients, &azure_targets).await?.results);
    Ok(results
        .into_iter()
        .map(|(workspace_repo_id, prs)| {
            let prs: Vec<Value> = prs
                .into_iter()
                .map(|found| {
                    json!({
                        "number": found.pr.pr_number,
                        "url": found.pr.pr_url,
                        "branch": found.pr.head_branch,
                    })
                })
                .collect();
            json!({ "workspaceRepoId": workspace_repo_id, "prs": prs })
        })
        .collect())
}

/// Searches every repo's branches for PRs now, adding what it finds. One entry
/// per workspace repo.
pub async fn detect_workspace_prs(
    state: &AppState,
    workspace_id: Uuid,
) -> Result<Vec<Value>, PrLinkError> {
    let db = state.db.pool().map_err(|_| sqlx::Error::PoolClosed)?;
    let clients = poller_clients(state).await;
    detect_workspace_prs_with(db, &clients, workspace_id).await
}

// --- Startup -----------------------------------------------------------------

/// Unsticks workspaces left in a transient state by an interrupted run: a
/// provision becomes `error`, along with its repos still mid-provision, and an
/// archive records that it needs retrying. Runs once at startup.
pub async fn reconcile_orphans(db: &PgPool) -> sqlx::Result<()> {
    let cutoff = Utc::now() - ORPHAN_AGE;
    // An interrupted archive stays in the archive flow, where the next step is
    // archiving again; as `error` it would offer to provision the worktrees
    // back. One that already stopped on an error isn't running, so it's left alone.
    let archives = sqlx::query(
        "UPDATE workspaces SET error = 'archive interrupted; archive again to finish',
             updated_at = now()
         WHERE status = 'archiving' AND error IS NULL AND updated_at < $1",
    )
    .bind(cutoff)
    .execute(db)
    .await?
    .rows_affected();
    if archives > 0 {
        tracing::warn!("[workspace poller] flagged {archives} interrupted archive(s) for retry");
    }

    let stuck: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE workspaces SET status = 'error', error = 'interrupted; retry provisioning',
             updated_at = now()
         WHERE status = 'creating' AND updated_at < $1
         RETURNING id",
    )
    .bind(cutoff)
    .fetch_all(db)
    .await?;
    if !stuck.is_empty() {
        // Only the stranded workspaces' repos, so a repo provisioning in a
        // healthy workspace (created since startup) is never touched.
        sqlx::query(
            "UPDATE workspace_repos SET status = 'error', error = 'interrupted'
             WHERE workspace_id = ANY($1) AND status = 'provisioning'",
        )
        .bind(&stuck)
        .execute(db)
        .await?;
        tracing::warn!(
            "[workspace poller] reconciled {} interrupted workspace(s)",
            stuck.len()
        );
    }
    Ok(())
}

/// Starts the poller. Reconciles interrupted runs first, then polls every
/// [`TICK`]. A cycle runs only when some provider token is configured, and
/// each cycle reads the tokens again, so one saved in Settings is picked up
/// without a restart. Cycles never overlap: the next starts after the last ends.
pub fn start(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let Ok(db) = state.db.pool().cloned() else {
            return;
        };
        if let Err(e) = reconcile_orphans(&db).await {
            tracing::error!("[workspace poller] reconcile failed: {e}");
        }
        let mut ticks = tokio::time::interval(TICK);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut merges_seen = HashSet::new();
        loop {
            ticks.tick().await;
            let clients = poller_clients(&state).await;
            if clients.is_empty() {
                continue;
            }
            if let Err(e) = poll_due_repos(&db, &clients, now_ms()).await {
                tracing::error!("[workspace poller] cycle failed: {e}");
            }
            if let Err(e) = wake_for_ship_merges(&state, &db, &mut merges_seen).await {
                tracing::error!("[workspace poller] ship merge check failed: {e}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_a_workspace_view_and_a_list_view() {
        let id = uuid::Uuid::new_v4().to_string();
        assert!(workspace_viewed_at(&id).is_none());
        mark_workspace_viewed(&id);
        assert!(workspace_viewed_at(&id).is_some());
        mark_workspace_list_viewed();
        assert!(workspace_list_viewed_at().is_some());
    }

    #[test]
    fn derives_pending_over_failure_while_checks_run() {
        let summary = |success, failure, pending| ChecksSummary {
            total: success + failure + pending,
            success,
            failure,
            pending,
        };
        assert_eq!(derive_rollup(&summary(0, 0, 0)), CheckRollup::None);
        assert_eq!(derive_rollup(&summary(1, 1, 1)), CheckRollup::Pending);
        assert_eq!(derive_rollup(&summary(1, 1, 0)), CheckRollup::Failure);
        assert_eq!(derive_rollup(&summary(2, 0, 0)), CheckRollup::Success);
    }

    #[test]
    fn settled_before_needs_both_a_close_and_a_since() {
        let since = DateTime::parse_from_rfc3339("2026-01-02T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(settled_before(Some("2026-01-01T00:00:00Z"), Some(since)));
        assert!(!settled_before(Some("2026-01-03T00:00:00Z"), Some(since)));
        assert!(!settled_before(None, Some(since)));
        assert!(!settled_before(Some("2026-01-01T00:00:00Z"), None));
    }
}
