//! Review prep: given a pull request, opens a review workspace for it (or uses
//! the one it is already in), runs the verification report, and only then
//! raises an attention item, with the verdict, the files to read first and an
//! estimated review time. A run that fails still raises one, marked failed.
//!
//! Each PR's row in `review_preps` records the workspace it went into and how
//! verification ended; `review_workspaces.opened_by` records which workspaces
//! this opened, which `archive.rs` archives once the user approved their PRs
//! rather than waiting for them to merge or close.
//!
//! It never runs the PR's setup script: that runs the PR's code unsandboxed,
//! and the user's go-ahead is given in the workspace for one script against one
//! commit. Nor does it confirm a run the kickoff would ask about (a large PR,
//! one over budget, or an unregistered repo); those wait for the user too.
//!
//! At most `max_ready` PRs hold a slot at once (see [`SLOT_STATES`]). Further
//! PRs go into the backlog (`backlog` rows), oldest first, with no workspace
//! yet, and start as slots free up. A stack starts whole, its open layers at
//! once, even past the limit; each layer holds a slot. A backlogged row is
//! distinct from a `queued` one, which has started and is waiting for a
//! verification slot.
//!
//! Verification itself runs through a per-process queue (below). A prep left
//! mid-way by a restart is picked up again by the `review-prep` job.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use serde::Serialize;
use sqlx::PgPool;
use tokio::task::JoinHandle;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::deps::ReviewPrepDeps;
use super::size_tier::{
    PrepTier, TierChoice, choose_prep_tier, start_story, story_note, tier_line,
};
use super::summary::{SectionResult, prep_body, summarize_prep};
use crate::AppState;
use crate::db_notify::DbNotice;
use crate::features::attention::hub::CHANNEL as ATTENTION_CHANNEL;
use crate::features::attention::nav_target::{AttentionNavTarget, ReviewWorkspaceTab};
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, RiskLevel, raise_attention, raised_session_key_prefix,
    resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::lib::keyed_lock::KeyedLockGuard;
use crate::features::parse_uuid;
use crate::features::pr::guide_run::GuideKickoff;
use crate::features::pr::types::{PrRef, ReviewerState};
use crate::features::review_workspaces::checklist::verification_checklist;
use crate::features::review_workspaces::kickoff::{find_review_workspace_pr, short_pr_name};
use crate::features::review_workspaces::queue::{
    QueueItemState, VerifyAndWaitOptions, VerifyOutcome, verify_and_wait,
};
use crate::features::review_workspaces::service::{
    ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr, add_review_pr, create_review_workspace,
    get_review_pr,
};
use yarvis_forge::github::ReviewCandidate;

pub const STATE_BACKLOG: &str = "backlog";
pub const STATE_QUEUED: &str = "queued";
pub const STATE_VERIFYING: &str = "verifying";
pub const STATE_READY: &str = "ready";
pub const STATE_NEEDS_GO_AHEAD: &str = "needs-go-ahead";
pub const STATE_FAILED: &str = "failed";
pub const STATE_RELEASED: &str = "released";
pub const STATE_DONE: &str = "done";

pub const IN_FLIGHT_STATES: [&str; 2] = [STATE_QUEUED, STATE_VERIFYING];

/// The preps that hold one of the `max_ready` slots: from when one starts
/// until the user is done with it. A failed one doesn't, so a broken PR can't
/// block the stream.
pub const SLOT_STATES: [&str; 4] = [
    STATE_QUEUED,
    STATE_VERIFYING,
    STATE_READY,
    STATE_NEEDS_GO_AHEAD,
];

/// The slot holders the user can be done with.
pub const RELEASABLE_STATES: [&str; 2] = [STATE_READY, STATE_NEEDS_GO_AHEAD];

/// A prep that ended and whose workspace is still open is left alone; the user re-runs it there.
const SETTLED_STATES: [&str; 4] = [
    STATE_READY,
    STATE_FAILED,
    STATE_NEEDS_GO_AHEAD,
    STATE_RELEASED,
];

/// Most other layers of a stack started along with the PR picked. Stacks in
/// practice are a handful of layers; this keeps someone pushing a long chain on
/// top of a PR from starting a paid report for each. The rest are backlogged.
const MAX_STACK_LAYERS_STARTED: usize = 10;

/// Most backlogged PRs asked about in one provider call.
const BACKLOG_LOOKUP_BATCH: usize = 25;

/// The lock every find-or-create and archive takes, so a stack's layers
/// prepped together share one workspace.
const PREP_LOCK: &str = "review-prep";

