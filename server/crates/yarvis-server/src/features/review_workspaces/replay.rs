//! The replay set: past PRs, each at one head, that the verification checks are
//! run on again so a change to the checks can be compared before and after.
//!
//! Adding a PR keeps what a run is told about it, so every replay of it reads
//! the same text. Commits, review comments and CI results from after the first
//! run started are left out. The title, description and tickets are as they are
//! when the PR is added. The models, the repo's default checks, its playbook and
//! the second opinion are read again on each run, so a run records them and the
//! comparison names what differs. A replay's runs have their own kind ([`REPLAY_RUN_KIND`]) and no workspace, so the PR's report,
//! feedback, drafts, prep and the weekly reflection never see them.

pub mod cli;
mod results;

use std::cell::Cell;
use std::future::Future;
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::checklist::{
    ChecklistRun, ReplayRuns, ReplayedReport, recorded_head, replayed_report, size_of,
};
use super::patch_files::PATCH_LIMITS;
use super::service::{
    PR_READY, ReviewDeps, ReviewResult, ReviewWorkspaceError, ReviewWorkspacePr, WORKTREE_READY,
    changed_files, check_out_at, clone_lock, diff_facts_of, ready_from, ref_dom_key,
    remove_pr_worktree, review_clone_path, review_workspace_dir, runners_for, safe_message,
};
use super::since_review::{
    ensure_commit, merge_base_of, pin_reviewed_commit, unpin_reviewed_commits,
};
use super::verification::run::{
    REPLAY_INSTANCE, ReplayInput, ReplayTag, VerificationDeps, run_replay_sections, target_key_for,
    tickets_for,
};
use super::verification::second_opinion::is_judged;
use super::verification::{
    RepoVerificationSettings, ReportSection, VERIFICATION_RUN_KIND, repo_section_refusal,
};
use crate::AppState;
use crate::features::agent_runs::service::fail_interrupted_runs;
use crate::features::pr::models::VerificationRunConfig;
use crate::features::pr::tickets::LinkedTickets;
use crate::features::pr::types::{PrDetail, PrRef};

pub(super) use results::{Known, known_answers};
pub use results::{ReplayComparison, compare_replays};

/// The folder under `.review` replays check out in. No workspace has this id.
const REPLAY_WORKSPACE: Uuid = Uuid::from_u128(0x7265_706c_6179_4000_8000_0000_0000_0001);

/// Held for as long as a replay runs, so two can't share the checkouts.
const REPLAY_LOCK: i64 = 0x7265_706c_6179;

/// How often a stopped replay cancels what is still running.
const CANCEL_EVERY: Duration = Duration::from_millis(200);

const EMPTY_SET: &str = "The set is empty. `replay candidates` lists PRs to add.";

/// The migration that adds the set's table.
pub const REPLAY_MIGRATION: i64 = 185;

/// One PR at one head, with what a run is told about it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ReplayPr {
    id: Uuid,
    ref_key: String,
    #[sqlx(rename = "ref", json)]
    pr_ref: PrRef,
    pub head_sha: String,
    merge_base_sha: String,
    pub base_recorded: bool,
    #[sqlx(json)]
    detail: PrDetail,
    #[sqlx(json)]
    tickets: LinkedTickets,
    added_at: Timestamp,
}

impl ReplayPr {
    /// What replaying it under `label` found.
    async fn replayed(&self, db: &PgPool, label: &str) -> sqlx::Result<Option<ReplayedReport>> {
        let runs = ReplayRuns {
            entry: self.id,
            label,
            target_key: &target_key_for(&self.ref_key, &self.head_sha),
            head_sha: &self.head_sha,
        };
        replayed_report(db, &runs).await
    }

