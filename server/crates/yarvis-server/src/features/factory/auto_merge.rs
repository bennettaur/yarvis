//! Merging a PR without the user, on a line set to **When its review and CI
//! pass**. Only for a repo that builds with the user's login: a PR the GitHub
//! App opened always waits for their approval.
//!
//! Shipping's own follow-up calls [`advance`] once it has seen that the PR
//! still holds what the review read. It marks the PR ready, waits for CI, and
//! merges once a check passed, none failed and GitHub calls the merge clean. It
//! keeps no state of its own, so a failed call is just tried again on the next
//! look. A PR it can't merge yet stays the user's to merge, and they are told
//! once per reason.
//!
//! A PR the user was asked about during any of its reviews is theirs to merge.

use chrono::Utc;
use sqlx::PgPool;

use super::app_identity::GithubIdentity;
use super::app_identity::approve::{Next, judge_merge, mark_ready_now, under_lock};
use super::forge::is_azure;
use super::lines::current_lines;
use super::requests::RequestPurpose;
use super::ship::{end_as_merged, tell_user_pr_is_ready};
use super::store::{FactoryRun, lock_and_get_ticket_run, record_ticket_event};
use crate::AppState;
use crate::factory_lines::LineMerge;
use crate::features::github::github_client;

/// How often such a run's PR is read. CI usually ends minutes after the
/// review does.
pub(super) const RECHECK: chrono::Duration = chrono::Duration::minutes(2);

/// How long the PR may wait on CI, a branch rule or GitHub before the user is
/// told it needs them.
const GRACE: chrono::Duration = chrono::Duration::hours(1);

/// Whether the line merges this run's PRs. The line as it is now has to agree
/// with the run's snapshot, so turning the setting off also stops runs already
/// under way.
pub(super) fn wanted(state: &AppState, run: &FactoryRun) -> bool {
    line_merges(run)
        && run.line().is_some_and(|line| {
            current_lines(state)
                .iter()
                .any(|now| now.id == line.id && now.merge == LineMerge::Auto)
        })
}

/// Whether the run's line merged its own PRs when the run was queued. Never on
/// Azure DevOps, whose merge rules the engine doesn't read.
fn line_merges(run: &FactoryRun) -> bool {
    run.ticket.github_identity() == GithubIdentity::User
        && !is_azure(&run.ticket.repo_clone_url)
        && run.line().is_some_and(|line| line.merge == LineMerge::Auto)
}

