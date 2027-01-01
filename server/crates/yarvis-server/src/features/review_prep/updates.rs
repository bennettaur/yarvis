//! Re-review alerts: when a PR the user reviewed gets new commits, and it sits
//! in an active review workspace, this fetches them into the workspace, works
//! out what changed, runs "What's changed" over the new commits (are the
//! user's comments addressed, is there anything new to read, can they
//! approve), and then raises one "PR updated" item with that answer, which
//! opens the Since last review tab.
//!
//! "Reviewed" means the PR has a review mark: a review or line comment the user
//! posted (through Yarvis or on the provider), or "Mark reviewed here". A push
//! is acted on only once the head has stayed put for [`SETTLE`], so a burst of
//! pushes gives one alert. A merged or closed PR is left alone; the review-prep
//! job archives what it opened.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use uuid::Uuid;
use yarvis_forge::github::{POLL_BATCH_SIZE, PrNumberRef};

use super::summary::plural;
use crate::AppState;
use crate::features::agent_runs::service::{AgentRunSummary, get_agent_run_summary};
use crate::features::attention::nav_target::{AttentionNavTarget, ReviewWorkspaceTab};
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, raised_session_key,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::core::Core;
use crate::features::github::github_client;
use crate::features::jobs::schedule::JobSchedule;
use crate::features::jobs::scheduler::{JobDefinition, JobLane, JobResult};
use crate::features::pr::review_marks::latest_review_mark;
use crate::features::pr::source::pr_source_for;
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::agent_context::REREVIEW_RUN_TIMEOUT;
use crate::features::review_workspaces::kickoff::{KickoffDeps, short_pr_name};
use crate::features::review_workspaces::rereview::run::{
    DefaultRereviewDeps, RereviewDeps, latest_rereview, start_rereview,
};
use crate::features::review_workspaces::rereview::same_identity;
use crate::features::review_workspaces::review_marks::latest_mark;
use crate::features::review_workspaces::service::{
    ReviewDeps, ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr, WORKSPACE_ACTIVE,
    get_review_pr, list_review_workspaces, refresh_review_pr_unasked,
};
use crate::features::review_workspaces::since_reads::review_since_review;
use crate::features::review_workspaces::since_review::ReviewCommit;

/// How long a head must stay the same before it is acted on.
pub const SETTLE: Duration = Duration::from_secs(10 * 60);

/// The longest it waits for a refresh to move the checkout.
pub const REFRESH_WAIT: Duration = Duration::from_secs(10 * 60);

/// Past this, an alert claimed but never raised is taken again. Longer than a
/// refresh and a "What's changed" run together.
const STALE_CLAIM: Duration = Duration::from_secs(2 * 60 * 60);

/// A little past the run's own timeout, so the run ends itself first.
const REREVIEW_WAIT: Duration = Duration::from_secs(REREVIEW_RUN_TIMEOUT.as_secs() + 60);
const REREVIEW_POLL: Duration = Duration::from_secs(2);

/// Most "What's changed" runs this job starts at once. A burst of pushes
/// across watched PRs would otherwise start one Claude Code process per PR.
const MAX_CONCURRENT_REREVIEWS: usize = 2;

