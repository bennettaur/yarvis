//! Approving and merging a PR the bot opened. The bot authored it, so the user
//! is a different account and GitHub lets them approve it; that approval is
//! what the repo's rules require, and no model can produce it.
//!
//! **Approve** on the run's approval request submits a GitHub approval as the
//! user, through their saved token ([`approve_pr`]), and marks the PR ready
//! for review. Only the user answers it, from the UI: agent tools, chat tools
//! and heads-down never answer factory requests. The engine merges through
//! the app once ([`follow_app_prs`]):
//!
//! - the review it submitted (matched by the id it recorded) is still
//!   `APPROVED` and wasn't dismissed;
//! - that review's commit is the PR's current head;
//! - that head is the commit the engine published itself;
//! - the PR is out of draft, at least one check ran, and every check passed.
//!
//! An approval from anywhere else doesn't count, since a session running
//! with the user's `gh` login could approve the bot's PR as them. When the
//! user approves on GitHub instead, the request asks them to confirm in
//! Yarvis. The merge passes the approved commit, so a push after the
//! approval fails it.

use sqlx::PgPool;
use uuid::Uuid;
use yarvis_forge::github::GithubClient;
use yarvis_forge::types::pr::{MergeMethod, PrStatus};

use super::{GithubIdentity, claim_run, engine_client, release_run};
use crate::AppState;
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::factory::engine::tick_soon;
use crate::features::factory::requests::{
    APPROVE_OPTION, AnswerError, Answered, BodySource, FactoryRequest, NewRunRequest, RequestKind,
    RequestOption, RequestPurpose, choose_one_of, insert_run_request, record_answer, ring_for,
    ticket_label,
};
use crate::features::factory::ship::{ask_about_closed_pr, end_as_merged};
use crate::features::factory::steps::lock_run;
use crate::features::factory::store::{
    FactoryRun, clear_request_bells, get_run, lock_and_get_run, record_event,
};
use crate::features::github::github_client;

/// Said on the approval request once the engine sees an approval it didn't
/// submit, so the user knows to confirm it here.
const OUTSIDE_APPROVAL_NOTE: &str = "GitHub shows an approval on this PR that wasn't made from Yarvis. It doesn't count toward the merge: approve here to merge it.";

/// How long an approved PR may show no checks at all before the user hears
/// about it. Long enough for a busy CI queue to pick the PR up.
const NO_CHECKS_GRACE_MINUTES: i64 = 30;

/// How long one tick may hold a run while it moves its PR on. GitHub calls
/// time out well within it.
const FOLLOW_CLAIM_SECONDS: i32 = 120;

fn approve_options() -> Vec<RequestOption> {
    vec![RequestOption {
        label: APPROVE_OPTION.into(),
        recommended: true,
    }]
}

fn ticket(run: &FactoryRun) -> String {
    ticket_label(&run.repo_owner, &run.repo_name, run.source_number)
}

fn merge_bell_key(run_id: Uuid) -> String {
    format!("factory-merge:{run_id}")
}

/// Whether `run` is waiting for the user's approval: shipping on the app
/// identity, with its PR's review passed on the commit the engine published.
/// A review that passed on any other commit doesn't let it be approved.
fn awaits_approval(run: &FactoryRun) -> bool {
    run.status == "pr_open"
        && run.github_identity() == GithubIdentity::App
        && run.published_head_sha.is_some()
        && run.shipped_head_sha == run.published_head_sha
}

