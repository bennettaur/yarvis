//! The upkeep review prep needs between passes:
//!
//! - Archives a review workspace that review prep opened once every PR in it is
//!   approved by the user, merged or closed. Any other review workspace is
//!   archived once every PR in it is merged or closed. This is the only
//!   archiving the user doesn't confirm.
//! - Leaves a workspace alone when a checkout has uncommitted changes or
//!   commits of its own, a terminal is open in one, or an Ask Claude session
//!   was started in it, and asks the user once instead.
//! - Resolves a prepared PR's attention item once its workspace is archived,
//!   by this job or by the user.
//! - Requeues a prep a restart left mid-way.
//! - Frees the slot of a prepared PR the user is done with: one they reviewed,
//!   that was approved, merged or closed, or whose item they dismissed.
//! - Drops backlogged PRs that no longer need the user's review, and starts
//!   backlogged PRs while slots are free.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures_util::FutureExt;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::GitRunOptions;

use super::deps::ReviewPrepDeps;
use super::service::{
    IN_FLIGHT_STATES, RELEASABLE_STATES, ReviewPrepRow, enqueue_prep, in_flight_preps,
    release_prep, start_backlogged_preps, which_need_no_review, while_no_prep_places,
};
use crate::AppState;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, raised_session_key, raised_session_key_prefix,
    resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::core::Core;
use crate::features::jobs::schedule::JobSchedule;
use crate::features::jobs::scheduler::{JobDefinition, JobLane, JobResult};
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::agent_context::VERIFICATION_RUN_TIMEOUT;
use crate::features::review_workspaces::git::ReviewGitOptions;
use crate::features::review_workspaces::kickoff::CHECKOUT_WAIT;
use crate::features::review_workspaces::service::{
    ReviewDeps, ReviewResult, ReviewWorkspacePr, ReviewWorkspaceSummary, WORKSPACE_ACTIVE,
    archive_review_workspace, assert_worktree_in_workspace, get_review_workspace,
    list_review_workspaces, review_session_folder,
};

/// Longer than a prep can run: its checkout wait and one run's timeout.
const STALE_PREP: Duration =
    Duration::from_secs(CHECKOUT_WAIT.as_secs() + VERIFICATION_RUN_TIMEOUT.as_secs());

/// A workspace the user opened this recently may be in use; it waits for the next run.
const RECENTLY_OPENED: Duration = Duration::from_secs(15 * 60);

pub fn archive_attention_key(workspace_id: Uuid) -> String {
    format!("review-prep-archive:{workspace_id}")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpkeepResult {
    pub requeued: usize,
    pub archived: Vec<Uuid>,
    /// Workspaces the user was asked about instead.
    pub asked: Vec<Uuid>,
    pub resolved: usize,
    /// Prepared PRs whose slot was freed.
    pub released: usize,
    /// PRs taken out of the backlog.
    pub dropped: usize,
    /// Backlogged PRs started.
    pub started: usize,
}

pub async fn run_review_prep_upkeep(
    state: &AppState,
    deps: &ReviewPrepDeps,
    now: DateTime<Utc>,
) -> ReviewResult<UpkeepResult> {
    let requeued = requeue_stalled(state, deps, now).await?;
    let (archived, asked) = archive_done(state, deps, now).await?;
    let db = state.db.pool()?;
    let resolved = resolve_closed(db).await?;
    let released = release_finished(db, deps).await?;
    let backlog = start_backlogged_preps(state, deps).await?;
    Ok(UpkeepResult {
        requeued,
        archived,
        asked,
        resolved,
        released,
        dropped: backlog.dropped,
        started: backlog.started,
    })
}

/// Frees the slots of prepared PRs the user is done with but whose workspace is still open.
async fn release_finished(db: &PgPool, deps: &ReviewPrepDeps) -> ReviewResult<usize> {
    let mut released = 0;
    // A dismissal another instance saw, or one made while this one was down.
    // Only one made since the prep last changed, so dismissing an earlier
    // round's item doesn't release this one.
    let dismissed: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT p.id FROM review_preps p WHERE p.state = ANY($1) AND EXISTS ( \
           SELECT 1 FROM attention_items a \
           WHERE a.session_key = $2 || p.attention_key \
             AND a.status = 'dismissed' AND a.resolved_at >= p.updated_at)",
    )
    .bind(&RELEASABLE_STATES[..])
    .bind(raised_session_key_prefix(AttentionSource::System))
    .fetch_all(db)
    .await?;
    for (id,) in dismissed {
        if release_prep(db, id, "You dismissed it.", false).await? {
            released += 1;
        }
    }

    // Opening an item marks it read, which takes it off the bell, so a review
    // on GitHub, comments included, is how the user says they are done with a
    // PR they opened.
    let held: Vec<ReviewPrepRow> =
        sqlx::query_as("SELECT * FROM review_preps WHERE state = ANY($1)")
            .bind(&RELEASABLE_STATES[..])
            .fetch_all(db)
            .await?;
    if held.is_empty() {
        return Ok(released);
    }
    let refs: Vec<PrRef> = held.iter().map(|r| r.pr_ref.clone()).collect();
    let done = which_need_no_review(&refs, deps).await;
    for row in &held {
        if !done.contains(&row.ref_key) {
            continue;
        }
        let note = "You reviewed it, it was approved, or it merged or closed.";
        if release_prep(db, row.id, note, true).await? {
            released += 1;
        }
    }
    Ok(released)
}