    /// The PR as the run code reads one, checked out in the replay folder.
    fn as_review_pr(&self, root: &Path) -> ReviewWorkspacePr {
        let folder = format!("{}-{}", ref_dom_key(&self.pr_ref), short(&self.head_sha));
        ReviewWorkspacePr {
            id: self.id,
            workspace_id: REPLAY_WORKSPACE,
            ref_key: self.ref_key.clone(),
            pr_ref: self.pr_ref.clone(),
            title: self.detail.title.clone(),
            author: Some(self.detail.author.clone()),
            head_ref: Some(self.detail.head_ref.clone()),
            base_ref: Some(self.detail.base_ref.clone()),
            color_index: 0,
            position: 0,
            status: PR_READY.into(),
            error: None,
            worktree_path: review_workspace_dir(root, REPLAY_WORKSPACE)
                .join(folder)
                .to_string_lossy()
                .into_owned(),
            worktree_status: WORKTREE_READY.into(),
            head_sha: Some(self.head_sha.clone()),
            base_sha: None,
            merge_base_sha: Some(self.merge_base_sha.clone()),
            setup_consent: None,
            setup_status: None,
            setup_log: None,
            added_at: self.added_at,
            setup_head_sha: None,
        }
    }

    /// The key its commit is pinned under: its own, so the PR leaving review
    /// doesn't drop the pin.
    fn pin_key(&self) -> String {
        pin_key(self.id)
    }
}

fn pin_key(id: Uuid) -> String {
    format!("replay-{id}")
}

/// Enough of a sha to tell two heads of a PR apart.
fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// A head with stored verification runs that could go in the set.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Candidate {
    ref_key: String,
    head_sha: String,
    /// `None` once the PR is in no review workspace, so it can't be added.
    title: Option<String>,
    first_run_at: Timestamp,
    /// Problems on it the user agreed with, rejected or acted on, as `known_answers` reads them.
    pub answers: i64,
    reverted: bool,
    pub in_set: bool,
}

/// Every head the checks ran on, those with an answer to compare against
/// first: the user's feedback, or a revert Yarvis recorded.
pub async fn replay_candidates(db: &PgPool) -> sqlx::Result<Vec<Candidate>> {
    sqlx::query_as(
        "SELECT * FROM ( \
           SELECT r.*, \
             (SELECT p.title FROM review_workspace_prs p WHERE p.ref_key = r.ref_key \
              ORDER BY p.added_at DESC LIMIT 1) AS title, \
             (SELECT count(*) FROM verification_feedback f \
              WHERE f.ref_key = r.ref_key AND f.head_sha = r.head_sha \
                AND f.kind IN ('finding', 'gap', 'concern') \
                AND (f.verdict IS NOT NULL OR f.actions @> '[{\"action\": \"posted-pr\"}]' \
                     OR f.actions @> '[{\"action\": \"added-workspace\"}]')) \
             + (SELECT count(*) FROM review_drafts d \
                WHERE d.ref_key = r.ref_key AND d.head_sha = r.head_sha \
                  AND d.outcome IS NOT NULL) AS answers, \
             EXISTS (SELECT 1 FROM revert_investigations i JOIN repos ON repos.id = i.repo_id \
                     WHERE lower(r.ref_key) = \
                       lower('gh:' || repos.owner || '/' || repos.repo || '/' || i.original_number) \
             ) AS reverted, \
             EXISTS (SELECT 1 FROM review_replay_prs s \
                     WHERE s.ref_key = r.ref_key AND s.head_sha = r.head_sha) AS in_set \
           FROM (SELECT meta->>'refKey' AS ref_key, meta->>'headSha' AS head_sha, \
                        min(started_at) AS first_run_at \
                 FROM agent_runs \
                 WHERE kind = $1 AND status = 'succeeded' \
                   AND meta->>'refKey' IS NOT NULL AND meta->>'headSha' IS NOT NULL \
                 GROUP BY 1, 2) r \
         ) c ORDER BY (reverted OR answers > 0) DESC, answers DESC, first_run_at DESC",
    )
    .bind(VERIFICATION_RUN_KIND)
    .fetch_all(db)
    .await
}