/// Files the request the user approves the run's PR from, and rings the
/// bell. Nothing when the run already has an open request, or isn't
/// waiting for an approval ([`awaits_approval`]).
pub async fn request_approval(db: &PgPool, run: &FactoryRun, note: Option<&str>) {
    let filed = async {
        let mut tx = db.begin().await?;
        let Some(run) = lock_and_get_run(&mut tx, run.id).await? else {
            return Ok(None);
        };
        let Some(number) = run.pr_number.filter(|_| awaits_approval(&run)) else {
            return Ok(None);
        };
        let title = format!("Approve factory PR: {}#{number}", run.repo_name);
        let mut body = format!(
            "The factory built {} ({}) and opened PR #{number} as the yarvis bot, and its PR \
             reviewer passed it. Approving submits your GitHub approval on the commit the \
             factory published; the factory merges the PR once CI passes.",
            ticket(&run),
            run.source_title
        );
        if let Some(note) = note {
            body = format!("{note}\n\n{body}");
        }
        let options = approve_options();
        let id = insert_run_request(
            &mut tx,
            &NewRunRequest {
                run_id: run.id,
                step_id: None,
                kind: RequestKind::Gate,
                title: &title,
                body: &body,
                body_source: BodySource::App,
                purpose: RequestPurpose::ApprovePr,
                checker_notes: None,
                options: &options,
            },
        )
        .await?;
        tx.commit().await?;
        Ok::<_, sqlx::Error>(id)
    }
    .await;
    match filed {
        Ok(Some(id)) => ring_for(db, id).await,
        Ok(None) => {}
        Err(e) => tracing::warn!("[factory] couldn't file the approval request: {e}"),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ApproveError {
    /// Why the approval can't be made, for the user.
    Refused(String),
    Failed(String),
}

impl ApproveError {
    fn message(self) -> String {
        match self {
            Self::Refused(why) | Self::Failed(why) => why,
        }
    }
}

/// Submits the user's GitHub approval of the run's PR, on the commit the
/// engine published, records the review the engine will merge on, and marks
/// the PR ready for review so its CI runs.
///
/// This is the one way a factory PR on an app-identity repo gets approved
/// from Yarvis. It runs only from the user answering the run's approval
/// request in the UI. A step that proves the approval came from the user
/// (a device-bound signature) belongs in front of this call.
pub async fn approve_pr(state: &AppState, run_id: Uuid) -> Result<(), ApproveError> {
    let refused = |why: &str| ApproveError::Refused(why.to_string());
    let failed = |e: String| ApproveError::Failed(e);
    let db = state.db.pool().map_err(|e| failed(e.to_string()))?;
    let run = get_run(db, run_id)
        .await
        .map_err(|e| failed(e.to_string()))?
        .ok_or_else(|| refused("the run no longer exists"))?;
    if run.status != "pr_open" || run.github_identity() != GithubIdentity::App {
        return Err(refused(
            "the run has no PR from the factory waiting to merge",
        ));
    }
    let (Some(number), Some(published)) = (run.pr_number, run.published_head_sha.clone()) else {
        return Err(refused("the factory hasn't published this run's PR"));
    };
    if !awaits_approval(&run) {
        return Err(refused(
            "the PR review didn't pass on the commit the factory published, so it can't be approved",
        ));
    }
    let number = i64::from(number);
    let (owner, repo) = (&run.repo_owner, &run.repo_name);
    let engine = engine_client(state, owner, repo).await.map_err(failed)?;
    let status = engine
        .pr_status(owner, repo, number)
        .await
        .map_err(|e| failed(format!("couldn't read PR #{number}: {e}")))?;
    if status.merged || status.state != "open" {
        return Err(refused("the PR is no longer open"));
    }
    if status.head_sha.as_deref() != Some(published.as_str()) {
        return Err(refused(
            "the PR's head isn't the commit the factory published, so it can't be approved from Yarvis",
        ));
    }
    let user = github_client(state)
        .await
        .map_err(failed)?
        .ok_or_else(|| refused("sign in to GitHub in Settings first: the approval is yours"))?;
    let review = user
        .approve_pull_request(owner, repo, number, &published)
        .await
        .map_err(|e| failed(format!("GitHub refused the approval: {e}")))?;
    if review.commit_id != published {
        return Err(refused("GitHub recorded the approval on another commit"));
    }
    let recorded = sqlx::query(
        "UPDATE factory_runs SET approval_review_id = $2, approval_sha = $3, approved_at = now(),
                updated_at = now()
         WHERE id = $1 AND status = 'pr_open' AND published_head_sha = $3",
    )
    .bind(run.id)
    .bind(review.id)
    .bind(&published)
    .execute(db)
    .await
    .map_err(|e| failed(e.to_string()))?
    .rows_affected();
    if recorded != 1 {
        return Err(refused("the run changed while the approval was being made"));
    }
    if let Err(e) = record_event(db, run.id, "approved", Some(&review.id.to_string())).await {
        tracing::warn!("[factory] couldn't record the approval: {e}");
    }
    // Best-effort: the tick marks it ready too, and never merges a draft.
    if let Err(e) = mark_ready(&engine, &run, number).await {
        tracing::warn!("[factory] couldn't mark PR #{number} ready for review: {e}");
    }
    Ok(())
}

/// Takes the PR out of draft. True when it was a draft.
async fn mark_ready(
    engine: &GithubClient,
    run: &FactoryRun,
    number: i64,
) -> Result<bool, yarvis_forge::github::ClientError> {
    let (owner, repo) = (&run.repo_owner, &run.repo_name);
    if !engine.pull_request_is_draft(owner, repo, number).await? {
        return Ok(false);
    }
    engine.mark_ready(owner, repo, number).await?;
    Ok(true)
}

/// The user's answer to an approval request. The approval goes to GitHub
/// first; the request closes only once it is recorded, so a refusal leaves it
/// open to try again.
pub(in crate::features::factory) async fn answer_approval(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
) -> Result<Answered, AnswerError> {
    if choice != Some(APPROVE_OPTION) {
        return Err(AnswerError::Invalid(choose_one_of(request)));
    }
    approve_pr(state, request.run_id)
        .await
        .map_err(|e| AnswerError::Invalid(e.message()))?;
    let db = state
        .db
        .pool()
        .map_err(|e| AnswerError::Invalid(e.to_string()))?;
    let mut tx = db.begin().await?;
    lock_run(&mut tx, request.run_id).await?;
    let answered = record_answer(&mut tx, request.id, None, choice).await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    tick_soon(state);
    if !answered {
        return Err(AnswerError::Closed);
    }
    Ok(Answered::Approved)
}

/// What the tick found on an app-identity PR.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    /// Merged or closed on GitHub.
    End(PrEnded),
    /// No recorded approval yet: the request stays open.
    AwaitApproval,
    /// The recorded approval no longer holds: the user approves again.
    Lapsed(&'static str),
    WaitForChecks,
    /// No check has reported on the head yet. Never merged on: a PR whose CI
    /// didn't start would otherwise merge untested.
    NoChecks,
    ChecksFailed,
    Merge,
}

/// Whether the recorded approval still allows a merge, and if so whether CI
/// does. `review` is GitHub's current state of the recorded review.
fn judge(
    run: &FactoryRun,
    status: &PrStatus,
    review: Option<&yarvis_forge::github::PrReviewState>,
) -> Next {
    if status.merged {
        return Next::End(PrEnded::Merged);
    }
    if status.state != "open" {
        return Next::End(PrEnded::Closed);
    }
    let Some(approved) = run.approval_sha.as_deref() else {
        return Next::AwaitApproval;
    };
    let Some(review) = review else {
        return Next::Lapsed("the approval you made from Yarvis is gone from GitHub");
    };
    if review.state != "APPROVED" {
        return Next::Lapsed("your approval was dismissed or changed on GitHub");
    }
    if review.commit_id.as_deref() != Some(approved) {
        return Next::Lapsed("your approval is on a different commit");
    }
    if status.head_sha.as_deref() != Some(approved) {
        return Next::Lapsed("the PR changed after you approved it");
    }
    if run.published_head_sha.as_deref() != Some(approved) {
        return Next::Lapsed("the approved commit isn't the one the factory published");
    }
    if status.checks.failure > 0 {
        return Next::ChecksFailed;
    }
    if status.checks.pending > 0 {
        return Next::WaitForChecks;
    }
    if status.checks.total == 0 {
        return Next::NoChecks;
    }
    Next::Merge
}

/// How an app-identity PR left the open state on GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrEnded {
    Merged,
    Closed,
}

/// Settles a run whose PR merged or closed, the way a shipping run's is
/// settled: a merge ends it as `merged`, a close asks the user (accept it,
/// or queue the ticket again). Either way the approval request and the
/// merge bell go, since there is nothing left to approve or merge.
async fn settle_ended_pr(
    state: &AppState,
    db: &PgPool,
    run: &FactoryRun,
    how: PrEnded,
) -> Result<(), String> {
    match how {
        PrEnded::Merged => end_as_merged(state, run.id).await?,
        PrEnded::Closed => {
            // The question about the close is filed only once no other
            // request is open.
            let mut tx = db.begin().await.map_err(|e| e.to_string())?;
            lock_run(&mut tx, run.id).await.map_err(|e| e.to_string())?;
            let cancelled: Vec<Uuid> = sqlx::query_scalar(
                "UPDATE factory_requests SET status = 'cancelled'
                 WHERE run_id = $1 AND status = 'open' AND purpose = $2 RETURNING id",
            )
            .bind(run.id)
            .bind(RequestPurpose::ApprovePr.as_str())
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())?;
            clear_request_bells(db, &cancelled).await;
            ask_about_closed_pr(state, run).await?;
        }
    }
    if let Err(e) =
        resolve_raised_attention(db, &merge_bell_key(run.id), AttentionSource::System).await
    {
        tracing::warn!(
            "[factory] couldn't clear the merge bell for run {}: {e}",
            run.id
        );
    }
    Ok(())
}