async fn requeue_stalled(
    state: &AppState,
    deps: &ReviewPrepDeps,
    now: DateTime<Utc>,
) -> ReviewResult<usize> {
    let db = state.db.pool()?;
    let mut count = 0;
    for row in in_flight_preps(db).await? {
        if state.review_prep.prep.is_in_flight(row.id) {
            continue;
        }
        if (now - row.updated_at.0).to_std().unwrap_or_default() < STALE_PREP {
            continue;
        }
        // Conditional on the row being as read, so two instances don't both take it.
        let claimed: Option<(Uuid,)> = sqlx::query_as(
            "UPDATE review_preps SET state = 'queued', updated_at = $3 \
             WHERE id = $1 AND updated_at = $2 RETURNING id",
        )
        .bind(row.id)
        .bind(row.updated_at)
        .bind(now)
        .fetch_optional(db)
        .await?;
        if claimed.is_none() {
            continue;
        }
        enqueue_prep(state, row.id, deps);
        count += 1;
    }
    Ok(count)
}

async fn archive_done(
    state: &AppState,
    deps: &ReviewPrepDeps,
    now: DateTime<Utc>,
) -> ReviewResult<(Vec<Uuid>, Vec<Uuid>)> {
    let db = state.db.pool()?;
    let mut archived = Vec::new();
    let mut asked = Vec::new();
    let candidates: Vec<_> = list_review_workspaces(db, false)
        .await?
        .into_iter()
        .filter(|ws| {
            let w = &ws.workspace;
            let recently_opened = w
                .last_opened_at
                .is_some_and(|at| (now - at.0).to_std().unwrap_or_default() < RECENTLY_OPENED);
            w.status == WORKSPACE_ACTIVE
                && !ws.prs.is_empty()
                // Only GitHub is asked about a PR's state; an Azure PR is left to the user.
                && ws.prs.iter().all(|pr| matches!(pr.0.pr_ref, PrRef::Github { .. }))
                && !recently_opened
        })
        .collect();
    if candidates.is_empty() {
        return Ok((archived, asked));
    }

    // A workspace review prep opened is done once the user approved each PR.
    // One the user or the assistant opened may be for a PR the user still
    // wants to read after approving it, so it waits for every PR to merge or
    // close.
    let (by_prep, by_others): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|ws| ws.workspace.opened_by == "review-prep");
    let refs_of = |list: &[ReviewWorkspaceSummary]| -> Vec<PrRef> {
        list.iter()
            .flat_map(|ws| ws.prs.iter().map(|pr| pr.0.pr_ref.clone()))
            .collect()
    };
    let done = if by_prep.is_empty() {
        HashSet::new()
    } else {
        read_pr_states(deps.hooks.done_prs(&refs_of(&by_prep)).await)
    };
    let merged_or_closed = if by_others.is_empty() {
        HashSet::new()
    } else {
        read_pr_states(deps.hooks.merged_or_closed_prs(&refs_of(&by_others)).await)
    };
    let ready = by_prep
        .into_iter()
        .map(|ws| (ws, &done, "approved, merged or closed"))
        .chain(
            by_others
                .into_iter()
                .map(|ws| (ws, &merged_or_closed, "merged or closed")),
        );

    for (ws, finished, how) in ready {
        let id = ws.workspace.id;
        if !ws.prs.iter().all(|pr| finished.contains(&pr.0.ref_key)) {
            continue;
        }
        let prs: Vec<ReviewWorkspacePr> = ws.prs.into_iter().map(|pr| pr.0).collect();
        match archive_one(state, deps, id, &ws.workspace.name, how, &prs).await {
            Ok(Some(true)) => archived.push(id),
            Ok(Some(false)) => asked.push(id),
            Ok(None) => {}
            Err(e) => {
                tracing::error!("[review-prep] could not archive review workspace {id}: {e}");
            }
        }
    }
    Ok((archived, asked))
}