/// The dedupe key of a PR's attention item.
pub fn prep_attention_key(key: &str) -> String {
    format!("review-prep:{key}")
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ReviewPrepRow {
    pub id: Uuid,
    pub ref_key: String,
    #[sqlx(rename = "ref", json)]
    pub pr_ref: PrRef,
    pub workspace_id: Option<Uuid>,
    pub pr_id: Option<Uuid>,
    pub state: String,
    pub head_sha: Option<String>,
    pub verdict: Option<String>,
    pub note: Option<String>,
    pub attention_key: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub raised_at: Option<Timestamp>,
    pub risk: Option<String>,
    pub backlogged_at: Option<Timestamp>,
    pub requested_at: Option<Timestamp>,
}

/// Merged, closed or approved, the user's own, or one the user already
/// reviewed. Any submitted review counts, comment-only ones included: leaving
/// comments is acting on the PR. GitHub refuses an empty comment review, and an
/// unsubmitted draft never reaches `my_review_states`.
pub fn needs_no_review(pr: &ReviewCandidate, viewer: &str) -> bool {
    let p = &pr.involvement;
    p.merged
        || p.summary.state == "closed"
        || pr.review_decision == Some(yarvis_forge::types::pr::ReviewDecision::Approved)
        || p.summary.author == viewer
        || p.my_review_states.iter().any(|s| {
            matches!(
                s,
                ReviewerState::Approved
                    | ReviewerState::ChangesRequested
                    | ReviewerState::Commented
            )
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum PrepResult {
    #[serde(rename_all = "camelCase")]
    Queued {
        pr: String,
        workspace_id: Option<Uuid>,
        /// True when this call opened a new review workspace for it.
        created_workspace: bool,
        /// The other layers of its stack started with it.
        #[serde(skip_serializing_if = "Option::is_none")]
        stack: Option<Vec<String>>,
    },
    #[serde(rename_all = "camelCase")]
    AlreadyPreparing {
        pr: String,
        workspace_id: Option<Uuid>,
        created_workspace: bool,
    },
    #[serde(rename_all = "camelCase")]
    AlreadyPrepared {
        pr: String,
        workspace_id: Option<Uuid>,
        created_workspace: bool,
        /// How it ended.
        state: String,
    },
    /// In the backlog: `max_ready` PRs are already prepared or being prepared.
    Backlogged {
        pr: String,
        position: usize,
    },
    /// Not started: the repo isn't one the user registered, and registering it
    /// is the user's call.
    NeedsGoAhead {
        pr: String,
        reason: &'static str,
    },
    Error {
        pr: String,
        error: String,
    },
}

impl PrepResult {
    pub fn status(&self) -> &'static str {
        match self {
            Self::Queued { .. } => "queued",
            Self::AlreadyPreparing { .. } => "already-preparing",
            Self::AlreadyPrepared { .. } => "already-prepared",
            Self::Backlogged { .. } => "backlogged",
            Self::NeedsGoAhead { .. } => "needs-go-ahead",
            Self::Error { .. } => "error",
        }
    }
}

/// Per-process review prep state, on [`AppState`].
#[derive(Clone, Default)]
pub struct Prep {
    lock: crate::features::lib::keyed_lock::KeyedLock,
    queue: Arc<Mutex<Queue>>,
    background: Arc<Mutex<Vec<JoinHandle<()>>>>,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Waiting>,
    running: HashSet<Uuid>,
    pumping: bool,
}

struct Waiting {
    id: Uuid,
    deps: ReviewPrepDeps,
}

impl Prep {
    fn queue(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn in_background(&self, work: BoxFuture<'static, ()>) {
        let handle = tokio::spawn(work);
        let mut background = self.background.lock().unwrap_or_else(|e| e.into_inner());
        background.retain(|h| !h.is_finished());
        background.push(handle);
    }

    async fn locked(&self) -> KeyedLockGuard {
        self.lock.lock(PREP_LOCK).await
    }

    /// Whether this process has the prep queued or running.
    pub fn is_in_flight(&self, id: Uuid) -> bool {
        let q = self.queue();
        q.running.contains(&id) || q.waiting.iter().any(|w| w.id == id)
    }

    /// Resolves once every prep this process queued has ended. For tests.
    pub async fn settled(&self) {
        loop {
            let handles: Vec<JoinHandle<()>> =
                std::mem::take(&mut *self.background.lock().unwrap_or_else(|e| e.into_inner()));
            if handles.is_empty() {
                if self.queue().waiting.is_empty() {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                continue;
            }
            for handle in handles {
                let _ = handle.await;
            }
        }
    }
}

/// Runs `work` while no prep can pick or create a workspace, so archiving
/// can't race a stack layer being added to the workspace it is archiving.
pub async fn while_no_prep_places<T>(state: &AppState, work: impl Future<Output = T>) -> T {
    let _guard = state.review_prep.prep.locked().await;
    work.await
}

/// Prepares `pr` for review, or says why it won't. Answers once the workspace
/// exists and the PR is queued for verification, or once it is in the backlog;
/// verification and the attention item follow in the background.
pub async fn prep_review(
    state: &AppState,
    pr: &PrRef,
    deps: &ReviewPrepDeps,
) -> ReviewResult<PrepResult> {
    let name = short_pr_name(pr);
    let _guard = state.review_prep.prep.locked().await;
    let db = state.db.pool()?;
    let key = pr.key();
    let existing = prep_by_key(db, &key).await?;
    let found = find_review_workspace_pr(state, pr).await?;

    if let Some(existing) = &existing {
        if existing.state == STATE_BACKLOG {
            start_backlogged_soon(state, deps);
            return Ok(PrepResult::Backlogged {
                pr: name,
                position: backlog_position(db, existing.id).await?,
            });
        }
        if IN_FLIGHT_STATES.contains(&existing.state.as_str()) {
            // Left alone: if a restart dropped it from the queue, the review-prep job requeues it.
            return Ok(PrepResult::AlreadyPreparing {
                pr: name,
                workspace_id: existing.workspace_id,
                created_workspace: false,
            });
        }
        if let Some((workspace_id, _)) = found
            && existing.workspace_id == Some(workspace_id)
            && SETTLED_STATES.contains(&existing.state.as_str())
        {
            return Ok(PrepResult::AlreadyPrepared {
                pr: name,
                workspace_id: existing.workspace_id,
                created_workspace: false,
                state: existing.state.clone(),
            });
        }
    }
    if found.is_none() && !is_registered(pr, deps).await? {
        return Ok(PrepResult::NeedsGoAhead {
            pr: name,
            reason: "unregistered-repo",
        });
    }

    let max_ready = deps.hooks.prep_config().await.max_ready;
    let full = slots_in_use(db).await? >= max_ready as i64;
    // Behind older backlogged PRs even when a slot is free, so a new pick can't jump them.
    if full || !backlog_preps(db).await?.is_empty() {
        let row = add_to_backlog(db, pr, true).await?;
        if !full {
            start_backlogged_soon(state, deps);
        }
        return Ok(PrepResult::Backlogged {
            pr: name,
            position: backlog_position(db, row.id).await?,
        });
    }
    start_with_stack(state, pr, deps, true).await
}

async fn is_registered(pr: &PrRef, deps: &ReviewPrepDeps) -> ReviewResult<bool> {
    deps.hooks
        .is_registered(pr)
        .await
        .map_err(ReviewWorkspaceError::internal)
}

async fn prep_by_key(db: &PgPool, key: &str) -> sqlx::Result<Option<ReviewPrepRow>> {
    sqlx::query_as("SELECT * FROM review_preps WHERE ref_key = $1")
        .bind(key)
        .fetch_optional(db)
        .await
}

/// How many preps hold a slot.
pub async fn slots_in_use(db: &PgPool) -> sqlx::Result<i64> {
    let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM review_preps WHERE state = ANY($1)")
        .bind(&SLOT_STATES[..])
        .fetch_one(db)
        .await?;
    Ok(n)
}

/// `requested` is set when `prep_review` was called for this PR, as opposed to
/// a stack layer coming along with one: only those count toward a heads-down
/// pass's prep limit.
async fn add_to_backlog(db: &PgPool, pr: &PrRef, requested: bool) -> sqlx::Result<ReviewPrepRow> {
    let key = pr.key();
    sqlx::query_as(
        "INSERT INTO review_preps \
           (ref_key, ref, attention_key, workspace_id, pr_id, state, verdict, risk, note, \
            head_sha, backlogged_at, updated_at, requested_at) \
         VALUES ($1, $2, $3, NULL, NULL, 'backlog', NULL, NULL, NULL, NULL, now(), now(), \
                 CASE WHEN $4 THEN now() END) \
         ON CONFLICT (ref_key) DO UPDATE SET \
           ref = EXCLUDED.ref, workspace_id = NULL, pr_id = NULL, state = 'backlog', \
           verdict = NULL, risk = NULL, note = NULL, head_sha = NULL, \
           backlogged_at = EXCLUDED.backlogged_at, updated_at = EXCLUDED.updated_at, \
           requested_at = CASE WHEN $4 THEN EXCLUDED.requested_at ELSE review_preps.requested_at END \
         RETURNING *",
    )
    .bind(&key)
    .bind(sqlx::types::Json(pr))
    .bind(prep_attention_key(&key))
    .bind(requested)
    .fetch_one(db)
    .await
}

/// The `backlog` rows, oldest first, which is the order they start in.
pub async fn backlog_preps(db: &PgPool) -> sqlx::Result<Vec<ReviewPrepRow>> {
    sqlx::query_as(
        "SELECT * FROM review_preps WHERE state = 'backlog' \
         ORDER BY backlogged_at ASC, created_at ASC",
    )
    .fetch_all(db)
    .await
}

/// 1 for the next to start.
async fn backlog_position(db: &PgPool, id: Uuid) -> sqlx::Result<usize> {
    let backlog = backlog_preps(db).await?;
    Ok(backlog
        .iter()
        .position(|b| b.id == id)
        .map_or(backlog.len(), |i| i + 1))
}

/// Starts `pr`, then the other open layers of its stack, so the stack is
/// reviewed together. A layer starts only if review prep has no row for it or
/// has it in the backlog: one the user already finished with stays finished.
/// Layers that don't need the user's review are skipped, since the scout never
/// vetted them. Runs under the prep lock.
async fn start_with_stack(
    state: &AppState,
    pr: &PrRef,
    deps: &ReviewPrepDeps,
    requested: bool,
) -> ReviewResult<PrepResult> {
    let db = state.db.pool()?;
    let layers = read_stack(pr, deps).await;
    let mut result = start_prep(state, pr, &layers, deps, requested).await?;
    if !matches!(result, PrepResult::Queued { .. }) {
        return Ok(result);
    }
    let key = pr.key();
    let others: Vec<PrRef> = layers.into_iter().filter(|l| l.key() != key).collect();
    if others.is_empty() {
        return Ok(result);
    }
    let skip = which_need_no_review(&others, deps).await;
    let mut stack = Vec::new();
    let all_layers: Vec<PrRef> = std::iter::once(pr.clone())
        .chain(others.iter().cloned())
        .collect();
    for layer in &others {
        let layer_key = layer.key();
        if skip.contains(&layer_key) {
            continue;
        }
        let existing = prep_by_key(db, &layer_key).await?;
        if existing.as_ref().is_some_and(|e| e.state != STATE_BACKLOG) {
            continue;
        }
        if stack.len() >= MAX_STACK_LAYERS_STARTED {
            if existing.is_none() {
                add_to_backlog(db, layer, false).await?;
            }
            continue;
        }
        if let PrepResult::Queued { pr, .. } =
            start_prep(state, layer, &all_layers, deps, false).await?
        {
            stack.push(pr);
        }
    }
    if !stack.is_empty()
        && let PrepResult::Queued { stack: s, .. } = &mut result
    {
        *s = Some(stack);
    }
    Ok(result)
}

/// The open layers of `pr`'s stack, bottom first; empty when it has none or can't be read.
async fn read_stack(pr: &PrRef, deps: &ReviewPrepDeps) -> Vec<PrRef> {
    if !matches!(pr, PrRef::Github { .. }) {
        return Vec::new();
    }
    match deps.hooks.load_stack(pr).await {
        Ok(layers) => layers,
        Err(e) => {
            // A stack that can't be read is reviewed on its own, as an unstacked PR is.
            tracing::error!("[review-prep] could not read the stack: {e}");
            Vec::new()
        }
    }
}

/// The ref keys of `refs` the provider says don't need the user's review,
/// asked in batches. An answer it can't give counts as needing review, so
/// nothing is dropped on a guess.
pub async fn which_need_no_review(refs: &[PrRef], deps: &ReviewPrepDeps) -> HashSet<String> {
    let mut found = HashSet::new();
    for batch in refs.chunks(BACKLOG_LOOKUP_BATCH) {
        match deps.hooks.not_needing_review(batch).await {
            Ok(answer) => found.extend(answer.unwrap_or_default()),
            Err(e) => {
                tracing::error!("[review-prep] could not read the PRs' review state: {e}");
                break;
            }
        }
    }
    found
}

/// Opens or picks `pr`'s workspace and queues its verification. Runs under the prep lock.
async fn start_prep(
    state: &AppState,
    pr: &PrRef,
    layers: &[PrRef],
    deps: &ReviewPrepDeps,
    requested: bool,
) -> ReviewResult<PrepResult> {
    let db = state.db.pool()?;
    let name = short_pr_name(pr);
    let key = pr.key();
    let mut created_workspace = false;
    let (workspace_id, pr_id) = match find_review_workspace_pr(state, pr).await? {
        Some(found) => found,
        None => match stack_host(db, pr, layers).await? {
            Some(host) => {
                let added = add_review_pr(state, host, pr, &deps.kickoff.review).await?;
                (host, added.id)
            }
            None => {
                let ws = create_review_workspace(
                    state,
                    &name,
                    std::slice::from_ref(pr),
                    Some("review-prep"),
                    &deps.kickoff.review,
                )
                .await?;
                let Some(first) = ws.prs.first() else {
                    return Ok(PrepResult::Error {
                        pr: name,
                        error: "the review workspace has no PR in it".into(),
                    });
                };
                created_workspace = true;
                (ws.workspace.id, first.id)
            }
        },
    };

    let (id,): (Uuid,) = sqlx::query_as(
        "INSERT INTO review_preps \
           (ref_key, ref, attention_key, workspace_id, pr_id, state, verdict, risk, note, \
            head_sha, backlogged_at, updated_at, requested_at) \
         VALUES ($1, $2, $3, $4, $5, 'queued', NULL, NULL, NULL, NULL, NULL, now(), \
                 CASE WHEN $6 THEN now() END) \
         ON CONFLICT (ref_key) DO UPDATE SET \
           ref = EXCLUDED.ref, workspace_id = EXCLUDED.workspace_id, pr_id = EXCLUDED.pr_id, \
           state = 'queued', verdict = NULL, risk = NULL, note = NULL, head_sha = NULL, \
           backlogged_at = NULL, updated_at = EXCLUDED.updated_at, \
           requested_at = CASE WHEN $6 THEN EXCLUDED.requested_at ELSE review_preps.requested_at END \
         RETURNING id",
    )
    .bind(&key)
    .bind(sqlx::types::Json(pr))
    .bind(prep_attention_key(&key))
    .bind(workspace_id)
    .bind(pr_id)
    .bind(requested)
    .fetch_one(db)
    .await?;
    enqueue_prep(state, id, deps);
    Ok(PrepResult::Queued {
        pr: name,
        workspace_id: Some(workspace_id),
        created_workspace,
        stack: None,
    })
}

/// The review workspace that review prep opened for another open layer of
/// `pr`'s stack, so a stack is reviewed in one place. A layer the user opened
/// by hand doesn't count: adding to their workspace would change what they
/// set up.
async fn stack_host(db: &PgPool, pr: &PrRef, layers: &[PrRef]) -> sqlx::Result<Option<Uuid>> {
    let key = pr.key();
    let keys: Vec<String> = layers
        .iter()
        .map(PrRef::key)
        .filter(|k| *k != key)
        .collect();
    if keys.is_empty() {
        return Ok(None);
    }
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT w.id FROM review_workspace_prs p \
         JOIN review_workspaces w ON w.id = p.workspace_id \
         WHERE p.ref_key = ANY($1) AND w.status = 'active' AND w.opened_by = 'review-prep' \
         LIMIT 1",
    )
    .bind(&keys)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(id,)| id))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BacklogResult {
    pub started: usize,
    pub dropped: usize,
}

/// Drops backlogged PRs that don't need the user's review any more, then
/// starts the rest, oldest first, while slots are free. One whose repo is no
/// longer registered leaves the backlog too. `started` doesn't count stack
/// layers started along with a PR.
pub async fn start_backlogged_preps(
    state: &AppState,
    deps: &ReviewPrepDeps,
) -> ReviewResult<BacklogResult> {
    let db = state.db.pool()?;
    let backlog = backlog_preps(db).await?;
    if backlog.is_empty() {
        return Ok(BacklogResult::default());
    }
    // Asked before taking the lock, so a slow provider doesn't hold up a prep the user asked for.
    let refs: Vec<PrRef> = backlog.iter().map(|r| r.pr_ref.clone()).collect();
    let skip = which_need_no_review(&refs, deps).await;
    let _guard = state.review_prep.prep.locked().await;
    let mut result = BacklogResult::default();
    for row in &backlog {
        if skip.contains(&row.ref_key)
            && drop_from_backlog(db, row.id, "It no longer needed your review.").await?
        {
            result.dropped += 1;
        }
    }
    let max_ready = deps.hooks.prep_config().await.max_ready as i64;
    for next in backlog_preps(db).await? {
        if slots_in_use(db).await? >= max_ready {
            break;
        }
        // Claimed by moving it to `queued`, so another instance sharing the
        // database can't start it too. A stack layer started earlier in this
        // loop has already left the backlog.
        let claimed: Option<ReviewPrepRow> = sqlx::query_as(
            "UPDATE review_preps SET state = 'queued', updated_at = now() \
             WHERE id = $1 AND state = 'backlog' RETURNING *",
        )
        .bind(next.id)
        .fetch_optional(db)
        .await?;
        let Some(row) = claimed else { continue };
        match start_claimed(state, &row, deps).await {
            Ok(Some(note)) => {
                leave_backlog(db, row.id, &note).await?;
                result.dropped += 1;
            }
            Ok(None) => result.started += 1,
            Err(e) => {
                // To the back, so a PR that fails every time can't hold up the
                // rest. Stopping here means a provider that is down is tried
                // once per drain.
                tracing::error!(
                    "[review-prep] could not start {}: {e}",
                    short_pr_name(&row.pr_ref)
                );
                sqlx::query(
                    "UPDATE review_preps SET state = 'backlog', backlogged_at = now(), \
                     updated_at = now() \
                     WHERE id = $1 AND state = 'queued' AND workspace_id IS NULL",
                )
                .bind(row.id)
                .execute(db)
                .await?;
                break;
            }
        }
    }
    Ok(result)
}

/// Starts a PR claimed from the backlog. `Some(note)` when it can't start and
/// leaves the backlog instead.
async fn start_claimed(
    state: &AppState,
    row: &ReviewPrepRow,
    deps: &ReviewPrepDeps,
) -> ReviewResult<Option<String>> {
    if find_review_workspace_pr(state, &row.pr_ref)
        .await?
        .is_none()
        && !is_registered(&row.pr_ref, deps).await?
    {
        return Ok(Some("Its repo is no longer registered.".into()));
    }
    Ok(
        match start_with_stack(state, &row.pr_ref, deps, false).await? {
            PrepResult::Error { error, .. } => Some(error),
            _ => None,
        },
    )
}

/// Ends a PR claimed from the backlog that couldn't start.
async fn leave_backlog(db: &PgPool, id: Uuid, note: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE review_preps SET state = 'done', note = $2, backlogged_at = NULL, \
         updated_at = now() WHERE id = $1 AND workspace_id IS NULL",
    )
    .bind(id)
    .bind(note)
    .execute(db)
    .await?;
    Ok(())
}

/// Takes a PR out of the backlog. Only while it is still there, so a PR
/// started since stays started.
pub async fn drop_from_backlog(db: &PgPool, id: Uuid, note: &str) -> sqlx::Result<bool> {
    let row: Option<(Uuid,)> = sqlx::query_as(
        "UPDATE review_preps SET state = 'done', note = $2, backlogged_at = NULL, \
         updated_at = now() WHERE id = $1 AND state = 'backlog' RETURNING id",
    )
    .bind(id)
    .bind(note)
    .fetch_optional(db)
    .await?;
    Ok(row.is_some())
}

/// Frees a prepared PR's slot when the user is done with it but its workspace
/// stays open. Only from a settled state, so a prep running again isn't cut
/// short. Resolves its item when the reason wasn't the user dismissing it.
pub async fn release_prep(
    db: &PgPool,
    id: Uuid,
    note: &str,
    resolve_item: bool,
) -> sqlx::Result<bool> {
    let row: Option<(String,)> = sqlx::query_as(
        "UPDATE review_preps SET state = 'released', note = $2, updated_at = now() \
         WHERE id = $1 AND state = ANY($3) RETURNING attention_key",
    )
    .bind(id)
    .bind(note)
    .bind(&RELEASABLE_STATES[..])
    .fetch_optional(db)
    .await?;
    let Some((attention_key,)) = row else {
        return Ok(false);
    };
    if resolve_item {
        resolve_raised_attention(db, &attention_key, AttentionSource::System).await?;
    }
    Ok(true)
}

/// Starts backlogged PRs in the background; failures are logged.
pub fn start_backlogged_soon(state: &AppState, deps: &ReviewPrepDeps) {
    let (task_state, deps) = (state.clone(), deps.clone());
    state.review_prep.prep.in_background(Box::pin(async move {
        if let Err(e) = start_backlogged_preps(&task_state, &deps).await {
            tracing::error!("[review-prep] could not start backlogged PRs: {e}");
        }
    }));
}

/// Frees a prepared PR's slot as soon as the user dismisses its attention
/// item, and starts the next backlogged PR. Opening the item only marks it
/// read, which keeps the slot. The `review-prep` job does the same for a
/// dismissal this process didn't hear of. Runs as long as the server does.
pub fn watch_prep_dismissals(state: &AppState) {
    let mut notices = state.db_notify.subscribe(ATTENTION_CHANNEL);
    let state = state.clone();
    tokio::spawn(async move {
        loop {
            let id = match notices.recv().await {
                Ok(DbNotice::RowChanged(id)) => id,
                Ok(_) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            };
            let Some(id) = parse_uuid(&id) else { continue };
            if let Err(e) = release_dismissed(&state, id).await {
                tracing::error!("[review-prep] could not release a dismissed prep: {e}");
            }
        }
    });
}

/// Releases the prep whose item `item_id` is, if the user dismissed it.
async fn release_dismissed(state: &AppState, item_id: Uuid) -> ReviewResult<()> {
    let db = state.db.pool()?;
    let prep: Option<(Uuid,)> = sqlx::query_as(
        "SELECT p.id FROM attention_items a \
         JOIN review_preps p ON a.session_key = $2 || p.attention_key \
         WHERE a.id = $1 AND a.status = 'dismissed'",
    )
    .bind(item_id)
    .bind(raised_session_key_prefix(AttentionSource::System))
    .fetch_optional(db)
    .await?;
    let Some((id,)) = prep else { return Ok(()) };
    if release_prep(db, id, "You dismissed it.", false).await? {
        start_backlogged_soon(state, &ReviewPrepDeps::for_state(state));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The queue
// ---------------------------------------------------------------------------

/// Queues a prep row to run once a verification slot is free.
pub fn enqueue_prep(state: &AppState, id: Uuid, deps: &ReviewPrepDeps) {
    let prep = &state.review_prep.prep;
    {
        let mut q = prep.queue();
        if q.running.contains(&id) || q.waiting.iter().any(|w| w.id == id) {
            return;
        }
        q.waiting.push_back(Waiting {
            id,
            deps: deps.clone(),
        });
    }
    prep.in_background(pump(state.clone()));
}

fn pump(state: AppState) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        let prep = &state.review_prep.prep;
        {
            let mut q = prep.queue();
            if q.pumping {
                return;
            }
            q.pumping = true;
        }
        loop {
            let Some(deps) = prep.queue().waiting.front().map(|w| w.deps.clone()) else {
                // Checked again under the lock, so an item queued since isn't stranded.
                let mut q = prep.queue();
                if q.waiting.is_empty() {
                    q.pumping = false;
                    return;
                }
                continue;
            };
            let max = deps.hooks.prep_config().await.max_concurrent_verifications;
            let next = {
                let mut q = prep.queue();
                if q.running.len() >= max {
                    q.pumping = false;
                    return;
                }
                let Some(next) = q.waiting.pop_front() else {
                    continue;
                };
                q.running.insert(next.id);
                next
            };
            prep.in_background(run_queued(state.clone(), next));
        }
    })
}

fn run_queued(state: AppState, next: Waiting) -> BoxFuture<'static, ()> {
    Box::pin(async move {
        if let Err(e) = run_prep(&state, next.id, &next.deps).await {
            tracing::error!("[review-prep] a prep failed to start: {e}");
        }
        let prep = &state.review_prep.prep;
        prep.queue().running.remove(&next.id);
        prep.in_background(pump(state.clone()));
        // A prep that failed or found its workspace closed frees its slot.
        start_backlogged_soon(&state, &next.deps);
    })
}