/// Tells the user about a merge that can't go ahead, once per problem
/// (`problem` names it) for each approval, under one bell item per run, so a
/// problem that lasts doesn't ring every minute.
async fn raise_merge_problem(db: &PgPool, run: &FactoryRun, problem: &str, body: String) {
    let first: sqlx::Result<bool> = sqlx::query_scalar(
        "SELECT NOT EXISTS (
             SELECT 1 FROM factory_events e JOIN factory_runs f ON f.id = e.run_id
             WHERE e.run_id = $1 AND e.kind = 'merge_blocked' AND e.detail = $2
               AND e.created_at >= COALESCE(f.approved_at, f.created_at))",
    )
    .bind(run.id)
    .bind(problem)
    .fetch_one(db)
    .await;
    match first {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            tracing::warn!("[factory] couldn't check for an earlier merge bell: {e}");
            return;
        }
    }
    if let Err(e) = record_event(db, run.id, "merge_blocked", Some(problem)).await {
        tracing::warn!("[factory] couldn't record the blocked merge: {e}");
        return;
    }
    let raised = raise_attention(
        db,
        RaiseAttention {
            body: Some(body),
            nav_target: Some(AttentionNavTarget::Factory {
                run_id: run.id.to_string(),
            }),
            dedupe_key: Some(merge_bell_key(run.id)),
            ..RaiseAttention::new(
                AttentionCategory::Build,
                RaisableKind::Action,
                format!("Factory PR not merged: {}", ticket(run)),
            )
        },
    )
    .await;
    if let Err(e) = raised {
        tracing::warn!("[factory] couldn't raise the merge bell: {e}");
    }
}