/// The PRs a provider answer names. If the state can't be read, no PR
/// counts as done, so nothing is archived.
fn read_pr_states(answer: Result<Option<HashSet<String>>, String>) -> HashSet<String> {
    match answer {
        Ok(Some(keys)) => keys,
        Ok(None) => HashSet::new(),
        Err(e) => {
            tracing::error!("[review-prep] could not read the PRs' state: {e}");
            HashSet::new()
        }
    }
}

/// Archives one done workspace, or asks the user to. `how` says what made
/// its PRs done, for the ask. `Some(true)` when it archived, `Some(false)`
/// when it asked, `None` when it left it for the next run.
async fn archive_one(
    state: &AppState,
    deps: &ReviewPrepDeps,
    id: Uuid,
    name: &str,
    how: &str,
    prs: &[ReviewWorkspacePr],
) -> ReviewResult<Option<bool>> {
    let db = state.db.pool()?;
    let keys: Vec<String> = prs.iter().map(|pr| pr.ref_key.clone()).collect();
    if has_running_work(db, &keys).await? {
        return Ok(None);
    }
    let reasons = reasons_to_ask(state, id, prs, deps.kickoff.review.as_ref()).await;
    if !reasons.is_empty() {
        if already_asked(db, id).await? {
            return Ok(None);
        }
        let first = &prs[0];
        raise_attention(
            db,
            RaiseAttention {
                body: Some(format!(
                    "{name}: every PR in it is {how}, but {}. Archive it from the Review tab when you're done with it.",
                    reasons.join(" and ")
                )),
                dedupe_key: Some(archive_attention_key(id)),
                nav_target: Some(AttentionNavTarget::ReviewWorkspace {
                    workspace_id: id.to_string(),
                    pr_id: first.id.to_string(),
                    tab: None,
                }),
                ..RaiseAttention::new(
                    AttentionCategory::Review,
                    RaisableKind::Action,
                    "Review workspace ready to archive",
                )
            },
        )
        .await?;
        return Ok(Some(false));
    }
    // Re-read under the prep lock: a stack layer prepared since the list was
    // read joins this workspace, and isn't done. A terminal opened since
    // also stops the archive, and the next run asks about it.
    let core = Core::new(state);
    let archived_now = while_no_prep_places(state, async {
        let fresh = get_review_workspace(db, id).await?;
        let same = fresh.as_ref().is_some_and(|f| {
            f.workspace.status == WORKSPACE_ACTIVE
                && f.prs.len() == keys.len()
                && f.prs.iter().all(|pr| keys.contains(&pr.ref_key))
                && !f.prs.iter().any(|pr| core.review_shell_is_running(pr.id))
        });
        if !same {
            return Ok::<_, crate::features::review_workspaces::service::ReviewWorkspaceError>(
                false,
            );
        }
        archive_review_workspace(state, id, &deps.kickoff.review).await?;
        Ok(true)
    })
    .await?;
    if !archived_now {
        return Ok(None);
    }
    resolve_raised_attention(db, &archive_attention_key(id), AttentionSource::System).await?;
    Ok(Some(true))
}