/// Whether the reviewer passed what the run ships without the user having been
/// asked about the PR in any of its reviews.
async fn passed_on_its_own(db: &PgPool, run: &FactoryRun) -> sqlx::Result<bool> {
    let clean: Option<bool> = sqlx::query_scalar(
        "SELECT verdict = 'pass' AND NOT COALESCE(needs_human, false) AND app_flag IS NULL
                AND NOT EXISTS (SELECT 1 FROM factory_requests q
                                WHERE q.ticket_id = $1 AND q.purpose = $4)
         FROM factory_pr_reviews
         WHERE ticket_id = $1 AND head_sha = $2 AND base_ref = $3 AND verdict IS NOT NULL
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(run.ticket.id)
    .bind(run.ticket.shipped_head_sha.as_deref())
    .bind(run.ticket.shipped_base_ref.as_deref())
    .bind(RequestPurpose::PrReviewUnresolved.as_str())
    .fetch_optional(db)
    .await?;
    Ok(clean.unwrap_or(false))
}

/// Whether the engine merges this run's PR.
pub(super) async fn applies(state: &AppState, db: &PgPool, run: &FactoryRun) -> sqlx::Result<bool> {
    Ok(wanted(state, run) && passed_on_its_own(db, run).await?)
}

/// Why a PR isn't merging.
struct Held {
    /// The app's words, the same each time the PR is held for this reason.
    why: &'static str,
    /// What GitHub said, when it said something.
    detail: Option<String>,
    /// Waiting won't clear it, so the user hears right away.
    now: bool,
}

impl Held {
    fn waiting(why: &'static str, detail: Option<String>) -> Self {
        Self {
            why,
            detail,
            now: false,
        }
    }

    fn now(why: &'static str) -> Self {
        Self {
            why,
            detail: None,
            now: true,
        }
    }
}

/// Takes the run's PR one step closer to merged, and tells the user when it
/// is held up.
pub(super) async fn advance(
    state: &AppState,
    db: &PgPool,
    run: &FactoryRun,
    number: i64,
) -> Result<(), String> {
    if !line_merges(run)
        || !passed_on_its_own(db, run)
            .await
            .map_err(|e| e.to_string())?
    {
        return Ok(());
    }
    let held = if wanted(state, run) {
        step(state, db, run, number).await?
    } else {
        // The hand-off didn't ring, since the line merged its own PRs then.
        Some(Held::now("its line no longer merges its own PRs"))
    };
    let Some(held) = held else {
        return Ok(());
    };
    let since = run
        .ticket
        .pr_ready_at
        .as_ref()
        .or(run.ticket.ship_stage_changed_at.as_ref());
    if !held.now && since.is_some_and(|at| Utc::now() - at.0 < GRACE) {
        return Ok(());
    }
    tell_user_once(db, run, number, &held).await
}

async fn step(
    state: &AppState,
    db: &PgPool,
    run: &FactoryRun,
    number: i64,
) -> Result<Option<Held>, String> {
    let Some(shipped) = run.ticket.shipped_head_sha.as_deref() else {
        return Ok(None);
    };
    let github = github_client(state)
        .await?
        .ok_or("GitHub token not configured")?;
    let (owner, repo) = (&run.ticket.repo_owner, &run.ticket.repo_name);
    let pr = match github.factory_pr_state(owner, repo, number).await {
        Ok(pr) => pr,
        Err(e) => {
            return Ok(Some(Held::waiting(
                "Yarvis can't read its checks from GitHub",
                Some(e.to_string()),
            )));
        }
    };
    // Merged, closed or changed since the caller read it: its next look says so.
    if pr.merged
        || pr.state != "OPEN"
        || pr.head_sha.as_deref() != Some(shipped)
        || pr.base_ref != run.ticket.shipped_base_ref
    {
        return Ok(None);
    }
    if pr.changes_requested {
        return Ok(Some(Held::now("a reviewer asked for changes")));
    }
    if pr.merge_queue {
        return Ok(Some(Held::now(
            "its repo uses a merge queue, which Yarvis leaves to you",
        )));
    }
    let Some(ready_at) = run.ticket.pr_ready_at.as_ref().map(|at| at.0) else {
        let marked = mark_ready_now(db, run, &github, number, pr.is_draft).await;
        return Ok(marked
            .err()
            .map(|e| Held::waiting("Yarvis can't mark it ready for review", Some(e))));
    };
    // Someone put the PR back to draft, which holds it.
    if pr.is_draft {
        return Ok(None);
    }
    Ok(match judge_merge(&pr, shipped, ready_at, Utc::now()) {
        Next::Merge => merge(state, db, run, &github, number, shipped, pr.merge_method())
            .await
            .err()
            .map(|e| Held::waiting("GitHub refuses the merge", Some(e))),
        Next::ChecksFailed => Some(Held::now("a check failed")),
        Next::WaitForChecks => Some(Held::waiting(
            "a check is still running or was cancelled",
            None,
        )),
        Next::NoChecks => Some(Held::waiting(
            "no CI check has passed on it, and Yarvis doesn't merge untested code",
            None,
        )),
        Next::NotClean(merge_state) => Some(Held::waiting(
            "GitHub doesn't allow the merge yet: it may need a review, a required check or an update from its base branch",
            Some(format!("merge state {merge_state}")),
        )),
        _ => None,
    })
}

/// Merges `shipped`, with the run's lock held across the call, so a cancel or
/// a pause either wins before it or finds the run merged.
async fn merge(
    state: &AppState,
    db: &PgPool,
    run: &FactoryRun,
    github: &yarvis_forge::github::GithubClient,
    number: i64,
    shipped: &str,
    method: yarvis_forge::types::pr::MergeMethod,
) -> Result<(), String> {
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    let Some(locked) = lock_and_get_ticket_run(&mut tx, run.ticket.id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    if locked.ticket.status != "pr_open"
        || locked.paused_at.is_some()
        || locked.ticket.shipped_head_sha.as_deref() != Some(shipped)
        || locked.ticket.shipped_base_ref != run.ticket.shipped_base_ref
    {
        return Ok(());
    }
    under_lock(github.merge_pull_request(
        &run.ticket.repo_owner,
        &run.ticket.repo_name,
        number,
        method,
        shipped,
    ))
    .await?;
    record_ticket_event(&mut *tx, run, "auto_merged", None)
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    end_as_merged(state, run.ticket.id).await
}

/// Rings about a PR that isn't merging, once per commit and reason. Yarvis
/// goes on trying, since a re-run check or a review can clear it.
async fn tell_user_once(
    db: &PgPool,
    run: &FactoryRun,
    number: i64,
    held: &Held,
) -> Result<(), String> {
    let shipped = run.ticket.shipped_head_sha.as_deref().unwrap_or_default();
    let short: String = shipped.chars().take(7).collect();
    let told_as = format!("{short}: {}", held.why);
    let told: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_events
                        WHERE ticket_id = $1 AND kind = 'auto_merge_waiting' AND detail = $2)",
    )
    .bind(run.ticket.id)
    .bind(&told_as)
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    if told {
        return Ok(());
    }
    let detail = held
        .detail
        .as_ref()
        .map_or(String::new(), |detail| format!(" ({detail})"));
    let body = format!(
        "PR #{number} passed review but hasn't merged: {}{detail}. Yarvis merges it if that clears, or you can merge it yourself.",
        held.why
    );
    tell_user_pr_is_ready(db, run, &body)
        .await
        .map_err(|e| e.to_string())?;
    record_ticket_event(db, run, "auto_merge_waiting", Some(&told_as))
        .await
        .map_err(|e| e.to_string())
}