/// The set, oldest addition first.
pub async fn replay_set(db: &PgPool) -> sqlx::Result<Vec<ReplayPr>> {
    sqlx::query_as("SELECT * FROM review_replay_prs ORDER BY added_at, id")
        .fetch_all(db)
        .await
}

/// The PR's details as they stood before `first_run_at`, as far as the
/// provider still says. CI results carry no time to go by, so none are kept.
/// Neither does a thread's being resolved, which the run says is unknown.
fn details_before(mut detail: PrDetail, first_run_at: DateTime<Utc>) -> PrDetail {
    detail.checks.clear();
    // So a run is told the list is incomplete, not that the PR has no CI.
    detail.checks_unavailable = Some(true);
    detail.conversation = None;
    detail.reviewers.clear();
    detail.viewer_review = None;
    for thread in &mut detail.review_threads {
        thread.is_resolved = false;
        thread.comments.retain(|c| {
            DateTime::parse_from_rfc3339(&c.created_at).is_ok_and(|at| at < first_run_at)
        });
    }
    detail.review_threads.retain(|t| !t.comments.is_empty());
    detail
}

/// Adds a PR at a head its checks already ran on. `head` may be the start of
/// the sha. Refuses when the diff the checks first read can't be had again.
pub async fn add_replay_pr(
    state: &AppState,
    review_deps: &dyn ReviewDeps,
    deps: &dyn VerificationDeps,
    ref_key: &str,
    head: &str,
) -> ReviewResult<ReplayPr> {
    let refuse = |message: String| ReviewWorkspaceError::conflict(message);
    let db = state.db.pool()?;
    if head.len() < 7 || !head.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ReviewWorkspaceError::bad_request(
            "give at least 7 characters of the head's sha",
        ));
    }
    let recorded = recorded_head(db, ref_key, head).await?.ok_or_else(|| {
        ReviewWorkspaceError::not_found(format!("no checks ran on {ref_key} at one head {head}"))
    })?;
    let head_sha = recorded.head_sha;
    let row: Option<ReviewWorkspacePr> = sqlx::query_as(
        "SELECT * FROM review_workspace_prs WHERE ref_key = $1 AND merge_base_sha IS NOT NULL \
         ORDER BY (head_sha = $2) DESC, added_at DESC LIMIT 1",
    )
    .bind(ref_key)
    .bind(&head_sha)
    .fetch_optional(db)
    .await?;
    let pr = row.ok_or_else(|| {
        refuse(format!(
            "{ref_key} isn't in a review workspace any more; add it to one, then try again"
        ))
    })?;

    let clone_path = review_clone_path(state.workspaces.root(), &pr.pr_ref)?;
    if !clone_path.join(".git").exists() {
        return Err(refuse(format!(
            "{ref_key} has no clone; refresh it in its review workspace, then try again"
        )));
    }
    let runners = runners_for(&pr.pr_ref, review_deps).await;
    if !ensure_commit(&runners, &clone_path, &head_sha).await? {
        return Err(refuse(format!(
            "{} can no longer be fetched",
            short(&head_sha)
        )));
    }
    let on_the_row = || {
        pr.merge_base_sha
            .clone()
            .filter(|_| pr.head_sha.as_ref() == Some(&head_sha))
    };
    let known_base = recorded.merge_base_sha.or_else(on_the_row);
    let base_recorded = known_base.is_some();
    let merge_base_sha = match (known_base, &pr.base_sha) {
        (Some(base), _) => base,
        // The same answer for a base that has only moved forward since.
        (None, Some(base_tip)) => merge_base_of(&runners, &clone_path, base_tip, &head_sha)
            .await?
            .filter(|base| *base != head_sha)
            .ok_or_else(|| refuse("the commit it was compared against isn't known".into()))?,
        (None, None) => {
            return Err(refuse(
                "the commit it was compared against isn't known".into(),
            ));
        }
    };
    let files = changed_files(state, &runners, &clone_path, &merge_base_sha, &head_sha).await?;
    if let Some(counted) = recorded.changed_files.filter(|n| *n != files.len()) {
        return Err(refuse(format!(
            "the checks first read {counted} changed files and the diff now has {}, so its base \
             has changed",
            files.len()
        )));
    }

    let detail = deps
        .load_detail(&pr.pr_ref)
        .await
        .map_err(|e| refuse(format!("couldn't read the PR: {e}")))?;
    let mut tickets = tickets_for(deps, &pr, Some(&detail), &recorded.named_tickets).await;
    for ticket in &mut tickets.tickets {
        // They carry no time, so a later one can't be told apart.
        ticket.comments.clear();
    }
    let detail = details_before(detail, recorded.first_run_at.0);

    let id = Uuid::new_v4();
    {
        let _guard = clone_lock(state, &clone_path).await;
        pin_reviewed_commit(&runners, &clone_path, &pin_key(id), &head_sha).await?;
    }
    let added: Option<ReplayPr> = sqlx::query_as(
        "INSERT INTO review_replay_prs \
           (id, ref_key, ref, head_sha, merge_base_sha, base_recorded, detail, tickets) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT DO NOTHING RETURNING *",
    )
    .bind(id)
    .bind(ref_key)
    .bind(sqlx::types::Json(&pr.pr_ref))
    .bind(&head_sha)
    .bind(&merge_base_sha)
    .bind(base_recorded)
    .bind(sqlx::types::Json(&detail))
    .bind(sqlx::types::Json(&tickets))
    .fetch_optional(db)
    .await?;
    if let Some(added) = added {
        return Ok(added);
    }
    let _guard = clone_lock(state, &clone_path).await;
    unpin_reviewed_commits(&runners, &clone_path, &pin_key(id)).await?;
    Err(refuse(format!(
        "{ref_key} at {} is already in the set",
        short(&head_sha)
    )))
}