/// Whether the user already saw an ask to archive this workspace: read,
/// dismissed or resolved it. A workspace they keep on purpose isn't asked
/// about again on every run. A pending ask is still raised again, which
/// updates its text.
async fn already_asked(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<bool> {
    let (seen,): (bool,) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM attention_items \
                        WHERE session_key = $1 AND status <> 'pending')",
    )
    .bind(raised_session_key(
        AttentionSource::System,
        &archive_attention_key(workspace_id),
    ))
    .fetch_one(db)
    .await?;
    Ok(seen)
}

/// Prep, agent, mutation-testing or claim-proof work still going on one of the PRs; the next run tries again.
async fn has_running_work(db: &PgPool, keys: &[String]) -> sqlx::Result<bool> {
    let (busy,): (bool,) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM review_preps WHERE ref_key = ANY($1) AND state = ANY($2)) \
             OR EXISTS (SELECT 1 FROM agent_runs \
                        WHERE status = 'running' AND meta->>'refKey' = ANY($1)) \
             OR EXISTS (SELECT 1 FROM mutation_runs \
                        WHERE status = 'running' AND ref_key = ANY($1)) \
             OR EXISTS (SELECT 1 FROM claim_proofs p \
                        JOIN review_workspace_prs pr ON pr.id = p.pr_id \
                        WHERE p.status = 'running' AND pr.ref_key = ANY($1))",
    )
    .bind(keys)
    .bind(&IN_FLIGHT_STATES[..])
    .fetch_one(db)
    .await?;
    Ok(busy)
}

/// Why the user should archive it themselves. Whether an Ask Claude session
/// is still running isn't asked of the PTY manager, so a session folder left
/// from any start counts as one.
async fn reasons_to_ask(
    state: &AppState,
    workspace_id: Uuid,
    prs: &[ReviewWorkspacePr],
    review: &dyn ReviewDeps,
) -> Vec<&'static str> {
    let root = state.workspaces.root();
    let mut reasons = Vec::new();
    if review_session_folder(root, workspace_id).exists() {
        reasons.push("an Ask Claude session was started in it");
    }
    let core = Core::new(state);
    if prs.iter().any(|pr| core.review_shell_is_running(pr.id)) {
        reasons.push("a terminal is open in a checkout");
    }
    let mut uncommitted = false;
    let mut local_commits = false;
    for pr in prs {
        if !Path::new(&pr.worktree_path).exists() {
            continue;
        }
        uncommitted = uncommitted || has_uncommitted_changes(root, pr, review).await;
        local_commits = local_commits || has_local_commits(root, pr, review).await;
    }
    if uncommitted {
        reasons.push("a checkout has uncommitted changes");
    }
    if local_commits {
        reasons.push("a checkout has commits that aren't on the PR");
    }
    reasons
}

/// A checkout that can't be checked counts as changed, so nothing is removed on a guess.
async fn has_uncommitted_changes(
    root: &Path,
    pr: &ReviewWorkspacePr,
    review: &dyn ReviewDeps,
) -> bool {
    let args = [
        "status",
        "--porcelain",
        "--untracked-files=all",
        "--ignore-submodules=all",
    ];
    match checkout_git(root, pr, review, &args).await {
        Some(stdout) => !stdout.trim().is_empty(),
        None => true,
    }
}

/// A commit made in the checkout is on no branch, since checkouts are
/// detached, so removing the checkout would lose it.
async fn has_local_commits(root: &Path, pr: &ReviewWorkspacePr, review: &dyn ReviewDeps) -> bool {
    match checkout_git(root, pr, review, &["rev-parse", "HEAD"]).await {
        Some(stdout) => Some(stdout.trim()) != pr.head_sha.as_deref(),
        None => true,
    }
}