/// Whether the approval was recorded more than [`NO_CHECKS_GRACE_MINUTES`]
/// ago.
async fn waited_past_grace(db: &PgPool, run_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT COALESCE(approved_at < now() - make_interval(mins => $2), false)
         FROM factory_runs WHERE id = $1",
    )
    .bind(run_id)
    .bind(NO_CHECKS_GRACE_MINUTES as i32)
    .fetch_one(db)
    .await
}

/// Points the open approval request at an approval made outside Yarvis,
/// once, and rings its bell again.
async fn note_outside_approval(state: &AppState, engine: &GithubClient, run: &FactoryRun) {
    let (Ok(db), Some(number), Some(published)) = (
        state.db.pool(),
        run.pr_number,
        run.published_head_sha.as_deref(),
    ) else {
        return;
    };
    let reviews = match engine
        .pull_request_reviews(&run.repo_owner, &run.repo_name, i64::from(number))
        .await
    {
        Ok(reviews) => reviews,
        Err(e) => {
            tracing::warn!("[factory] couldn't read the reviews on PR #{number}: {e}");
            return;
        }
    };
    let approved_outside = reviews
        .iter()
        .any(|r| r.state == "APPROVED" && r.commit_id.as_deref() == Some(published));
    if !approved_outside {
        return;
    }
    let noted: sqlx::Result<Option<Uuid>> = sqlx::query_scalar(
        "UPDATE factory_requests SET body = $2 || E'\\n\\n' || COALESCE(body, '')
         WHERE run_id = $1 AND status = 'open' AND purpose = 'approve_pr'
           AND position($2 in COALESCE(body, '')) = 0
         RETURNING id",
    )
    .bind(run.id)
    .bind(OUTSIDE_APPROVAL_NOTE)
    .fetch_optional(db)
    .await;
    match noted {
        Ok(Some(id)) => ring_for(db, id).await,
        Ok(None) => {}
        Err(e) => tracing::warn!("[factory] couldn't note the outside approval: {e}"),
    }
}