/// Takes a PR out of the set. What its replays found stays stored but never
/// shows again: added back, the PR is a new entry with what is said about it then.
pub async fn remove_replay_pr(
    state: &AppState,
    review_deps: &dyn ReviewDeps,
    ref_key: &str,
    head: &str,
) -> ReviewResult<ReplayPr> {
    let db = state.db.pool()?;
    let mut matching = replay_set(db).await?;
    matching.retain(|p| p.ref_key == ref_key && p.head_sha.starts_with(head));
    let (Some(entry), true) = (matching.pop(), matching.is_empty()) else {
        return Err(ReviewWorkspaceError::not_found(format!(
            "the set doesn't have {ref_key} at one head {head}"
        )));
    };
    sqlx::query("DELETE FROM review_replay_prs WHERE id = $1")
        .bind(entry.id)
        .execute(db)
        .await?;
    let clone_path = review_clone_path(state.workspaces.root(), &entry.pr_ref)?;
    if clone_path.join(".git").exists() {
        // A replay that was killed may have left one. One still going removes its own.
        if let Some(_lock) = replay_lock(db).await? {
            remove_checkout(state, review_deps, &entry).await;
        }
        let runners = runners_for(&entry.pr_ref, review_deps).await;
        let _guard = clone_lock(state, &clone_path).await;
        unpin_reviewed_commits(&runners, &clone_path, &entry.pin_key()).await?;
    }
    Ok(entry)
}

/// The sections a replay runs: the repo's own, without the one that runs the
/// PR's code, and the second opinion last when it is turned on.
fn replay_sections(
    repo: &RepoVerificationSettings,
    settings: &VerificationRunConfig,
) -> Vec<ReportSection> {
    let mut sections = repo.default_sections.clone();
    sections.retain(|s| {
        !matches!(s, ReportSection::RepoVerify | ReportSection::SecondOpinion)
            && repo_section_refusal(*s, repo).is_none()
    });
    if settings.second_opinion.enabled {
        sections.push(ReportSection::SecondOpinion);
    }
    sections
}