async fn set_state(db: &PgPool, id: Uuid, state: &str, note: Option<&str>) -> sqlx::Result<()> {
    sqlx::query("UPDATE review_preps SET state = $2, note = $3, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(state)
        .bind(note)
        .execute(db)
        .await?;
    Ok(())
}

async fn run_prep(state: &AppState, id: Uuid, deps: &ReviewPrepDeps) -> ReviewResult<()> {
    let db = state.db.pool()?;
    // Claimed from `queued`, so a prep another instance requeued and took runs once.
    let row: Option<ReviewPrepRow> = sqlx::query_as(
        "UPDATE review_preps SET state = 'verifying', updated_at = now() \
         WHERE id = $1 AND state = 'queued' RETURNING *",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else { return Ok(()) };
    if let Err(e) = verify_prep(state, &row, deps).await {
        tracing::error!("[review-prep] {} failed: {e}", short_pr_name(&row.pr_ref));
        let target = row.workspace_id.zip(row.pr_id);
        if let Err(e) = raise_failed(
            db,
            &row,
            target,
            "Preparing it failed. See Settings → Diagnostics.",
        )
        .await
        {
            tracing::error!("[review-prep] could not report the failure: {e}");
        }
    }
    Ok(())
}

async fn verify_prep(
    state: &AppState,
    row: &ReviewPrepRow,
    deps: &ReviewPrepDeps,
) -> ReviewResult<()> {
    let db = state.db.pool()?;
    // A workspace the user closed while this waited its turn stays closed:
    // the kickoff would otherwise open a new one in their name.
    let found = find_review_workspace_pr(state, &row.pr_ref).await?;
    let Some((workspace_id, pr_id)) = found.filter(|(ws, _)| Some(*ws) == row.workspace_id) else {
        set_state(
            db,
            row.id,
            STATE_DONE,
            Some("Its review workspace was closed."),
        )
        .await?;
        return Ok(());
    };
    let tier = choose_prep_tier(state, workspace_id, pr_id, deps).await?;
    let story = if tier.tier == PrepTier::Big {
        Some(start_story(&row.pr_ref, deps).await)
    } else {
        None
    };
    let outcome = verify_and_wait(
        state,
        &row.pr_ref,
        &deps.kickoff,
        VerifyAndWaitOptions {
            sections: tier.sections.clone(),
            // Nobody is watching, so a PR's code may not run unasked.
            user_asked: false,
            ..VerifyAndWaitOptions::default()
        },
        &|| false,
        &|runs| deps.hooks.checks_joined(&row.pr_ref, runs),
    )
    .await?;
    finish_prep(state, row, outcome, deps, &tier, story.as_ref()).await
}

async fn finish_prep(
    state: &AppState,
    row: &ReviewPrepRow,
    outcome: VerifyOutcome,
    deps: &ReviewPrepDeps,
    tier: &TierChoice,
    story: Option<&GuideKickoff>,
) -> ReviewResult<()> {
    let db = state.db.pool()?;
    let name = short_pr_name(&row.pr_ref);
    let Some((workspace_id, pr_id)) = find_review_workspace_pr(state, &row.pr_ref).await? else {
        // The user removed the PR or archived the workspace while it ran.
        set_state(
            db,
            row.id,
            STATE_DONE,
            Some("Its review workspace was closed."),
        )
        .await?;
        return Ok(());
    };
    let target = Some((workspace_id, pr_id));
    sqlx::query("UPDATE review_preps SET workspace_id = $2, pr_id = $3 WHERE id = $1")
        .bind(row.id)
        .bind(workspace_id)
        .bind(pr_id)
        .execute(db)
        .await?;
    if outcome.state == QueueItemState::NeedsConfirmation {
        let note = format!(
            "{} Run the checks from its review workspace.",
            outcome.note.as_deref().unwrap_or("It needs your go-ahead.")
        );
        set_state(db, row.id, STATE_NEEDS_GO_AHEAD, Some(&note)).await?;
        raise(
            db,
            row,
            target,
            "Review prep needs your go-ahead",
            &format!("{name}: {note}"),
            None,
        )
        .await?;
        return Ok(());
    }
    if outcome.state != QueueItemState::Done {
        let reason = outcome
            .note
            .as_deref()
            .unwrap_or("Verification was cancelled.");
        raise_failed(db, row, target, reason).await?;
        return Ok(());
    }

    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    let registry = &state.agent_runs.registry;
    let checklist = verification_checklist(
        state,
        workspace_id,
        pr_id,
        deps.kickoff.review.as_ref(),
        deps.kickoff.verification.as_ref(),
        |id| registry.is_live(&id.to_string()),
    )
    .await?;
    let items: Vec<SectionResult> = checklist
        .items
        .iter()
        .map(|i| SectionResult {
            section: i.section,
            current: i.result.as_ref().is_some_and(|r| r.current),
        })
        .collect();
    let summary = summarize_prep(
        checklist.report.as_ref(),
        &items,
        checklist.size.as_ref().map(|s| (s.files, s.changed_lines)),
        &tier.sections,
    );
    let title = pr.title.trim();
    let mut body = prep_body(&name, (!title.is_empty()).then_some(title), &summary);
    let story = match story {
        Some(story) => Some(story_note(state, &row.pr_ref, story).await),
        None => None,
    };
    body.push('\n');
    body.push_str(&tier_line(tier, story.as_deref()));
    if setup_waiting(&pr, deps).await {
        body.push_str(
            "\nIts setup script hasn't run: it runs the PR's code, so it waits for your go-ahead in the workspace.",
        );
    }
    let risk = checklist
        .report
        .as_ref()
        .and_then(|r| r.get("risk"))
        .and_then(|r| r.get("level"))
        .and_then(|l| serde_json::from_value::<RiskLevel>(l.clone()).ok());
    sqlx::query(
        "UPDATE review_preps SET state = 'ready', verdict = $2, risk = $3, head_sha = $4, \
         note = NULL, updated_at = now() WHERE id = $1",
    )
    .bind(row.id)
    .bind(summary.verdict.as_str())
    .bind(risk.map(RiskLevel::as_str))
    .bind(&checklist.head_sha)
    .execute(db)
    .await?;
    raise(db, row, target, "Ready for review", &body, risk).await?;
    Ok(())
}

/// Whether the repo has a setup script the user hasn't agreed to for this commit.
async fn setup_waiting(pr: &ReviewWorkspacePr, deps: &ReviewPrepDeps) -> bool {
    if pr.setup_consent.is_some() && pr.setup_head_sha == pr.head_sha {
        return false;
    }
    match deps.kickoff.review.setup_script_for(&pr.pr_ref).await {
        Ok(script) => script.is_some(),
        Err(e) => {
            tracing::error!("[review-prep] could not read the setup script: {e}");
            false
        }
    }
}

async fn raise_failed(
    db: &PgPool,
    row: &ReviewPrepRow,
    target: Option<(Uuid, Uuid)>,
    reason: &str,
) -> sqlx::Result<()> {
    set_state(db, row.id, STATE_FAILED, Some(reason)).await?;
    let body = format!("{}: {reason}", short_pr_name(&row.pr_ref));
    raise(db, row, target, "Review prep failed", &body, None).await
}

/// Raises (or refreshes) the PR's one item. The title is always ours; the
/// PR's own text is in the body.
async fn raise(
    db: &PgPool,
    row: &ReviewPrepRow,
    target: Option<(Uuid, Uuid)>,
    title: &str,
    body: &str,
    risk: Option<RiskLevel>,
) -> sqlx::Result<()> {
    raise_attention(
        db,
        RaiseAttention {
            body: Some(body.to_string()),
            risk,
            dedupe_key: Some(row.attention_key.clone()),
            nav_target: target.map(
                |(workspace_id, pr_id)| AttentionNavTarget::ReviewWorkspace {
                    workspace_id: workspace_id.to_string(),
                    pr_id: pr_id.to_string(),
                    tab: Some(ReviewWorkspaceTab::Verification),
                },
            ),
            ..RaiseAttention::new(AttentionCategory::Review, RaisableKind::Action, title)
        },
    )
    .await?;
    sqlx::query("UPDATE review_preps SET raised_at = now() WHERE id = $1")
        .bind(row.id)
        .execute(db)
        .await?;
    Ok(())
}

/// Preps still queued or verifying, for the job to pick up after a restart.
pub async fn in_flight_preps(db: &PgPool) -> sqlx::Result<Vec<ReviewPrepRow>> {
    sqlx::query_as("SELECT * FROM review_preps WHERE state = ANY($1)")
        .bind(&IN_FLIGHT_STATES[..])
        .fetch_all(db)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use yarvis_forge::types::pr::ReviewDecision;

    fn pr(
        merged: bool,
        state: &str,
        author: &str,
        decision: Option<ReviewDecision>,
        mine: Vec<ReviewerState>,
    ) -> ReviewCandidate {
        serde_json::from_value(serde_json::json!({
            "summary": {
                "number": 1, "title": "", "url": "", "owner": "o", "repo": "r",
                "author": author, "draft": false, "state": state,
                "createdAt": "", "updatedAt": "",
            },
            "merged": merged,
            "myReviewStates": mine,
            "approvals": 0,
            "changesRequested": 0,
            "reviewDecision": decision,
            "changedLines": 1,
            "changedFiles": 1,
        }))
        .unwrap()
    }

    fn open() -> ReviewCandidate {
        pr(
            false,
            "open",
            "them",
            Some(ReviewDecision::ReviewRequired),
            vec![],
        )
    }

    #[test]
    fn is_true_once_a_pr_is_merged_closed_approved_the_users_own_or_reviewed_by_them() {
        let req = Some(ReviewDecision::ReviewRequired);
        assert!(needs_no_review(
            &pr(true, "open", "them", req, vec![]),
            "me"
        ));
        assert!(needs_no_review(
            &pr(false, "closed", "them", req, vec![]),
            "me"
        ));
        assert!(needs_no_review(
            &pr(
                false,
                "open",
                "them",
                Some(ReviewDecision::Approved),
                vec![]
            ),
            "me"
        ));
        assert!(needs_no_review(&pr(false, "open", "me", req, vec![]), "me"));
        for state in [
            ReviewerState::ChangesRequested,
            ReviewerState::Approved,
            // Leaving comments is acting on the PR, as much as approving it.
            ReviewerState::Commented,
        ] {
            assert!(needs_no_review(
                &pr(false, "open", "them", req, vec![state]),
                "me"
            ));
        }
    }

    #[test]
    fn is_false_for_an_open_pr_waiting_on_the_user_or_one_someone_else_only_commented_on() {
        assert!(!needs_no_review(&open(), "me"));
    }
}