pub fn pr_updated_attention_key(key: &str) -> String {
    format!("pr-updated:{key}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderHead {
    pub open: bool,
    pub head_sha: Option<String>,
}

#[async_trait]
pub trait ProviderHeads: Send + Sync {
    /// The provider's state and head for each ref, by ref key. A ref missing
    /// from the answer couldn't be read.
    async fn provider_heads(&self, refs: &[PrRef])
    -> Result<HashMap<String, ProviderHead>, String>;
}

#[derive(Clone)]
pub struct PrUpdateDeps {
    pub review: Arc<dyn ReviewDeps>,
    /// The "What's changed" run, and the PR's threads and who the user is there.
    pub rereview: Arc<dyn RereviewDeps>,
    pub heads: Arc<dyn ProviderHeads>,
    pub settle: Duration,
    pub refresh_wait: Duration,
}

impl PrUpdateDeps {
    pub fn for_state(state: &AppState) -> Self {
        Self {
            review: KickoffDeps::for_state(state).review,
            rereview: Arc::new(DefaultRereviewDeps {
                state: state.clone(),
            }),
            heads: Arc::new(DefaultProviderHeads {
                state: state.clone(),
            }),
            settle: SETTLE,
            refresh_wait: REFRESH_WAIT,
        }
    }
}

struct DefaultProviderHeads {
    state: AppState,
}

#[async_trait]
impl ProviderHeads for DefaultProviderHeads {
    /// GitHub refs go in batched status queries; an Azure PR is read one at a time.
    async fn provider_heads(
        &self,
        refs: &[PrRef],
    ) -> Result<HashMap<String, ProviderHead>, String> {
        let mut heads = HashMap::new();
        let github: Vec<(String, PrNumberRef)> = refs
            .iter()
            .filter_map(|r| match r {
                PrRef::Github {
                    owner,
                    repo,
                    number,
                } => Some((
                    r.key(),
                    PrNumberRef {
                        owner: owner.clone(),
                        repo: repo.clone(),
                        number: *number,
                    },
                )),
                PrRef::Azure { .. } => None,
            })
            .collect();
        if !github.is_empty()
            && let Some(gh) = github_client(&self.state).await?
        {
            for batch in github.chunks(POLL_BATCH_SIZE) {
                let numbers: Vec<PrNumberRef> = batch.iter().map(|(_, n)| n.clone()).collect();
                let results = gh
                    .pr_statuses_by_number(&numbers)
                    .await
                    .map_err(|e| e.to_string())?;
                for ((key, _), result) in batch.iter().zip(results) {
                    let Ok(polled) = result else { continue };
                    let status = polled.status;
                    heads.insert(
                        key.clone(),
                        ProviderHead {
                            open: status.state.eq_ignore_ascii_case("open") && !status.merged,
                            head_sha: status.head_sha,
                        },
                    );
                }
            }
        }
        for r in refs.iter().filter(|r| matches!(r, PrRef::Azure { .. })) {
            let Ok(source) = pr_source_for(&self.state, r).await else {
                continue;
            };
            match source.detail().await {
                Ok(detail) => {
                    heads.insert(
                        r.key(),
                        ProviderHead {
                            open: detail.state == "active" || detail.state == "open",
                            head_sha: (!detail.head_sha.is_empty()).then_some(detail.head_sha),
                        },
                    );
                }
                Err(e) => tracing::warn!("[pr-updates] could not read {}: {e}", r.key()),
            }
        }
        Ok(heads)
    }
}

/// The alerts in flight and the "What's changed" slots, on [`AppState`].
#[derive(Clone)]
pub struct Updates {
    in_flight: Arc<Mutex<Vec<JoinHandle<()>>>>,
    rereview_slots: Arc<Semaphore>,
}

impl Default for Updates {
    fn default() -> Self {
        Self {
            in_flight: Arc::default(),
            rereview_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_REREVIEWS)),
        }
    }
}

impl Updates {
    /// Resolves once every alert this process started has been raised or failed. For tests.
    pub async fn settled(&self) {
        loop {
            let handles: Vec<JoinHandle<()>> =
                std::mem::take(&mut *self.in_flight.lock().unwrap_or_else(|e| e.into_inner()));
            if handles.is_empty() {
                return;
            }
            for handle in handles {
                let _ = handle.await;
            }
        }
    }