/// Moves one app-identity PR along. The caller holds the run's claim.
async fn follow(state: &AppState, db: &PgPool, run: &FactoryRun) -> Result<(), String> {
    let Some(number) = run.pr_number.map(i64::from) else {
        return Ok(());
    };
    let (owner, repo) = (&run.repo_owner, &run.repo_name);
    let engine = engine_client(state, owner, repo).await?;
    let status = engine
        .pr_status(owner, repo, number)
        .await
        .map_err(|e| e.to_string())?;
    let review = match run.approval_review_id {
        Some(id) if !status.merged && status.state == "open" => engine
            .pull_request_review(owner, repo, number, id)
            .await
            .map_err(|e| e.to_string())?,
        _ => None,
    };
    match judge(run, &status, review.as_ref()) {
        Next::End(how) => settle_ended_pr(state, db, run, how).await,
        Next::AwaitApproval => {
            request_approval(db, run, None).await;
            note_outside_approval(state, &engine, run).await;
            Ok(())
        }
        Next::Lapsed(why) => {
            let cleared = sqlx::query(
                "UPDATE factory_runs SET approval_review_id = NULL, approval_sha = NULL,
                        approved_at = NULL, updated_at = now()
                 WHERE id = $1 AND approval_review_id IS NOT DISTINCT FROM $2",
            )
            .bind(run.id)
            .bind(run.approval_review_id)
            .execute(db)
            .await
            .map_err(|e| e.to_string())?
            .rows_affected();
            if cleared == 1 {
                let _ = record_event(db, run.id, "approval_lapsed", Some(why)).await;
                let mut fresh = run.clone();
                fresh.approval_review_id = None;
                fresh.approval_sha = None;
                let note = format!("Approve again: {why}.");
                request_approval(db, &fresh, Some(&note)).await;
            }
            Ok(())
        }
        Next::WaitForChecks => Ok(()),
        Next::NoChecks => {
            // Out of draft first: a repo's CI may only run on a ready PR.
            if mark_ready(&engine, run, number)
                .await
                .map_err(|e| e.to_string())?
            {
                return Ok(());
            }
            if waited_past_grace(db, run.id)
                .await
                .map_err(|e| e.to_string())?
            {
                raise_merge_problem(
                    db,
                    run,
                    "no_checks",
                    format!(
                        "You approved PR #{number}, but no CI check has run on it in \
                         {NO_CHECKS_GRACE_MINUTES} minutes, so the factory hasn't merged it. \
                         It merges once checks run and pass."
                    ),
                )
                .await;
            }
            Ok(())
        }
        Next::ChecksFailed => {
            raise_merge_problem(
                db,
                run,
                "ci_failed",
                format!(
                    "You approved PR #{number}, but its CI failed, so the factory hasn't merged it."
                ),
            )
            .await;
            Ok(())
        }
        Next::Merge => {
            // Never merged in the tick that takes it out of draft: CI that
            // runs on ready-for-review gets its chance to report first.
            if mark_ready(&engine, run, number)
                .await
                .map_err(|e| e.to_string())?
            {
                let _ = record_event(db, run.id, "marked_ready", None).await;
                return Ok(());
            }
            let approved = run.approval_sha.as_deref().unwrap_or_default();
            match engine
                .merge_pull_request(owner, repo, number, MergeMethod::Squash, approved)
                .await
            {
                Ok(()) => settle_ended_pr(state, db, run, PrEnded::Merged).await,
                Err(e) => {
                    let _ = record_event(db, run.id, "merge_failed", Some(&e.to_string())).await;
                    raise_merge_problem(
                        db,
                        run,
                        "merge_refused",
                        format!(
                            "You approved PR #{number}, but GitHub refused the merge: {e}. \
                             The factory merges by squash, so the repo must allow squash \
                             merging."
                        ),
                    )
                    .await;
                    Ok(())
                }
            }
        }
    }
}

