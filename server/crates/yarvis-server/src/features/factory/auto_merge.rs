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
//! A PR that went to the user during its review is theirs to merge.

use chrono::Utc;
use sqlx::PgPool;

use super::app_identity::GithubIdentity;
use super::app_identity::approve::{Next, judge_merge, mark_ready_now, under_lock};
use super::lines::current_lines;
use super::ship::{end_as_merged, tell_user_pr_is_ready};
use super::store::{FactoryRun, lock_and_get_ticket_run, record_ticket_event};
use crate::AppState;
use crate::factory_lines::{FactoryLine, LineMerge};
use crate::features::github::github_client;

/// How often such a run's PR is read. CI usually ends minutes after the
/// review does.
pub(super) const RECHECK: chrono::Duration = chrono::Duration::minutes(2);

/// How long after the PR left draft it may wait on CI, a branch rule or a
/// reviewer before the user is told it needs them.
const GRACE: chrono::Duration = chrono::Duration::hours(1);

/// Whether the line merges this run's PRs. The line as it is now has to agree
/// with the run's snapshot, so turning the setting off also stops runs already
/// under way.
pub(super) fn wanted(state: &AppState, run: &FactoryRun) -> bool {
    let auto = |line: &FactoryLine| line.merge == LineMerge::Auto;
    run.ticket.github_identity() == GithubIdentity::User
        && run.line().is_some_and(|line| {
            auto(&line)
                && current_lines(state)
                    .iter()
                    .any(|now| now.id == line.id && auto(now))
        })
}

/// Whether the line merges this run's PR and its reviewer passed what the run
/// ships without anyone having to step in.
pub(super) async fn applies(state: &AppState, db: &PgPool, run: &FactoryRun) -> sqlx::Result<bool> {
    if !wanted(state, run) {
        return Ok(false);
    }
    let clean: Option<bool> = sqlx::query_scalar(
        "SELECT verdict = 'pass' AND NOT COALESCE(needs_human, false) AND app_flag IS NULL
         FROM factory_pr_reviews
         WHERE ticket_id = $1 AND head_sha = $2 AND base_ref = $3 AND verdict IS NOT NULL
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(run.ticket.id)
    .bind(run.ticket.shipped_head_sha.as_deref())
    .bind(run.ticket.shipped_base_ref.as_deref())
    .fetch_optional(db)
    .await?;
    Ok(clean.unwrap_or(false))
}

/// Takes the run's PR one step closer to merged.
pub(super) async fn advance(
    state: &AppState,
    db: &PgPool,
    run: &FactoryRun,
    number: i64,
) -> Result<(), String> {
    if !applies(state, db, run).await.map_err(|e| e.to_string())? {
        return Ok(());
    }
    let Some(shipped) = run.ticket.shipped_head_sha.as_deref() else {
        return Ok(());
    };
    let github = github_client(state)
        .await?
        .ok_or("GitHub token not configured")?;
    let (owner, repo) = (&run.ticket.repo_owner, &run.ticket.repo_name);
    let pr = github
        .factory_pr_state(owner, repo, number)
        .await
        .map_err(|e| e.to_string())?;
    // Merged, closed or changed since the caller read it: its next look says so.
    if pr.merged
        || pr.state != "OPEN"
        || pr.head_sha.as_deref() != Some(shipped)
        || pr.base_ref != run.ticket.shipped_base_ref
    {
        return Ok(());
    }
    let ready_at = run.ticket.pr_ready_at.as_ref().map(|at| at.0);
    // Someone put the PR back to draft, which holds it.
    if pr.is_draft && ready_at.is_some() {
        return Ok(());
    }
    let Some(ready_at) = ready_at else {
        return mark_ready_now(db, run, &github, number, pr.is_draft).await;
    };
    let waited = Utc::now() - ready_at > GRACE;
    let why = match judge_merge(&pr, shipped, ready_at, Utc::now()) {
        Next::Merge => {
            let Err(e) = merge(state, db, run, &github, number, shipped, pr.merge_method()).await
            else {
                return Ok(());
            };
            format!("GitHub refused the merge: {e}")
        }
        Next::ChecksFailed => "a check failed".to_string(),
        Next::WaitForChecks if waited => "a check is still running or was cancelled".to_string(),
        Next::NoChecks if waited => {
            "no CI check has passed on it, and Yarvis doesn't merge untested code".to_string()
        }
        Next::NotClean(merge_state) if waited => format!(
            "GitHub doesn't allow the merge yet (merge state {merge_state}): it may need a review, a required check or an update from its base branch"
        ),
        _ => return Ok(()),
    };
    tell_user_once(db, run, number, shipped, &why).await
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
    shipped: &str,
    why: &str,
) -> Result<(), String> {
    let short: String = shipped.chars().take(7).collect();
    let detail = format!("{short}: {why}");
    let told: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_events
                        WHERE ticket_id = $1 AND kind = 'auto_merge_waiting' AND detail = $2)",
    )
    .bind(run.ticket.id)
    .bind(&detail)
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    if told {
        return Ok(());
    }
    record_ticket_event(db, run, "auto_merge_waiting", Some(&detail))
        .await
        .map_err(|e| e.to_string())?;
    let body = format!(
        "PR #{number} passed review but hasn't merged: {why}. Yarvis merges it if that clears, or you can merge it yourself."
    );
    tell_user_pr_is_ready(db, run, &body)
        .await
        .map_err(|e| e.to_string())
}