    fn track(&self, handle: JoinHandle<()>) {
        let mut in_flight = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
        in_flight.retain(|h| !h.is_finished());
        in_flight.push(handle);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrUpdateResult {
    /// PRs whose new head is being prepared for an alert.
    pub started: Vec<String>,
    /// PRs with a new head still inside the settle time.
    pub settling: usize,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct PrUpdateWatch {
    ref_key: String,
    seen_head_sha: Option<String>,
    seen_at: Option<DateTime<Utc>>,
    alerted_head_sha: Option<String>,
    alerting_at: Option<DateTime<Utc>>,
    alerted_at: Option<DateTime<Utc>>,
}

pub async fn run_pr_update_watch(
    state: &AppState,
    deps: &PrUpdateDeps,
    now: DateTime<Utc>,
) -> ReviewResult<PrUpdateResult> {
    let db = state.db.pool()?;
    let prs = watched_prs(db).await?;
    let mut result = PrUpdateResult::default();
    if prs.is_empty() {
        return Ok(result);
    }
    let refs: Vec<PrRef> = prs.iter().map(|pr| pr.pr_ref.clone()).collect();
    let heads = match deps.heads.provider_heads(&refs).await {
        Ok(heads) => heads,
        Err(e) => {
            tracing::error!("[pr-updates] could not read the PRs' heads: {e}");
            return Ok(result);
        }
    };
    let keys: Vec<String> = prs.iter().map(|pr| pr.ref_key.clone()).collect();
    let watches: HashMap<String, PrUpdateWatch> = sqlx::query_as::<_, PrUpdateWatch>(
        "SELECT ref_key, seen_head_sha, seen_at, alerted_head_sha, alerting_at, alerted_at \
         FROM pr_update_watches WHERE ref_key = ANY($1)",
    )
    .bind(&keys)
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|w| (w.ref_key.clone(), w))
    .collect();

    for pr in prs {
        let Some(head) = heads
            .get(&pr.ref_key)
            .filter(|h| h.open)
            .and_then(|h| h.head_sha.clone())
        else {
            continue;
        };
        let watch = watches.get(&pr.ref_key);
        if let Some(w) = watch
            && w.alerted_head_sha.as_deref() == Some(head.as_str())
            && !claim_is_stale(w, now)
        {
            continue;
        }
        let seen_at = match watch {
            Some(w) if w.seen_head_sha.as_deref() == Some(head.as_str()) => w.seen_at,
            _ => None,
        };
        let Some(seen_at) = seen_at else {
            sqlx::query(
                "INSERT INTO pr_update_watches (ref_key, seen_head_sha, seen_at) \
                 VALUES ($1, $2, $3) \
                 ON CONFLICT (ref_key) DO UPDATE SET seen_head_sha = $2, seen_at = $3",
            )
            .bind(&pr.ref_key)
            .bind(&head)
            .bind(now)
            .execute(db)
            .await?;
            // The provider is asked about the user's reviews once per new head, not on every run.
            let mark = latest_mark(state, &pr.pr_ref, deps.review.as_ref()).await?;
            if mark.is_some_and(|m| m.head_sha != head) {
                result.settling += 1;
            }
            continue;
        };
        let local = latest_review_mark(db, &pr.pr_ref).await?;
        if local.is_none_or(|m| m.head_sha == head) {
            continue;
        }
        if (now - seen_at).to_std().unwrap_or_default() < deps.settle {
            result.settling += 1;
            continue;
        }
        // Asked again, for a review given on the new head while it settled.
        let mark = latest_mark(state, &pr.pr_ref, deps.review.as_ref()).await?;
        if mark.is_none_or(|m| m.head_sha == head) {
            continue;
        }
        if !claim_head(db, &pr.ref_key, &head, now).await? {
            continue;
        }
        result.started.push(pr.ref_key.clone());
        let (task_state, deps) = (state.clone(), deps.clone());
        let handle = tokio::spawn(async move {
            let key = pr.ref_key.clone();
            let outcome = alert_update(&task_state, &pr, &head, &deps).await;
            let Ok(db) = task_state.db.pool() else { return };
            let raised = match outcome {
                Ok(()) => true,
                Err(e) => {
                    tracing::error!("[pr-updates] {} failed: {e}", short_pr_name(&pr.pr_ref));
                    false
                }
            };
            if let Err(e) = finish_claim(db, &key, &head, raised).await {
                tracing::error!("[pr-updates] could not record the alert: {e}");
            }
        });
        state.review_prep.updates.track(handle);
    }
    Ok(result)
}

/// A claim whose alert was never raised and has outlived anything the alert
/// waits on. The instance that took it likely stopped, so it may be taken again.
fn claim_is_stale(watch: &PrUpdateWatch, now: DateTime<Utc>) -> bool {
    watch.alerted_at.is_none()
        && watch
            .alerting_at
            .is_some_and(|at| (now - at).to_std().unwrap_or_default() > STALE_CLAIM)
}

/// Takes the alert for `head`; conditional, so two instances sharing the database alert once.
async fn claim_head(db: &PgPool, key: &str, head: &str, now: DateTime<Utc>) -> sqlx::Result<bool> {
    let stale_before = now - chrono::Duration::from_std(STALE_CLAIM).unwrap_or_default();
    let claimed: Option<(String,)> = sqlx::query_as(
        "UPDATE pr_update_watches SET alerted_head_sha = $2, alerting_at = $3, alerted_at = NULL \
         WHERE ref_key = $1 AND (alerted_head_sha IS NULL OR alerted_head_sha <> $2 \
           OR (alerted_at IS NULL AND alerting_at < $4)) \
         RETURNING ref_key",
    )
    .bind(key)
    .bind(head)
    .bind(now)
    .bind(stale_before)
    .fetch_optional(db)
    .await?;
    Ok(claimed.is_some())
}

/// Marks the head's alert raised, or gives the claim back so the next run tries again.
async fn finish_claim(db: &PgPool, key: &str, head: &str, raised: bool) -> sqlx::Result<()> {
    let sql = if raised {
        "UPDATE pr_update_watches SET alerted_at = now() \
         WHERE ref_key = $1 AND alerted_head_sha = $2"
    } else {
        "UPDATE pr_update_watches SET alerted_head_sha = NULL \
         WHERE ref_key = $1 AND alerted_head_sha = $2"
    };
    sqlx::query(sql).bind(key).bind(head).execute(db).await?;
    Ok(())
}

/// The ready PRs in active review workspaces, one per PR. A PR in several
/// workspaces is watched in the one opened most recently.
async fn watched_prs(db: &PgPool) -> ReviewResult<Vec<ReviewWorkspacePr>> {
    let mut workspaces: Vec<_> = list_review_workspaces(db, false)
        .await?
        .into_iter()
        .filter(|ws| ws.workspace.status == WORKSPACE_ACTIVE)
        .collect();
    // Stable, so workspaces never opened keep the order they were listed in.
    workspaces.sort_by_key(|ws| {
        std::cmp::Reverse(
            ws.workspace
                .last_opened_at
                .map(|at| at.0.timestamp_millis())
                .unwrap_or(0),
        )
    });
    let mut seen = HashSet::new();
    let mut prs = Vec::new();
    for ws in workspaces {
        for pr in ws.prs {
            let pr = pr.0;
            if pr.status == "ready" && pr.head_sha.is_some() && seen.insert(pr.ref_key.clone()) {
                prs.push(pr);
            }
        }
    }
    Ok(prs)
}

/// Fetches the new head, runs "What's changed", and raises the item.
async fn alert_update(
    state: &AppState,
    watched: &ReviewWorkspacePr,
    head: &str,
    deps: &PrUpdateDeps,
) -> ReviewResult<()> {
    let db = state.db.pool()?;
    let (workspace_id, pr_id) = (watched.workspace_id, watched.id);
    let name = short_pr_name(&watched.pr_ref);
    let mut notes = Vec::new();

    let mut pr = get_review_pr(db, workspace_id, pr_id).await?;
    if pr.head_sha.as_deref() != Some(head) {
        pr = refresh_to(state, &pr, deps).await?;
    }
    // A push during the refresh can leave the checkout past `head`, which is fine.
    let on_new_commits = pr.head_sha != watched.head_sha || pr.head_sha.as_deref() == Some(head);
    if !on_new_commits {
        let in_use = Core::new(state).review_shell_is_running(pr.id);
        notes.push(match &pr.error {
            // Before the error, which can be left from an earlier refresh.
            _ if in_use => "A terminal is open in this PR's checkout, so the new commits haven't \
                been checked out. Save any changes you want to keep there, then refresh the PR in \
                its workspace."
                .to_string(),
            Some(error) => format!(
                "Fetching the new commits failed ({error}). Refresh the PR in its workspace."
            ),
            None => "The new commits haven't been fetched yet. Refresh the PR in its workspace."
                .to_string(),
        });
    }

    let mut lines = Vec::new();
    let since = if on_new_commits {
        since_summary(state, &pr, deps).await
    } else {
        None
    };
    if let Some(since) = &since {
        lines.push(since.line.clone());
    }
    let rereview = if on_new_commits {
        Some(
            whats_changed(
                state,
                &pr,
                since.as_ref().map(|s| s.commits.as_slice()),
                deps,
            )
            .await,
        )
    } else {
        None
    };
    match rereview.as_ref().and_then(|r| r.answer_lines.clone()) {
        Some(answer) => lines.extend(answer),
        None => {
            let changed = since.as_ref().map(|s| &s.changed_paths);
            if let Some(threads) = thread_summary(&pr.pr_ref, changed, deps).await {
                lines.push(threads);
            }
        }
    }
    if let Some(note) = rereview.and_then(|r| r.note) {
        lines.push(note);
    }

    let title = pr.title.trim();
    let first = if title.is_empty() {
        name
    } else {
        format!("{name}: {title}")
    };
    let body = std::iter::once(first)
        .chain(lines)
        .chain(notes)
        .collect::<Vec<_>>()
        .join("\n");
    raise_attention(
        db,
        RaiseAttention {
            body: Some(body),
            dedupe_key: Some(pr_updated_attention_key(&pr.ref_key)),
            nav_target: Some(AttentionNavTarget::ReviewWorkspace {
                workspace_id: workspace_id.to_string(),
                pr_id: pr_id.to_string(),
                tab: Some(ReviewWorkspaceTab::SinceReview),
            }),
            ..RaiseAttention::new(
                AttentionCategory::Review,
                RaisableKind::Action,
                "PR updated since your review",
            )
        },
    )
    .await?;
    Ok(())
}

struct SinceSummary {
    line: String,
    changed_paths: HashSet<String>,
    commits: Vec<ReviewCommit>,
}

/// What changed since the user's review, in a line, and the paths it touched.
async fn since_summary(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    deps: &PrUpdateDeps,
) -> Option<SinceSummary> {
    match review_since_review(state, pr.workspace_id, pr.id, deps.review.as_ref(), None).await {
        Ok(since) => {
            let changed_paths = since
                .files
                .iter()
                .flat_map(|f| std::iter::once(f.path.clone()).chain(f.old_path.clone()))
                .collect();
            let new_commits = since.commits.iter().filter(|c| c.is_new).count();
            let how = if since.rebased {
                ", rebased or force-pushed"
            } else if since.base_moved {
                ", base updated"
            } else {
                ""
            };
            Some(SinceSummary {
                line: format!(
                    "{} and {} changed since your review{how}.",
                    plural(new_commits, "new commit", "new commits"),
                    plural(since.files.len(), "file", "files"),
                ),
                changed_paths,
                commits: since.commits,
            })
        }
        Err(e) => {
            tracing::warn!(
                "[pr-updates] could not read what changed in {}: {e}",
                short_pr_name(&pr.pr_ref)
            );
            None
        }
    }
}

/// Moves the checkout to the PR's head, joining a refresh already running.
/// Returns the PR as it ends up.
async fn refresh_to(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    deps: &PrUpdateDeps,
) -> ReviewResult<ReviewWorkspacePr> {
    let db = state.db.pool()?;
    if let Err(e) = refresh_review_pr_unasked(state, pr.workspace_id, pr.id, &deps.review).await {
        // A refresh the user started is already moving it, or they have a
        // terminal open there; anything else is logged.
        if e.status() != Some(axum::http::StatusCode::CONFLICT) {
            tracing::warn!("[pr-updates] could not refresh: {e}");
            return get_review_pr(db, pr.workspace_id, pr.id).await;
        }
    }
    let key = pr.id.to_string();
    let _ = tokio::time::timeout(
        deps.refresh_wait,
        state.review_workspaces.progress.when_idle(&key),
    )
    .await;
    get_review_pr(db, pr.workspace_id, pr.id).await
}

/// Which of the user's review threads the new commits touch, and which are still open.
async fn thread_summary(
    pr_ref: &PrRef,
    changed: Option<&HashSet<String>>,
    deps: &PrUpdateDeps,
) -> Option<String> {
    let (detail, viewer) = match tokio::try_join!(
        deps.rereview.load_detail(pr_ref),
        deps.rereview.viewer(pr_ref)
    ) {
        Ok(both) => both,
        Err(e) => {
            tracing::warn!("[pr-updates] could not read the review threads: {e}");
            return None;
        }
    };
    let mine: Vec<_> = detail
        .review_threads
        .iter()
        .filter(|t| {
            t.comments
                .iter()
                .any(|c| same_identity(&c.author, c.author_id.as_deref(), &viewer))
        })
        .collect();
    if mine.is_empty() {
        return None;
    }
    let touched = mine
        .iter()
        .filter(|t| {
            t.is_outdated
                || t.path
                    .as_ref()
                    .is_some_and(|p| changed.is_some_and(|c| c.contains(p)))
        })
        .count();
    let open = mine.iter().filter(|t| !t.is_resolved).count();
    Some(format!(
        "Your threads: {touched} of {} touched by the new commits, {open} still open.",
        mine.len()
    ))
}

struct WhatsChanged {
    /// The run's answer as item lines, when it finished with one.
    answer_lines: Option<Vec<String>>,
    /// Why there is no answer, for the item.
    note: Option<String>,
}

fn no_answer(note: impl Into<String>) -> WhatsChanged {
    WhatsChanged {
        answer_lines: None,
        note: Some(note.into()),
    }
}

fn usd(amount: f64) -> String {
    format!("${amount:.2}")
}

/// The run summary a `latest_rereview` entry names, read again from the database.
async fn run_named(db: &PgPool, entry: &Value) -> sqlx::Result<Option<AgentRunSummary>> {
    match entry["id"].as_str().and_then(|id| Uuid::parse_str(id).ok()) {
        Some(id) => get_agent_run_summary(db, id).await,
        None => Ok(None),
    }
}

/// Runs "What's changed" over the new commits and waits for its answer, or
/// reuses a run that already covers them. The rules are the Since last review
/// tab's: a run over its budget waits for the user's go-ahead, and one past
/// what an agent can read doesn't run at all. After a run it started, it
/// starts no other for the PR until the user has looked, so an author pushing
/// small commits can't keep paid runs going.
async fn whats_changed(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    commits: Option<&[ReviewCommit]>,
    deps: &PrUpdateDeps,
) -> WhatsChanged {
    if pr.worktree_status != "ready" {
        return no_answer(
            "What's changed didn't run: the PR's checkout isn't ready. Refresh the PR in its workspace.",
        );
    }
    match run_whats_changed(state, pr, commits, deps).await {
        Ok(answer) => answer,
        Err(e @ ReviewWorkspaceError::Refused { .. }) => {
            no_answer(format!("What's changed didn't run: {e}."))
        }
        Err(e) => {
            tracing::error!("[pr-updates] What's changed failed: {e}");
            no_answer("What's changed failed. See Settings → Diagnostics.")
        }
    }
}

async fn run_whats_changed(
    state: &AppState,
    pr: &ReviewWorkspacePr,
    commits: Option<&[ReviewCommit]>,
    deps: &PrUpdateDeps,
) -> ReviewResult<WhatsChanged> {
    let db = state.db.pool()?;
    let latest = latest_rereview(
        state,
        pr.workspace_id,
        pr.id,
        deps.review.as_ref(),
        deps.rereview.as_ref(),
        None,
    )
    .await?;
    let run = if latest["lastSucceeded"]["current"].as_bool() == Some(true) {
        run_named(db, &latest["lastSucceeded"]["run"]).await?
    } else if latest["current"].as_bool() == Some(true)
        && latest["run"]["status"].as_str() == Some("running")
    {
        match run_named(db, &latest["run"]).await? {
            Some(run) => wait_for_run_end(state, run.id).await?,
            None => None,
        }
    } else {
        let size = &latest["size"];
        if size.is_null() {
            return Ok(no_answer(
                "What's changed didn't run: Yarvis couldn't work out how much changed. Start it from the Since last review tab.",
            ));
        }
        if size["overAgentBudget"].as_bool() == Some(true) {
            return Ok(no_answer(
                "What's changed didn't run: there's too much to read at once. Read the changes in the Since last review tab.",
            ));
        }
        if size["overBudget"].as_bool() == Some(true) {
            return Ok(no_answer(format!(
                "What's changed didn't run: it needs your go-ahead, since it would cost about {}, over its {} budget.",
                usd(size["estimatedCostUsd"].as_f64().unwrap_or(0.0)),
                usd(size["budgetUsd"].as_f64().unwrap_or(0.0)),
            )));
        }
        if let Some(unseen) = unseen_unattended_run(db, &pr.ref_key).await? {
            return Ok(no_answer(more_commits_note(
                commits,
                &unseen,
                pr.head_sha.as_deref(),
            )));
        }
        let _slot = state
            .review_prep
            .updates
            .rereview_slots
            .clone()
            .acquire_owned()
            .await
            .map_err(|e| ReviewWorkspaceError::internal(e.to_string()))?;
        let started = start_rereview(
            state,
            pr.workspace_id,
            pr.id,
            deps.review.as_ref(),
            deps.rereview.as_ref(),
            None,
        )
        .await?;
        if !started.existing {
            record_unattended_run(db, &pr.ref_key, &started.to_head_sha).await?;
        }
        wait_for_run_end(state, started.run_id).await?
    };
    Ok(match run {
        Some(run) if run.status == "succeeded" && run.result.is_some() => WhatsChanged {
            // The stored result is the checked answer, so it is already checked.
            answer_lines: Some(answer_lines(run.result.as_ref().unwrap_or(&Value::Null))),
            note: None,
        },
        Some(run) if run.status == "running" => no_answer(
            "What's changed is still running. Its answer will be in the Since last review tab.",
        ),
        Some(run) if run.status == "cancelled" => no_answer("What's changed was cancelled."),
        _ => no_answer("What's changed failed. See Settings → Diagnostics."),
    })
}

#[derive(sqlx::FromRow)]
struct UnattendedRun {
    unattended_run_at: Option<DateTime<Utc>>,
    unattended_head_sha: Option<String>,
    tab_opened_at: Option<DateTime<Utc>>,
}

/// The head of the job's last "What's changed" run for the PR, when the user
/// hasn't opened the Since last review tab or read the PR's item since it started.
async fn unseen_unattended_run(db: &PgPool, key: &str) -> sqlx::Result<Option<String>> {
    let watch: Option<UnattendedRun> = sqlx::query_as(
        "SELECT unattended_run_at, unattended_head_sha, tab_opened_at \
             FROM pr_update_watches WHERE ref_key = $1",
    )
    .bind(key)
    .fetch_optional(db)
    .await?;
    let Some(UnattendedRun {
        unattended_run_at: Some(ran_at),
        unattended_head_sha: Some(head_sha),
        tab_opened_at,
    }) = watch
    else {
        return Ok(None);
    };
    if tab_opened_at.is_some_and(|at| at > ran_at) {
        return Ok(None);
    }
    let read: Option<(Uuid,)> = sqlx::query_as(
        "SELECT id FROM attention_items WHERE session_key = $1 AND read_at > $2 LIMIT 1",
    )
    .bind(raised_session_key(
        AttentionSource::System,
        &pr_updated_attention_key(key),
    ))
    .bind(ran_at)
    .fetch_optional(db)
    .await?;
    Ok(if read.is_some() { None } else { Some(head_sha) })
}

async fn record_unattended_run(db: &PgPool, key: &str, head_sha: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE pr_update_watches SET unattended_run_at = now(), unattended_head_sha = $2 \
         WHERE ref_key = $1",
    )
    .bind(key)
    .bind(head_sha)
    .execute(db)
    .await?;
    Ok(())
}

/// How many commits the head is past the last run's, along first parents;
/// `None` when it isn't an ancestor.
fn commits_past(commits: &[ReviewCommit], from: &str, to: Option<&str>) -> Option<usize> {
    let by_sha: HashMap<&str, &ReviewCommit> =
        commits.iter().map(|c| (c.sha.as_str(), c)).collect();
    let mut count = 0;
    let mut sha = to?;
    while sha != from {
        let commit = by_sha.get(sha)?;
        count += 1;
        match commit.parents.first() {
            Some(parent) => sha = parent,
            None => return Some(count),
        }
    }
    Some(count)
}

fn more_commits_note(commits: Option<&[ReviewCommit]>, from: &str, to: Option<&str>) -> String {
    let count = commits.and_then(|c| commits_past(c, from, to));
    let what = match count {
        Some(n) if n > 0 => plural(n, "more commit", "more commits"),
        _ => "More commits".to_string(),
    };
    format!("{what} since the last What's changed. Open it to re-run.")
}

/// Waits for a run to end, reading it from the database so a run another
/// instance started counts too. Returns it still running past the deadline.
async fn wait_for_run_end(state: &AppState, id: Uuid) -> sqlx::Result<Option<AgentRunSummary>> {
    let db = state
        .db
        .pool()
        .map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
    // Waits out a run live in this process, which its own timeout bounds; one elsewhere is polled below.
    if let Some(mut events) = state.agent_runs.registry.follow(&id.to_string()) {
        while events.recv().await.is_some() {}
    }
    let deadline = tokio::time::Instant::now() + REREVIEW_WAIT;
    loop {
        let run = get_agent_run_summary(db, id).await?;
        let running = run.as_ref().is_some_and(|r| r.status == "running");
        if !running || tokio::time::Instant::now() > deadline {
            return Ok(run);
        }
        tokio::time::sleep(REREVIEW_POLL).await;
    }
}

/// The answer as counts; the agent's own words stay in the tab.
fn answer_lines(answer: &Value) -> Vec<String> {
    let mut lines = vec![if answer["verdict"] == "ready_to_approve" {
        "What's changed suggests it's ready to approve.".to_string()
    } else {
        "What's changed: needs another look.".to_string()
    }];
    let empty = Vec::new();
    let comments = answer["comments"].as_array().unwrap_or(&empty);
    if !comments.is_empty() {
        // Outstanding until addressed or its thread resolved, as `rereview::is_outstanding`.
        let open = comments
            .iter()
            .filter(|c| c["resolved"] != true && c["verdict"] != "addressed")
            .count();
        lines.push(format!(
            "Your comments: {} of {} addressed or resolved, {open} still open.",
            comments.len() - open,
            comments.len()
        ));
    }
    let changes = answer["newChanges"].as_array().unwrap_or(&empty);
    let to_read = changes
        .iter()
        .filter(|c| c["kind"] == "needs_review")
        .count();
    let minor = changes.len() - to_read;
    lines.push(if to_read > 0 {
        let minor = if minor > 0 {
            format!(", {minor} minor")
        } else {
            String::new()
        };
        format!(
            "Other changes: {} to read{minor}.",
            plural(to_read, "change", "changes")
        )
    } else {
        let minor = if minor > 0 {
            format!(" ({minor} minor)")
        } else {
            String::new()
        };
        format!("Other changes: nothing new to read{minor}.")
    });
    lines
}

pub fn pr_updates_job() -> JobDefinition {
    JobDefinition {
        name: "pr-updates".into(),
        description: "Every 5 minutes, check the PRs you reviewed in a review workspace for new commits, fetch them, run What's changed over them and tell you they're ready for another look.".into(),
        schedule: JobSchedule::Interval(Duration::from_secs(5 * 60)),
        lease: None,
        lane: JobLane::Independent,
        run: Arc::new(|ctx| {
            async move {
                let deps = PrUpdateDeps::for_state(&ctx.state);
                let result = run_pr_update_watch(&ctx.state, &deps, ctx.now)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(JobResult {
                    skipped: result.started.is_empty(),
                    detail: Some(format!(
                        "alerting on {}, {} settling",
                        result.started.len(),
                        result.settling
                    )),
                    cursor: None,
                })
            }
            .boxed()
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(sha: &str, parent: &str) -> ReviewCommit {
        ReviewCommit {
            sha: sha.into(),
            subject: String::new(),
            author: String::new(),
            date: String::new(),
            parents: vec![parent.into()],
            is_new: true,
            rebased_from: None,
        }
    }

    #[test]
    fn counts_commits_past_the_last_run_along_first_parents() {
        let commits = [commit("c", "b"), commit("b", "a"), commit("a", "z")];
        assert_eq!(commits_past(&commits, "a", Some("c")), Some(2));
        assert_eq!(commits_past(&commits, "x", Some("q")), None);
        assert_eq!(
            more_commits_note(Some(&commits), "a", Some("c")),
            "2 more commits since the last What's changed. Open it to re-run."
        );
        assert_eq!(
            more_commits_note(None, "a", Some("c")),
            "More commits since the last What's changed. Open it to re-run."
        );
    }
}