/// Every tick: checks each app-identity PR waiting to merge, and merges the
/// ones whose recorded approval and CI allow it. One run's failure doesn't
/// stop the rest, and a run another tick is moving on is skipped.
pub async fn follow_app_prs(state: &AppState, db: &PgPool) -> Result<(), String> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM factory_runs WHERE status = 'pr_open' AND github_identity = 'app'",
    )
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    for id in ids {
        match claim_run(db, id, "pr_open", FOLLOW_CLAIM_SECONDS).await {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => {
                tracing::warn!("[factory] couldn't claim run {id}: {e}");
                continue;
            }
        }
        // Read after the claim, so the decision is on the run as it is now.
        let followed = match get_run(db, id).await {
            Ok(Some(run)) => follow(state, db, &run).await,
            Ok(None) => Ok(()),
            Err(e) => Err(e.to_string()),
        };
        release_run(db, id).await;
        if let Err(e) = followed {
            tracing::warn!("[factory] couldn't move app PR for run {id} on: {e}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use yarvis_forge::github::PrReviewState;
    use yarvis_forge::types::pr::ChecksSummary;

    fn status(head: &str, pending: i64, failure: i64) -> PrStatus {
        PrStatus {
            state: "open".into(),
            merged: false,
            mergeable: Some(true),
            mergeable_state: "clean".into(),
            head_sha: Some(head.into()),
            checks: ChecksSummary {
                total: 3,
                success: 3 - pending - failure,
                failure,
                pending,
            },
        }
    }

    fn review(state: &str, commit: &str) -> PrReviewState {
        PrReviewState {
            id: 9,
            state: state.into(),
            commit_id: Some(commit.into()),
            author_login: Some("user".into()),
        }
    }

    fn run(approved: Option<&str>, published: &str) -> FactoryRun {
        let mut run = FactoryRun::for_tests();
        run.status = "pr_open".into();
        run.github_identity = Some("app".into());
        run.pr_number = Some(5);
        run.published_head_sha = Some(published.into());
        run.approval_review_id = approved.map(|_| 9);
        run.approval_sha = approved.map(str::to_string);
        run
    }

    #[test]
    fn only_the_recorded_approval_on_the_published_head_merges() {
        let ok = run(Some("p1"), "p1");
        assert_eq!(
            judge(&ok, &status("p1", 0, 0), Some(&review("APPROVED", "p1"))),
            Next::Merge
        );
        assert_eq!(
            judge(&run(None, "p1"), &status("p1", 0, 0), None),
            Next::AwaitApproval
        );
        assert!(matches!(
            judge(&ok, &status("p1", 0, 0), Some(&review("DISMISSED", "p1"))),
            Next::Lapsed(_)
        ));
        assert!(matches!(
            judge(&ok, &status("p2", 0, 0), Some(&review("APPROVED", "p1"))),
            Next::Lapsed(_)
        ));
        assert!(matches!(
            judge(&ok, &status("p1", 0, 0), None),
            Next::Lapsed(_)
        ));
        assert!(matches!(
            judge(
                &run(Some("p1"), "p2"),
                &status("p1", 0, 0),
                Some(&review("APPROVED", "p1"))
            ),
            Next::Lapsed(_)
        ));
    }

    #[test]
    fn ci_decides_when_an_approved_pr_merges() {
        let ok = run(Some("p1"), "p1");
        let approved = review("APPROVED", "p1");
        assert_eq!(
            judge(&ok, &status("p1", 1, 0), Some(&approved)),
            Next::WaitForChecks
        );
        assert_eq!(
            judge(&ok, &status("p1", 0, 1), Some(&approved)),
            Next::ChecksFailed
        );
    }

    #[test]
    fn a_pr_merged_or_closed_on_github_ends_the_run() {
        let ok = run(None, "p1");
        let merged = PrStatus {
            merged: true,
            state: "closed".into(),
            ..status("p1", 0, 0)
        };
        assert_eq!(judge(&ok, &merged, None), Next::End(PrEnded::Merged));
        let closed = PrStatus {
            state: "closed".into(),
            ..status("p1", 0, 0)
        };
        assert_eq!(judge(&ok, &closed, None), Next::End(PrEnded::Closed));
    }

    #[test]
    fn an_approved_pr_with_no_checks_waits_instead_of_merging() {
        let ok = run(Some("p1"), "p1");
        let none = PrStatus {
            checks: ChecksSummary {
                total: 0,
                success: 0,
                failure: 0,
                pending: 0,
            },
            ..status("p1", 0, 0)
        };
        assert_eq!(
            judge(&ok, &none, Some(&review("APPROVED", "p1"))),
            Next::NoChecks
        );
    }
}