/// What two replays may differ by besides the checks' own code. The model of
/// each section is on its run already.
fn setup_of(
    sections: &[ReportSection],
    repo: &RepoVerificationSettings,
    settings: &VerificationRunConfig,
) -> Value {
    let playbook = repo
        .verify_playbook
        .as_ref()
        .filter(|_| sections.contains(&ReportSection::PlaybookVerify))
        .map(|text| format!("{:x}", Sha256::digest(text)));
    json!({
        "sections": sections,
        "secondOpinion": settings.second_opinion.enabled,
        "playbook": playbook,
    })
}

/// One PR of a replay about to start.
pub struct PlannedPr {
    pub pr: ReplayPr,
    /// The sections without an answer under this label yet.
    pub sections: Vec<ReportSection>,
    pub estimated_cost_usd: f64,
    setup: Value,
    repo: RepoVerificationSettings,
}

pub struct ReplayPlan {
    label: String,
    pub prs: Vec<PlannedPr>,
    settings: VerificationRunConfig,
}

/// What running the set under `label` would do, and about what it would cost.
/// A section that already answered in full under that label isn't run again, so
/// a replay that was stopped carries on. Refuses an empty set.
pub async fn plan_replay(
    state: &AppState,
    review_deps: &dyn ReviewDeps,
    deps: &dyn VerificationDeps,
    label: &str,
) -> ReviewResult<ReplayPlan> {
    let db = state.db.pool()?;
    let settings = deps
        .settings()
        .await
        .map_err(ReviewWorkspaceError::internal)?;
    let set = replay_set(db).await?;
    if set.is_empty() {
        return Err(ReviewWorkspaceError::conflict(EMPTY_SET));
    }
    let mut prs = Vec::new();
    for pr in set {
        let repo = deps.repo_settings(db, &pr.pr_ref).await?;
        let done = pr
            .replayed(db, label)
            .await?
            .map(|r| r.items)
            .unwrap_or_default();
        let answered = |s: ReportSection| {
            let whole = |r: &ChecklistRun| r.incomplete.is_none();
            done.iter()
                .any(|i| i.section == s && i.result.as_ref().is_some_and(whole))
        };
        let mut sections = replay_sections(&repo, &settings);
        let setup = setup_of(&sections, &repo, &settings);
        let judges_again = sections.iter().any(|s| is_judged(*s) && !answered(*s));
        sections.retain(|s| !answered(*s) || (*s == ReportSection::SecondOpinion && judges_again));
        if sections.is_empty() {
            continue;
        }
        let ready =
            ready_from(state, pr.as_review_pr(state.workspaces.root()), review_deps).await?;
        if !ensure_commit(&ready.runners, &ready.clone_path, &pr.head_sha).await? {
            return Err(ReviewWorkspaceError::conflict(format!(
                "{} at {} can no longer be fetched; remove it from the set",
                pr.ref_key,
                short(&pr.head_sha)
            )));
        }
        let facts = diff_facts_of(state, &ready, PATCH_LIMITS.max_patch_bytes).await?;
        prs.push(PlannedPr {
            estimated_cost_usd: size_of(&facts, &settings).cost_of(&sections, None),
            pr,
            sections,
            setup,
            repo,
        });
    }
    Ok(ReplayPlan {
        label: label.into(),
        prs,
        settings,
    })
}

/// Holds off any other replay until it is dropped: its connection is its own,
/// and closing that lets the lock go. `None` when a replay is running.
async fn replay_lock(db: &PgPool) -> sqlx::Result<Option<PgConnection>> {
    let mut lock = db.acquire().await?.detach();
    let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(REPLAY_LOCK)
        .fetch_one(&mut lock)
        .await?;
    Ok(locked.then_some(lock))
}