/// What git prints in the checkout, or `None` when it can't be run there.
async fn checkout_git(
    root: &Path,
    pr: &ReviewWorkspacePr,
    review: &dyn ReviewDeps,
    args: &[&str],
) -> Option<String> {
    if let Err(e) = assert_worktree_in_workspace(root, pr) {
        tracing::error!("[review-prep] could not check a checkout for changes: {e}");
        return None;
    }
    let args = args.iter().map(|a| a.to_string()).collect();
    match review
        .git(&ReviewGitOptions::default())
        .local
        .run(args, GitRunOptions::in_dir(&pr.worktree_path))
        .await
    {
        Ok(result) if result.exit_code == 0 => Some(result.stdout),
        Ok(result) => {
            tracing::error!(
                "[review-prep] could not check a checkout for changes: git exited {}",
                result.exit_code
            );
            None
        }
        Err(e) => {
            tracing::error!("[review-prep] could not check a checkout for changes: {e}");
            None
        }
    }
}

/// Resolves the items of preps whose workspace is gone, and any ask to
/// archive it, and marks the preps done.
async fn resolve_closed(db: &PgPool) -> sqlx::Result<usize> {
    let rows: Vec<(Uuid, String, Option<Uuid>)> = sqlx::query_as(
        "SELECT p.id, p.attention_key, p.workspace_id FROM review_preps p \
         LEFT JOIN review_workspaces w ON w.id = p.workspace_id \
         WHERE p.state <> ALL($1) AND (p.workspace_id IS NULL OR w.status = 'archived')",
    )
    .bind(SETTLED_OUT)
    .fetch_all(db)
    .await?;
    let mut resolved = 0;
    for (id, attention_key, workspace_id) in rows {
        // Only while it is as read: a prep of the same PR into a new workspace
        // since then has its own item to raise.
        let claimed: Option<(Uuid,)> = sqlx::query_as(
            "UPDATE review_preps SET state = 'done', updated_at = now() \
             WHERE id = $1 AND workspace_id IS NOT DISTINCT FROM $2 AND state <> ALL($3) \
             RETURNING id",
        )
        .bind(id)
        .bind(workspace_id)
        .bind(SETTLED_OUT)
        .fetch_optional(db)
        .await?;
        if claimed.is_none() {
            continue;
        }
        resolve_raised_attention(db, &attention_key, AttentionSource::System).await?;
        if let Some(workspace_id) = workspace_id {
            resolve_raised_attention(
                db,
                &archive_attention_key(workspace_id),
                AttentionSource::System,
            )
            .await?;
        }
        resolved += 1;
    }
    Ok(resolved)
}

/// The states [`resolve_closed`] leaves alone: still running, not started, or already done.
const SETTLED_OUT: &[&str] = &["queued", "verifying", "backlog", "done"];

pub fn review_prep_job() -> JobDefinition {
    JobDefinition {
        name: "review-prep".into(),
        description: "Every 15 minutes, archive review workspaces once their PRs merge or close (or, for ones review prep opened, once you've approved them), pick up a prep a restart interrupted, and start backlogged PRs as slots free up.".into(),
        schedule: JobSchedule::Interval(Duration::from_secs(15 * 60)),
        lease: None,
        lane: JobLane::Independent,
        run: Arc::new(|ctx| {
            async move {
                let deps = ReviewPrepDeps::for_state(&ctx.state);
                let result = run_review_prep_upkeep(&ctx.state, &deps, ctx.now)
                    .await
                    .map_err(|e| e.to_string())?;
                let changed = result.requeued
                    + result.archived.len()
                    + result.asked.len()
                    + result.resolved
                    + result.released
                    + result.dropped
                    + result.started;
                Ok(JobResult {
                    skipped: changed == 0,
                    detail: Some(format!(
                        "archived {}, asked about {}, resolved {}, requeued {}, released {}, dropped from the backlog {}, started from the backlog {}",
                        result.archived.len(),
                        result.asked.len(),
                        result.resolved,
                        result.requeued,
                        result.released,
                        result.dropped,
                        result.started
                    )),
                    cursor: None,
                })
            }
            .boxed()
        }),
    }
}