/// Runs a plan one PR at a time, telling `report` how each went, until it is
/// done or `stop` resolves.
pub async fn run_replay(
    state: &AppState,
    review_deps: &dyn ReviewDeps,
    deps: &dyn VerificationDeps,
    plan: &ReplayPlan,
    report: impl Fn(String),
    stop: impl Future<Output = ()>,
) -> ReviewResult<()> {
    let db = state.db.pool()?;
    let Some(_lock) = replay_lock(db).await? else {
        return Err(ReviewWorkspaceError::conflict(
            "another replay is running on this database",
        ));
    };
    // Runs a replay that was killed left behind.
    fail_interrupted_runs(state, REPLAY_INSTANCE, Utc::now())
        .await
        .map_err(ReviewWorkspaceError::internal)?;
    let stopping = Cell::new(false);
    let all = async {
        for planned in &plan.prs {
            if stopping.get() {
                return;
            }
            let name = format!("{} at {}", planned.pr.ref_key, short(&planned.pr.head_sha));
            report(format!("{name}: running {} checks", planned.sections.len()));
            match replay_one(state, review_deps, deps, plan, planned).await {
                _ if stopping.get() => {}
                Ok(problems) if problems.is_empty() => report(format!("{name}: done")),
                Ok(problems) => report(format!("{name}: done, but {}", problems.join("; "))),
                Err(e) => report(format!("{name}: couldn't run: {}", safe_message(&e))),
            }
        }
    };
    tokio::pin!(all, stop);
    loop {
        tokio::select! {
            () = &mut all => break,
            () = &mut stop, if !stopping.get() => stopping.set(true),
            // Again and again, since a check may be starting as this stops the others.
            () = tokio::time::sleep(CANCEL_EVERY), if stopping.get() => cancel_running(state).await?,
        }
    }
    if stopping.get() {
        return Err(ReviewWorkspaceError::conflict(
            "stopped; run it again with the same label to carry on",
        ));
    }
    Ok(())
}

async fn cancel_running(state: &AppState) -> ReviewResult<()> {
    let running: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM agent_runs WHERE status = 'running' AND instance = $1")
            .bind(REPLAY_INSTANCE)
            .fetch_all(state.db.pool()?)
            .await?;
    for id in running {
        state.agent_runs.registry.cancel(&id.to_string());
    }
    Ok(())
}

/// Checks one PR out, runs its sections, and removes the checkout again.
/// Returns what went wrong with any section.
async fn replay_one(
    state: &AppState,
    review_deps: &dyn ReviewDeps,
    deps: &dyn VerificationDeps,
    plan: &ReplayPlan,
    planned: &PlannedPr,
) -> ReviewResult<Vec<String>> {
    let entry = &planned.pr;
    // One a replay that was killed left behind.
    remove_checkout(state, review_deps, entry).await;
    let pr = entry.as_review_pr(state.workspaces.root());
    let ready = ready_from(state, pr.clone(), review_deps).await?;
    let ran = async {
        check_out_at(
            state,
            &ready.runners,
            &ready.clone_path,
            Path::new(&pr.worktree_path),
            &entry.head_sha,
        )
        .await?;
        let input = ReplayInput {
            tag: ReplayTag {
                entry: entry.id,
                label: plan.label.clone(),
                setup: planned.setup.clone(),
            },
            pr,
            head_sha: entry.head_sha.clone(),
            detail: entry.detail.clone(),
            tickets: entry.tickets.clone(),
            settings: plan.settings.clone(),
            repo: planned.repo.clone(),
        };
        run_replay_sections(state, review_deps, deps, input, &planned.sections).await
    }
    .await;
    remove_checkout(state, review_deps, entry).await;
    let not_started = ran?;
    let mut problems: Vec<String> = not_started
        .iter()
        .map(|f| format!("{} didn't start: {}", f.section.as_str(), f.error))
        .collect();
    let replayed = entry.replayed(state.db.pool()?, &plan.label).await?;
    for item in replayed.iter().flat_map(|r| &r.items) {
        let (Some(latest), true) = (&item.latest, planned.sections.contains(&item.section)) else {
            continue;
        };
        let section = item.section.as_str();
        let result = item.result.as_ref().filter(|r| r.id == latest.id);
        match result.map(|r| &r.incomplete) {
            Some(None) => {}
            Some(Some(why)) => problems.push(format!("{section} is incomplete: {why}")),
            None => {
                let error = latest.error.as_deref().unwrap_or("it gave no answer");
                problems.push(format!("{section} failed: {error}"));
            }
        }
    }
    Ok(problems)
}

async fn remove_checkout(state: &AppState, review_deps: &dyn ReviewDeps, entry: &ReplayPr) {
    let pr = entry.as_review_pr(state.workspaces.root());
    if let Err(e) = remove_pr_worktree(state, &pr, review_deps).await {
        tracing::warn!("[replay] could not remove {}: {e}", pr.worktree_path);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::features::review_workspaces::verification::repo_verification_settings_of;

    #[test]
    fn details_keep_only_comments_from_before_the_first_run_and_no_ci() {
        let comment =
            |id: &str, at: &str| json!({ "id": id, "author": "sam", "body": id, "createdAt": at });
        let thread = |comments: Vec<serde_json::Value>| {
            json!({
                "id": "t", "path": "src/a.ts", "line": 1, "side": "RIGHT", "isResolved": true,
                "isOutdated": false, "canReply": true, "canResolve": true, "canUnresolve": true,
                "comments": comments,
            })
        };
        let detail: PrDetail = serde_json::from_value(json!({
            "number": 1, "title": "Add a", "body": "Adds a.", "state": "MERGED", "draft": false,
            "author": "octocat", "baseRef": "main", "headRef": "feature", "fromFork": false,
            "headSha": "", "additions": 0, "deletions": 0, "mergeable": "UNKNOWN",
            "hasConflicts": false, "mergeMethods": [], "autoMergeEnabled": false,
            "canEnableAutoMerge": false, "canDisableAutoMerge": false, "reviewers": [],
            "checks": [{ "name": "test", "status": "COMPLETED", "conclusion": "FAILURE", "url": null }],
            "reviewThreads": [
                thread(vec![
                    comment("before", "2026-03-01T09:00:00Z"),
                    comment("after", "2026-03-01T11:00:00Z"),
                    comment("undated", "yesterday"),
                ]),
                thread(vec![comment("late", "2026-03-02T09:00:00Z")]),
            ],
        }))
        .unwrap();
        let first_run_at = "2026-03-01T10:00:00Z".parse().unwrap();
        let kept = details_before(detail, first_run_at);
        assert_eq!(
            (kept.checks.len(), kept.checks_unavailable),
            (0, Some(true))
        );
        assert_eq!(kept.review_threads.len(), 1);
        let thread = &kept.review_threads[0];
        assert!(!thread.is_resolved);
        let bodies: Vec<&str> = thread.comments.iter().map(|c| c.body.as_str()).collect();
        assert_eq!(bodies, ["before"]);
        assert_eq!(kept.body, "Adds a.");
    }

    #[test]
    fn a_replay_leaves_out_the_check_that_runs_code_and_ends_with_the_second_opinion() {
        use ReportSection as S;
        let repo = RepoVerificationSettings {
            default_sections: vec![S::SecondOpinion, S::RepoVerify, S::PlaybookVerify, S::Bugs],
            repo_verify: true,
            ..repo_verification_settings_of(None)
        };
        let mut settings = VerificationRunConfig::default();
        settings.second_opinion.enabled = false;
        assert_eq!(replay_sections(&repo, &settings), [S::Bugs]);
        settings.second_opinion.enabled = true;
        assert_eq!(
            replay_sections(&repo, &settings),
            [S::Bugs, S::SecondOpinion]
        );
    }
}
