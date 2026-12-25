//! Approving and merging a PR the bot opened. The bot authored it, so the user
//! is a different account and GitHub lets them approve it; that approval is
//! what the repo's rules require, and no model can produce it.
//!
//! **Approve** on the run's approval request submits a GitHub approval as the
//! user, through their saved token ([`approve_pr`]). Only the user answers it,
//! from the UI: agent tools, chat tools and heads-down never answer factory
//! requests. The engine then takes the PR out of draft on one tick and merges
//! it through the app on a later one ([`follow_app_prs`]), once:
//!
//! - the review it submitted (matched by the id it recorded) is still
//!   `APPROVED` and wasn't dismissed;
//! - that review's commit is the PR's current head;
//! - that head is the commit the engine published itself;
//! - the PR still targets the branch its review read;
//! - the PR has been out of draft for a settle time, and on the approved
//!   commit no check is failing, running, expected or cancelled, and at
//!   least one passed (skipped, neutral and stale checks don't count);
//! - GitHub reports the merge state as `CLEAN`, so the repo's required
//!   checks and rules hold;
//! - the base branch has required status checks, so a check the PR adds
//!   itself can't stand in for CI.
//!
//! An approval from anywhere else doesn't count, since a session running
//! with the user's `gh` login could approve the bot's PR as them. When the
//! user approves on GitHub instead, the request asks them to confirm in
//! Yarvis. The merge passes the approved commit, so a push after the
//! approval fails it.

use chrono::{DateTime, Duration, Utc};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_forge::github::{CheckOutcome, FactoryPrState, GithubClient, PrReviewState};
use yarvis_forge::types::pr::MergeMethod;

use super::publish::merge_message;
use super::{GithubIdentity, claim_ticket, engine_client, release_ticket};
use crate::AppState;
use crate::error::ApiError;
use crate::features::factory::engine::tick_soon;
use crate::features::factory::notes::send_step_message;
use crate::features::factory::protocol::app_merge_fix_message;
use crate::features::factory::publish_scan::{HeldSecrets, scan};
use crate::features::factory::refine::stop_sessions_of;
use crate::features::factory::requests::{
    APPROVE_OPTION, AnswerError, AnswerVia, Answered, BodySource, FAIL_OPTION, FAILED_BY_USER,
    FIX_AGAIN_OPTION, FactoryRequest, NewRunRequest, PAUSED_REFUSAL, REVIEW_AGAIN_OPTION,
    RequestKind, RequestOption, RequestPurpose, SHIP_AS_IS_OPTION, answer_pool, choose_one_of,
    insert_run_request, record_answer, ring_for,
};
use crate::features::factory::ship::{
    ask_about_changed_pr, ask_about_closed_pr, review_shipping_pr_again,
};
use crate::features::factory::steps::{StepKind, lock_run, start_step};
use crate::features::factory::store::{
    FactoryRun, ShipEnd, Stage, clear_request_bells, end_shipping_in, get_run, get_ticket_run,
    lock_and_get_ticket_run, lock_ticket, record_ticket_event, reopen_shipping,
};
use crate::features::github::github_client;
use crate::features::signed_approvals::UncheckedApproval;
use crate::features::workspaces::service::repo_requires_signed_approval;

/// Said on the approval request once the engine sees an approval it didn't
/// submit, so the user knows to confirm it here.
const OUTSIDE_APPROVAL_NOTE: &str = "GitHub shows an approval on this PR that wasn't made from Yarvis. It doesn't count toward the merge: approve here to merge it.";

/// How long an approved PR may show no passed check, or a merge state that
/// isn't clean, before the user is asked about it. Long enough for a busy CI
/// queue to pick the PR up.
const NO_CHECKS_GRACE_MINUTES: i64 = 30;

/// How long a check on an approved PR may stay pending, expected or queued
/// before the user is asked about it, rather than waiting on it forever.
const PENDING_GRACE_MINUTES: i64 = 60;

/// How long after the PR leaves draft the engine waits before merging, so
/// CI that starts on ready-for-review registers as pending first.
const READY_SETTLE_MINUTES: i64 = 2;

/// How long one tick may hold a run while it moves its PR on. A slow GitHub
/// can outlast it, so what acts on the PR checks the run again under its lock.
const FOLLOW_CLAIM_SECONDS: i32 = 120;

/// How long a GitHub call may take while it holds a run's lock, which a pause,
/// a cancel and the rest of the tick wait on.
const LOCKED_CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Waits for a GitHub call made under a run's lock. One that times out may
/// still have landed, so the caller must be safe to run again.
pub(in crate::features::factory) async fn under_lock<T, E: std::fmt::Display>(
    call: impl Future<Output = Result<T, E>>,
) -> Result<T, String> {
    match tokio::time::timeout(LOCKED_CALL_TIMEOUT, call).await {
        Ok(answer) => answer.map_err(|e| e.to_string()),
        Err(_) => Err("GitHub took too long to answer".to_string()),
    }
}

/// Refuses an approval with no signature on a repo that requires one. The
/// chat assistant can't send one.
const SIGNATURE_NEEDED: &str = "this repo requires approvals signed with a hardware security key: send one with the answer to this request";

/// What GitHub shows on an approval the engine dismissed.
const DISMISSED_NOTE: &str = "Dismissed by Yarvis: this approval no longer applies to the PR.";

fn options(labels: &[&str]) -> Vec<RequestOption> {
    labels
        .iter()
        .enumerate()
        .map(|(i, label)| RequestOption {
            label: (*label).into(),
            recommended: i == 0,
        })
        .collect()
}

/// Whether `run` is waiting for the user's approval: shipping on the app
/// identity, with its PR's review passed on the commit the engine published.
/// A review that passed on any other commit doesn't let it be approved.
fn awaits_approval(run: &FactoryRun) -> bool {
    run.ticket.status == "pr_open"
        && run.ticket.github_identity() == GithubIdentity::App
        && run.ticket.published_head_sha.is_some()
        && run.ticket.shipped_head_sha == run.ticket.published_head_sha
}

/// Files a request about a ticket's PR under the run's lock and rings its bell.
/// Nothing when the ticket already has an open request, or its run is paused.
async fn file_request(
    db: &PgPool,
    ticket_id: Uuid,
    kind: RequestKind,
    purpose: RequestPurpose,
    compose: impl FnOnce(&FactoryRun) -> Option<(String, String, Vec<RequestOption>)>,
) {
    let filed = async {
        let mut tx = db.begin().await?;
        let Some(run) = lock_and_get_ticket_run(&mut tx, ticket_id)
            .await?
            .filter(|run| run.paused_at.is_none())
        else {
            return Ok(None);
        };
        let Some((title, body, options)) = compose(&run) else {
            return Ok(None);
        };
        let id = insert_run_request(
            &mut tx,
            &NewRunRequest {
                run_id: run.id,
                ticket_id: Some(ticket_id),
                step_id: None,
                kind,
                title: &title,
                body: &body,
                body_source: BodySource::App,
                purpose,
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
        Err(e) => tracing::warn!(
            "[factory] couldn't file the {} request: {e}",
            purpose.as_str()
        ),
    }
}

/// Whether the user chose Ship it as is on the run's PR review since its
/// last review, rather than the reviewer passing it.
async fn shipped_as_is(db: &PgPool, ticket_id: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM factory_requests q
             WHERE q.ticket_id = $1 AND q.status = 'answered' AND q.choice = $2
               AND q.purpose = 'pr_review_unresolved'
               AND q.answered_at > COALESCE(
                   (SELECT max(r.created_at) FROM factory_pr_reviews r WHERE r.ticket_id = $1),
                   '-infinity'))",
    )
    .bind(ticket_id)
    .bind(SHIP_AS_IS_OPTION)
    .fetch_one(db)
    .await
    .unwrap_or(false)
}

/// Files the request the user approves the run's PR from, and rings the
/// bell. Nothing when the run already has an open request, or isn't
/// waiting for an approval ([`awaits_approval`]).
pub async fn request_approval(db: &PgPool, run: &FactoryRun, note: Option<&str>) {
    let how = if shipped_as_is(db, run.ticket.id).await {
        "you chose to ship it as it was after its PR review"
    } else {
        "its PR reviewer passed it"
    };
    file_request(
        db,
        run.ticket.id,
        RequestKind::Gate,
        RequestPurpose::ApprovePr,
        |run| {
            let number = run.ticket.pr_number.filter(|_| awaits_approval(run))?;
            let mut body = format!(
                "The factory built {} ({}) and opened PR #{number} as the yarvis bot, and {how}. \
             Approving submits your GitHub approval on the commit the factory published; the \
             factory merges the PR once CI passes. Fail the run to close the PR instead.",
                run.ticket_label(),
                run.build_title()
            );
            if let Some(note) = note {
                body = format!("{note}\n\n{body}");
            }
            Some((
                format!("Approve factory PR: {}#{number}", run.ticket.repo_name),
                body,
                options(&[APPROVE_OPTION, FAIL_OPTION]),
            ))
        },
    )
    .await;
}

/// Asks the user about a PR whose review passed a head the engine didn't
/// publish. It can't be approved: the factory merges only its own commits.
pub(in crate::features::factory) async fn ask_about_unpublished(db: &PgPool, run: &FactoryRun) {
    file_request(
        db,
        run.ticket.id,
        RequestKind::Escalation,
        RequestPurpose::AppPrUnpublished,
        |run| {
            let number = run.ticket.pr_number?;
            (run.ticket.status == "pr_open").then(|| {
                (
                    format!(
                        "Factory PR has commits it didn't publish: {}",
                        run.ticket_label()
                    ),
                    format!(
                        "PR #{number} has commits the factory didn't publish, so it can't be \
                         approved or merged from Yarvis. Review again sends the PR as it is \
                         now back to the PR reviewer; Fail the run closes it."
                    ),
                    options(&[REVIEW_AGAIN_OPTION, FAIL_OPTION]),
                )
            })
        },
    )
    .await;
}

/// Why the engine couldn't merge an approved PR, for the user and the
/// builder.
enum MergeBlock {
    ChecksFailed,
    HeadMoved,
    Refused(String),
    /// Waited past its grace on checks that don't finish, no passed check,
    /// or a merge state that isn't clean. The words say which.
    Stuck(String),
}

impl MergeBlock {
    fn purpose(&self) -> RequestPurpose {
        match self {
            Self::ChecksFailed => RequestPurpose::AppChecksFailed,
            Self::HeadMoved => RequestPurpose::AppHeadMoved,
            Self::Refused(_) => RequestPurpose::AppMergeRefused,
            Self::Stuck(_) => RequestPurpose::AppMergeBlocked,
        }
    }

    fn reason(&self, number: i64) -> String {
        match self {
            Self::ChecksFailed => format!("PR #{number}'s CI failed"),
            Self::HeadMoved => format!("PR #{number} moved past the commit you approved"),
            Self::Refused(why) => format!(
                "GitHub refused to merge PR #{number} ({why}); the factory merges by squash, so \
                 the repo must allow squash merging"
            ),
            Self::Stuck(why) => why.clone(),
        }
    }
}

/// Why an approved PR has waited past its grace, for [`MergeBlock::Stuck`].
fn stuck_reason(number: i64, next: &Next) -> String {
    match next {
        Next::WaitForChecks => format!(
            "A check on PR #{number} has been pending, expected, queued or cancelled for over \
             {PENDING_GRACE_MINUTES} minutes"
        ),
        Next::NoChecks => format!(
            "No CI check has passed on the commit you approved on PR #{number} in the \
             {NO_CHECKS_GRACE_MINUTES} minutes since it left draft (skipped, neutral and \
             stale checks don't count)"
        ),
        Next::NotClean(state) if state == "BEHIND" => format!(
            "GitHub says PR #{number} is behind its base branch: update the branch on GitHub, or \
             choose Fix again"
        ),
        Next::NotClean(state) => format!(
            "PR #{number}'s checks passed, but GitHub hasn't allowed the merge for \
             {NO_CHECKS_GRACE_MINUTES} minutes (merge state {state}): a required check or review \
             is missing"
        ),
        _ => format!("PR #{number} can't be merged yet"),
    }
}

/// Asks the user what to do about an approved PR the engine can't merge:
/// another round of fixes, or fail the run.
async fn ask_about_blocked_merge(db: &PgPool, run: &FactoryRun, block: MergeBlock) {
    file_request(
        db,
        run.ticket.id,
        RequestKind::Escalation,
        block.purpose(),
        |run| {
            let number = i64::from(run.ticket.pr_number?);
            (run.ticket.status == "pr_open").then(|| {
                (
                    format!("Factory PR not merged: {}", run.ticket_label()),
                    format!(
                        "{}. The factory hasn't merged it. Fix again sends the builder back \
                         to fix it; the PR is then reviewed and needs your approval again. \
                         Fail the run closes the PR.",
                        block.reason(number)
                    ),
                    options(&[FIX_AGAIN_OPTION, FAIL_OPTION]),
                )
            })
        },
    )
    .await;
}

#[derive(Debug, PartialEq, Eq)]
pub enum ApproveError {
    /// Why the approval can't be made, for the user.
    Refused(String),
    Failed(String),
}

fn from_api(e: ApiError) -> ApproveError {
    let message = match e.detail {
        Some(detail) => format!("{}: {detail}", e.error),
        None => e.error,
    };
    if e.status.is_server_error() {
        ApproveError::Failed(message)
    } else {
        ApproveError::Refused(message)
    }
}

impl ApproveError {
    fn message(self) -> String {
        match self {
            Self::Refused(why) | Self::Failed(why) => why,
        }
    }
}

/// Submits the user's GitHub approval of the run's PR, on the commit the
/// engine published, and records the review the engine will merge on. The
/// engine marks the PR ready on its next tick, never in the one that merges.
///
/// This is the one way a factory PR on an app-identity repo gets approved
/// from Yarvis. It runs only from the user answering the run's approval
/// request in the UI. On a repo that requires signed approvals it also needs
/// a hardware security key's `signature` over this PR and commit. One given
/// on any other repo is checked and posted the same way.
///
/// Returns the transaction that recorded it, still holding the run's lock,
/// for the caller to record the answer in and commit. The lock is taken
/// before the approval is submitted, so a pause or a cancel either stops it
/// or waits until both are recorded.
async fn approve_pr(
    state: &AppState,
    ticket_id: Uuid,
    request_id: Uuid,
    signature: Option<UncheckedApproval>,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, ApproveError> {
    let refused = |why: &str| ApproveError::Refused(why.to_string());
    let failed = |e: String| ApproveError::Failed(e);
    let db = state.db.pool().map_err(|e| failed(e.to_string()))?;
    let run = get_ticket_run(db, ticket_id)
        .await
        .map_err(|e| failed(e.to_string()))?
        .ok_or_else(|| refused("the run no longer exists"))?;
    if run.ticket.status != "pr_open" || run.ticket.github_identity() != GithubIdentity::App {
        return Err(refused(
            "the run has no PR from the factory waiting to merge",
        ));
    }
    let (Some(number), Some(published)) =
        (run.ticket.pr_number, run.ticket.published_head_sha.clone())
    else {
        return Err(refused("the factory hasn't published this run's PR"));
    };
    if !awaits_approval(&run) {
        return Err(refused(
            "the PR review didn't pass on the commit the factory published, so it can't be approved",
        ));
    }
    // Read from the repo rather than the run, so turning the setting on covers
    // runs already waiting.
    let must_sign = repo_requires_signed_approval(db, run.ticket.repo_id)
        .await
        .map_err(|e| failed(e.to_string()))?;
    if must_sign && signature.is_none() {
        return Err(refused(SIGNATURE_NEEDED));
    }
    let number = i64::from(number);
    let (owner, repo) = (&run.ticket.repo_owner, &run.ticket.repo_name);
    let engine = engine_client(state, owner, repo).await.map_err(failed)?;
    let pr = engine
        .factory_pr_state(owner, repo, number)
        .await
        .map_err(|e| failed(format!("couldn't read PR #{number}: {e}")))?;
    if pr.merged || pr.state != "OPEN" {
        return Err(refused("the PR is no longer open"));
    }
    if pr.head_sha.as_deref() != Some(published.as_str()) {
        return Err(refused(
            "the PR's head isn't the commit the factory published, so it can't be approved from Yarvis",
        ));
    }
    let Some(base) = pr
        .base_ref
        .filter(|b| Some(b) == run.ticket.shipped_base_ref.as_ref())
    else {
        return Err(refused(
            "the PR targets a different branch than the one its review read",
        ));
    };
    let user = github_client(state)
        .await
        .map_err(failed)?
        .ok_or_else(|| refused("sign in to GitHub in Settings first: the approval is yours"))?;
    if let Some(signature) = signature {
        let signed = signature.check(state).await.map_err(from_api)?;
        if !signed.covers(owner, repo, number, &published, &base) {
            return Err(refused(
                "the signature is for another commit or PR than the one waiting for approval",
            ));
        }
        signed.post(state, &engine).await.map_err(from_api)?;
    }
    let mut tx = db.begin().await.map_err(|e| failed(e.to_string()))?;
    let locked = lock_and_get_ticket_run(&mut tx, ticket_id)
        .await
        .map_err(|e| failed(e.to_string()))?
        .ok_or_else(|| refused("the run no longer exists"))?;
    if locked.paused_at.is_some() {
        return Err(refused(PAUSED_REFUSAL));
    }
    if !awaits_approval(&locked)
        || locked.ticket.published_head_sha.as_deref() != Some(published.as_str())
    {
        return Err(refused("the run changed while the approval was being made"));
    }
    let open: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM factory_requests WHERE id = $1 AND status = 'open'")
            .bind(request_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|e| failed(e.to_string()))?;
    if open.is_none() {
        return Err(refused("this request was already answered"));
    }
    let review = under_lock(user.approve_pull_request(owner, repo, number, &published))
        .await
        .map_err(|e| {
            failed(format!(
                "GitHub didn't confirm the approval, so check the PR and approve again: {e}"
            ))
        })?;
    // Names the review if recording it fails and it is left on GitHub.
    tracing::info!(
        "[factory] approved {owner}/{repo}#{number} as review {}",
        review.id
    );
    if review.commit_id != published {
        return Err(refused("GitHub recorded the approval on another commit"));
    }
    let recorded = sqlx::query(
        "UPDATE factory_tickets SET approval_review_id = $2, approval_sha = $3, approved_at = now(),
                updated_at = now()
         WHERE id = $1 AND status = 'pr_open' AND published_head_sha = $3",
    )
    .bind(run.ticket.id)
    .bind(review.id)
    .bind(&published)
    .execute(&mut *tx)
    .await
    .map_err(|e| failed(e.to_string()))?
    .rows_affected();
    if recorded != 1 {
        return Err(refused("the run changed while the approval was being made"));
    }
    record_ticket_event(&mut *tx, &run, "approved", Some(&review.id.to_string()))
        .await
        .map_err(|e| failed(e.to_string()))?;
    Ok(tx)
}

/// The ticket a request about a PR is for.
fn about_ticket(request: &FactoryRequest) -> Result<Uuid, AnswerError> {
    request.ticket_id.ok_or(AnswerError::NotFound)
}

/// The user's answer to an approval request. Approve goes to GitHub first;
/// the request closes only once it is recorded, so a refusal leaves it open
/// to try again. Fail the run ends it and closes the bot's PR.
pub(in crate::features::factory) async fn answer_approval(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
    text: Option<&str>,
    via: AnswerVia,
    signature: Option<UncheckedApproval>,
) -> Result<Answered, AnswerError> {
    match choice {
        Some(APPROVE_OPTION) => {}
        Some(FAIL_OPTION) => return fail_app_run(state, request, text, via).await,
        _ => return Err(choose_one_of(request)),
    }
    // Checked before GitHub, since the approval can't be taken back once
    // submitted; approve_pr checks again under the lock.
    let paused = get_run(answer_pool(state)?, request.run_id)
        .await?
        .is_some_and(|run| run.paused_at.is_some());
    if paused {
        return Err(AnswerError::Paused);
    }
    let mut tx = approve_pr(state, about_ticket(request)?, request.id, signature)
        .await
        .map_err(|e| AnswerError::Invalid(e.message()))?;
    let db = answer_pool(state)?;
    let answered = record_answer(&mut tx, request.id, text, choice, via).await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    tick_soon(state);
    if !answered {
        return Err(AnswerError::Closed);
    }
    Ok(Answered::Approved)
}

/// The user's answer to a request about an app-identity PR that can't be
/// approved or merged as it is.
pub(in crate::features::factory) async fn answer_app_pr(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    match (RequestPurpose::parse(&request.purpose), choice) {
        (_, Some(FAIL_OPTION)) => fail_app_run(state, request, text, via).await,
        (Some(RequestPurpose::AppPrUnpublished), Some(REVIEW_AGAIN_OPTION)) => {
            review_shipping_pr_again(state, request, text, via).await
        }
        (
            Some(
                RequestPurpose::AppChecksFailed
                | RequestPurpose::AppHeadMoved
                | RequestPurpose::AppMergeRefused
                | RequestPurpose::AppMergeBlocked,
            ),
            Some(FIX_AGAIN_OPTION),
        ) => fix_app_pr(state, request, text, via).await,
        _ => Err(choose_one_of(request)),
    }
}

/// Sends an approved PR the engine couldn't merge back to the builder for a
/// round of fixes. The run is building again: its next done report
/// publishes another bot commit, which the PR reviewer reads, and the user
/// approves the result again.
async fn fix_app_pr(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = lock_and_get_ticket_run(&mut tx, about_ticket(request)?)
        .await?
        .ok_or(AnswerError::NotFound)?;
    let (Some(workspace), Some(pr_number)) = (run.ticket.workspace_id, run.ticket.pr_number) else {
        return Err(AnswerError::Invalid(
            "the build workspace is gone, so nothing can fix the PR; fail the run instead".into(),
        ));
    };
    if !record_answer(&mut tx, request.id, text, Some(FIX_AGAIN_OPTION), via).await? {
        return Err(AnswerError::Closed);
    }
    if !reopen_shipping(&mut tx, &run, Stage::Build).await? {
        return Err(AnswerError::Closed);
    }
    start_step(
        &mut tx,
        run.id,
        Some(run.ticket.id),
        StepKind::Build,
        workspace,
    )
    .await?;
    record_ticket_event(&mut *tx, &run, "pr_fix_again", None).await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    dismiss_approval(state, &run).await;
    let message = app_merge_fix_message(pr_number, text);
    let delivered = send_step_message(state, run.id, workspace, &message).await;
    tick_soon(state);
    Ok(Answered::Resumed { delivered })
}

/// Fails a shipping app-identity run from one of its requests, stops its
/// sessions and closes the bot's PR.
async fn fail_app_run(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = lock_and_get_ticket_run(&mut tx, about_ticket(request)?)
        .await?
        .ok_or(AnswerError::NotFound)?;
    if !record_answer(&mut tx, request.id, text, Some(FAIL_OPTION), via).await? {
        return Err(AnswerError::Closed);
    }
    let Some(cancelled) = end_shipping_in(
        &mut tx,
        run.ticket.id,
        ShipEnd::Failed,
        Some(FAILED_BY_USER),
    )
    .await?
    else {
        return Err(AnswerError::Closed);
    };
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    clear_request_bells(db, &cancelled).await;
    stop_sessions_of(state, &run).await;
    retire_bot_pr(state, &run, "The user failed this factory run in Yarvis.").await;
    tick_soon(state);
    Ok(Answered::Failed)
}

/// Dismisses the approval Yarvis submitted for the user, so a stale one
/// can't count for anything on GitHub. Best-effort, and through the user's
/// own token when the app can't: either may lack the right.
pub(in crate::features::factory) async fn dismiss_approval(state: &AppState, run: &FactoryRun) {
    let (Some(review), Some(number)) = (run.ticket.approval_review_id, run.ticket.pr_number) else {
        return;
    };
    let (owner, repo, number) = (
        &run.ticket.repo_owner,
        &run.ticket.repo_name,
        i64::from(number),
    );
    let by_app = match engine_client(state, owner, repo).await {
        Ok(engine) => engine
            .dismiss_review(owner, repo, number, review, DISMISSED_NOTE)
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    let Err(app_error) = by_app else {
        return;
    };
    let by_user = match github_client(state).await {
        Ok(Some(user)) => user
            .dismiss_review(owner, repo, number, review, DISMISSED_NOTE)
            .await
            .map_err(|e| e.to_string()),
        Ok(None) => Err("no saved GitHub token".into()),
        Err(e) => Err(e),
    };
    if let Err(user_error) = by_user {
        tracing::warn!(
            "[factory] couldn't dismiss the approval on PR #{number}: {app_error}; {user_error}"
        );
    }
}

/// Claims the PR's one `pr_retired` event, so the user's Fail and the
/// tick ([`retire_failed_app_prs`]) never both close its PR. False when it
/// was already claimed. `detail` says why a PR was left open instead.
async fn claim_retire(db: &PgPool, run: &FactoryRun, detail: Option<&str>) -> sqlx::Result<bool> {
    let claimed: Option<i32> = sqlx::query_scalar(
        "INSERT INTO factory_events (run_id, ticket_id, kind, detail)
         VALUES ($1, $2, 'pr_retired', $3)
         ON CONFLICT (ticket_id) WHERE kind = 'pr_retired' DO NOTHING
         RETURNING 1",
    )
    .bind(run.id)
    .bind(run.ticket.id)
    .bind(detail)
    .fetch_optional(db)
    .await?;
    Ok(claimed.is_some())
}

/// After an app-identity run ended without merging: dismisses its approval
/// and closes the bot's PR with `why` as a comment, once per run.
/// Best-effort; a PR left open is still never merged by the factory.
pub(in crate::features::factory) async fn retire_bot_pr(
    state: &AppState,
    run: &FactoryRun,
    why: &str,
) {
    if run.ticket.github_identity() != GithubIdentity::App {
        return;
    }
    let (Some(number), Ok(db)) = (run.ticket.pr_number, state.db.pool()) else {
        return;
    };
    match claim_retire(db, run, None).await {
        Ok(true) => {}
        Ok(false) => return,
        Err(e) => {
            tracing::warn!("[factory] couldn't record retiring PR #{number}: {e}");
            return;
        }
    }
    dismiss_approval(state, run).await;
    let (owner, repo) = (&run.ticket.repo_owner, &run.ticket.repo_name);
    let closed = match engine_client(state, owner, repo).await {
        Ok(engine) => engine
            .close_pull_request(owner, repo, i64::from(number), why)
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e),
    };
    if let Err(e) = closed {
        tracing::warn!("[factory] couldn't close the bot's PR #{number}: {e}");
    }
}

/// What a PR the factory closed after its run failed says.
const RUN_FAILED_NOTE: &str = "This factory run failed in Yarvis, so the factory closed its PR.";

/// Why the tick left a failed run's PR open.
const SOMEONE_ELSES_COMMITS: &str = "left open: the PR has commits the app didn't make";

/// Every tick: closes the bot's PR of an app-identity run that failed on
/// the engine's side (a time limit, a workspace archived, a review that
/// couldn't run), the way Fail the run does. Only runs that failed in the
/// last day, so an old PR isn't closed long after. A PR someone else pushed
/// to is left open, since closing it would drop their work from view.
pub async fn retire_failed_app_prs(state: &AppState, db: &PgPool) -> Result<(), String> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT t.id FROM factory_tickets t
         WHERE t.status = 'failed' AND t.github_identity = 'app' AND t.pr_number IS NOT NULL
           AND t.status_changed_at > now() - interval '1 day'
           AND NOT EXISTS (
               SELECT 1 FROM factory_events e WHERE e.ticket_id = t.id AND e.kind = 'pr_retired')",
    )
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    for id in ids {
        let Some(run) = get_ticket_run(db, id).await.map_err(|e| e.to_string())? else {
            continue;
        };
        match only_bot_commits(state, &run).await {
            Ok(true) => retire_bot_pr(state, &run, RUN_FAILED_NOTE).await,
            Ok(false) => {
                claim_retire(db, &run, Some(SOMEONE_ELSES_COMMITS))
                    .await
                    .map_err(|e| e.to_string())?;
            }
            Err(e) => tracing::warn!("[factory] couldn't read ticket {id}'s PR commits: {e}"),
        }
    }
    Ok(())
}

/// Whether every commit on the run's PR was authored by the app's bot.
async fn only_bot_commits(state: &AppState, run: &FactoryRun) -> Result<bool, String> {
    let (owner, repo) = (&run.ticket.repo_owner, &run.ticket.repo_name);
    let Some(number) = run.ticket.pr_number.map(i64::from) else {
        return Ok(true);
    };
    let bot = super::app_bot_login(state, owner, repo).await?;
    let engine = engine_client(state, owner, repo).await?;
    let authors = engine
        .pull_request_commit_authors(owner, repo, number)
        .await
        .map_err(|e| e.to_string())?;
    Ok(authors.iter().all(|a| a.as_deref() == Some(bot.as_str())))
}

/// What the tick found on an app-identity PR.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::features::factory) enum Next {
    /// Merged or closed on GitHub.
    End(PrEnded),
    /// The PR targets another branch than the one its review read.
    BaseChanged {
        head: String,
        base: String,
    },
    /// No recorded approval yet: the request stays open.
    AwaitApproval,
    /// No recorded approval, and the PR's head isn't the commit the factory
    /// published, so there is nothing the user could approve.
    Unpublished,
    /// The recorded approval no longer holds: the user approves again.
    Lapsed(&'static str),
    /// The PR's head moved past the commit the user approved.
    HeadMoved,
    /// Out of draft first; nothing merges in the tick that does it.
    MarkReady,
    /// A check on the approved commit is still running or expected.
    WaitForChecks,
    /// No check on the approved commit finished successfully. Never merged
    /// on: a PR whose CI didn't run would merge untested.
    NoChecks,
    ChecksFailed,
    /// GitHub's merge state isn't `CLEAN`: a required check or rule hasn't
    /// passed, or the branch needs updating.
    NotClean(String),
    /// Everything allows the merge, but the PR left draft less than
    /// [`READY_SETTLE_MINUTES`] ago: CI that starts on ready-for-review may
    /// not have registered yet.
    Settling,
    Merge,
}

/// Whether the recorded approval still allows a merge, and if so whether CI
/// and the repo's rules do. `review` is GitHub's current state of the
/// recorded review.
fn judge(
    run: &FactoryRun,
    pr: &FactoryPrState,
    review: Option<&PrReviewState>,
    now: DateTime<Utc>,
) -> Next {
    if pr.merged || pr.state == "MERGED" {
        return Next::End(PrEnded::Merged);
    }
    if pr.state != "OPEN" {
        return Next::End(PrEnded::Closed);
    }
    if pr.base_ref.is_none() || pr.base_ref != run.ticket.shipped_base_ref {
        return Next::BaseChanged {
            head: pr.head_sha.clone().unwrap_or_default(),
            base: pr.base_ref.clone().unwrap_or_default(),
        };
    }
    let Some(approved) = run.ticket.approval_sha.as_deref() else {
        if awaits_approval(run) && pr.head_sha == run.ticket.published_head_sha {
            return Next::AwaitApproval;
        }
        return Next::Unpublished;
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
    if pr.head_sha.as_deref() != Some(approved) {
        return Next::HeadMoved;
    }
    if run.ticket.published_head_sha.as_deref() != Some(approved) {
        return Next::Lapsed("the approved commit isn't the one the factory published");
    }
    let Some(ready_at) = run
        .ticket
        .pr_ready_at
        .as_ref()
        .map(|t| t.0)
        .filter(|_| !pr.is_draft)
    else {
        return Next::MarkReady;
    };
    judge_merge(pr, approved, ready_at, now)
}

/// Whether CI and the repo's rules allow merging `sha`, on a PR that left
/// draft at `ready_at`.
pub(in crate::features::factory) fn judge_merge(
    pr: &FactoryPrState,
    sha: &str,
    ready_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Next {
    // Checks on the commit count whenever they ran: CI often ran on the
    // draft, and doesn't run again when the PR leaves draft.
    let checks: &[CheckOutcome] = if pr.checks_sha.as_deref() == Some(sha) {
        &pr.checks
    } else {
        &[]
    };
    if checks.contains(&CheckOutcome::Failure) {
        return Next::ChecksFailed;
    }
    if checks.contains(&CheckOutcome::Pending) {
        return Next::WaitForChecks;
    }
    if !checks.contains(&CheckOutcome::Success) {
        return Next::NoChecks;
    }
    match pr.merge_state_status.as_deref() {
        Some("CLEAN") if now < ready_at + Duration::minutes(READY_SETTLE_MINUTES) => Next::Settling,
        Some("CLEAN") => Next::Merge,
        other => Next::NotClean(other.unwrap_or("UNKNOWN").to_string()),
    }
}

/// How an app-identity PR left the open state on GitHub.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::features::factory) enum PrEnded {
    Merged,
    Closed,
}

/// The requests the engine files about an app-identity PR.
const APP_PR_PURPOSES: &[RequestPurpose] = &[
    RequestPurpose::ApprovePr,
    RequestPurpose::AppChecksFailed,
    RequestPurpose::AppHeadMoved,
    RequestPurpose::AppMergeRefused,
    RequestPurpose::AppMergeBlocked,
    RequestPurpose::AppPrUnpublished,
];

/// Cancels the ticket's open requests with one of `purposes`, under its run's
/// lock. The ids cancelled, whose bells the caller clears.
async fn cancel_app_requests(
    db: &PgPool,
    ticket_id: Uuid,
    purposes: &[RequestPurpose],
) -> Result<Vec<Uuid>, String> {
    let purposes: Vec<&str> = purposes.iter().map(|p| p.as_str()).collect();
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    lock_ticket(&mut tx, ticket_id)
        .await
        .map_err(|e| e.to_string())?;
    let cancelled: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE factory_requests SET status = 'cancelled'
         WHERE ticket_id = $1 AND status = 'open' AND purpose = ANY($2) RETURNING id",
    )
    .bind(ticket_id)
    .bind(&purposes)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(cancelled)
}

/// Settles a run whose PR merged or closed on GitHub, the way a shipping
/// run's is settled: a merge ends it as `merged`, a close asks the user
/// (accept it, or queue the ticket again). Either way the approval request
/// and the merge bell go, since there is nothing left to approve or merge,
/// and a close dismisses the approval Yarvis submitted.
async fn settle_ended_pr(
    state: &AppState,
    db: &PgPool,
    run: &FactoryRun,
    how: PrEnded,
) -> Result<(), String> {
    match how {
        PrEnded::Merged => {
            let mut tx = db.begin().await.map_err(|e| e.to_string())?;
            lock_run(&mut tx, run.id).await.map_err(|e| e.to_string())?;
            let cancelled = end_shipping_in(&mut tx, run.ticket.id, ShipEnd::Merged, None)
                .await
                .map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())?;
            clear_request_bells(db, &cancelled.unwrap_or_default()).await;
        }
        PrEnded::Closed => {
            // The question about the close is filed only once no other
            // request is open.
            let cancelled = cancel_app_requests(db, run.ticket.id, APP_PR_PURPOSES).await?;
            clear_request_bells(db, &cancelled).await;
            dismiss_approval(state, run).await;
            ask_about_closed_pr(state, run).await?;
        }
    }
    Ok(())
}

/// Whether the approval and the PR leaving draft were both more than
/// `minutes` ago.
async fn waited_past(db: &PgPool, ticket_id: Uuid, minutes: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT COALESCE(GREATEST(approved_at, pr_ready_at) < now() - make_interval(mins => $2),
                         false)
         FROM factory_tickets WHERE id = $1",
    )
    .bind(ticket_id)
    .bind(minutes as i32)
    .fetch_one(db)
    .await
}

/// Points the open approval request at an approval made outside Yarvis,
/// once, and rings its bell again.
async fn note_outside_approval(state: &AppState, engine: &GithubClient, run: &FactoryRun) {
    let (Ok(db), Some(number), Some(published)) = (
        state.db.pool(),
        run.ticket.pr_number,
        run.ticket.published_head_sha.as_deref(),
    ) else {
        return;
    };
    let reviews = match engine
        .pull_request_reviews(
            &run.ticket.repo_owner,
            &run.ticket.repo_name,
            i64::from(number),
        )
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
         WHERE ticket_id = $1 AND status = 'open' AND purpose = 'approve_pr'
           AND position($2 in COALESCE(body, '')) = 0
         RETURNING id",
    )
    .bind(run.ticket.id)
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
    let Some(number) = run.ticket.pr_number.map(i64::from) else {
        return Ok(());
    };
    let (owner, repo) = (&run.ticket.repo_owner, &run.ticket.repo_name);
    let engine = engine_client(state, owner, repo).await?;
    let pr = engine
        .factory_pr_state(owner, repo, number)
        .await
        .map_err(|e| e.to_string())?;
    let review = match run.ticket.approval_review_id {
        Some(id) if !pr.merged && pr.state == "OPEN" => engine
            .pull_request_review(owner, repo, number, id)
            .await
            .map_err(|e| e.to_string())?,
        _ => None,
    };
    let next = judge(run, &pr, review.as_ref(), Utc::now());
    match next {
        Next::End(how) => settle_ended_pr(state, db, run, how).await,
        Next::BaseChanged { head, base } => ask_about_changed_pr(state, run, head, base).await,
        Next::AwaitApproval => {
            request_approval(db, run, None).await;
            note_outside_approval(state, &engine, run).await;
            Ok(())
        }
        Next::Unpublished => {
            // An approval request filed for the published commit no longer
            // applies to what the PR holds.
            let cancelled =
                cancel_app_requests(db, run.ticket.id, &[RequestPurpose::ApprovePr]).await?;
            clear_request_bells(db, &cancelled).await;
            ask_about_unpublished(db, run).await;
            Ok(())
        }
        Next::Lapsed(why) => {
            if clear_approval(db, run).await? {
                let _ = record_ticket_event(db, run, "approval_lapsed", Some(why)).await;
                dismiss_approval(state, run).await;
                let mut fresh = run.clone();
                fresh.ticket.approval_review_id = None;
                fresh.ticket.approval_sha = None;
                let note = format!("Approve again: {why}.");
                request_approval(db, &fresh, Some(&note)).await;
            }
            Ok(())
        }
        Next::HeadMoved => {
            if clear_approval(db, run).await? {
                let _ = record_ticket_event(db, run, "approval_lapsed", Some("head moved")).await;
                dismiss_approval(state, run).await;
                ask_about_blocked_merge(db, run, MergeBlock::HeadMoved).await;
            }
            Ok(())
        }
        Next::MarkReady => mark_ready_now(db, run, &engine, number, pr.is_draft).await,
        Next::Settling => Ok(()),
        Next::WaitForChecks | Next::NoChecks | Next::NotClean(_) => {
            let grace = if next == Next::WaitForChecks {
                PENDING_GRACE_MINUTES
            } else {
                NO_CHECKS_GRACE_MINUTES
            };
            if waited_past(db, run.ticket.id, grace)
                .await
                .map_err(|e| e.to_string())?
            {
                let why = stuck_reason(number, &next);
                ask_about_blocked_merge(db, run, MergeBlock::Stuck(why)).await;
            }
            Ok(())
        }
        Next::ChecksFailed => {
            ask_about_blocked_merge(db, run, MergeBlock::ChecksFailed).await;
            Ok(())
        }
        Next::Merge => {
            // Any passing check counts toward the merge, so without required
            // checks a check the PR itself adds could stand in for CI.
            let base = run.ticket.shipped_base_ref.as_deref().unwrap_or_default();
            let required = engine
                .branch_requires_status_checks(owner, repo, base)
                .await
                .map_err(|e| e.to_string())?;
            if required {
                return merge_now(state, db, run, &engine, number).await;
            }
            let why = format!(
                "This repo's {base} has no required status checks, so the factory can't tell \
                 real CI from any passing check. Add required checks, or merge it yourself"
            );
            ask_about_blocked_merge(db, run, MergeBlock::Stuck(why)).await;
            Ok(())
        }
    }
}

/// Clears the run's recorded approval, if it is still the one `run` holds.
/// True when this call cleared it.
async fn clear_approval(db: &PgPool, run: &FactoryRun) -> Result<bool, String> {
    let cleared = sqlx::query(
        "UPDATE factory_tickets SET approval_review_id = NULL, approval_sha = NULL,
                approved_at = NULL, updated_at = now()
         WHERE id = $1 AND approval_review_id IS NOT DISTINCT FROM $2",
    )
    .bind(run.ticket.id)
    .bind(run.ticket.approval_review_id)
    .execute(db)
    .await
    .map_err(|e| e.to_string())?
    .rows_affected();
    Ok(cleared == 1)
}

/// Takes a PR out of draft and starts the settle time the merge
/// waits, so CI that starts on ready-for-review registers first. Holds the
/// run's lock across the call, as [`merge_now`] does.
pub(in crate::features::factory) async fn mark_ready_now(
    db: &PgPool,
    run: &FactoryRun,
    engine: &GithubClient,
    number: i64,
    is_draft: bool,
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
        || locked.ticket.approval_sha != run.ticket.approval_sha
    {
        return Ok(());
    }
    if is_draft {
        let ready = engine.mark_ready(&run.ticket.repo_owner, &run.ticket.repo_name, number);
        if let Err(e) = under_lock(ready).await {
            // It may have landed. Without an older time from before the PR
            // went back to draft, the next tick starts the settle time again.
            sqlx::query("UPDATE factory_tickets SET pr_ready_at = NULL WHERE id = $1")
                .bind(run.ticket.id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())?;
            return Err(e);
        }
    }
    sqlx::query("UPDATE factory_tickets SET pr_ready_at = now(), updated_at = now() WHERE id = $1")
        .bind(run.ticket.id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    record_ticket_event(&mut *tx, run, "marked_ready", None)
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())
}

/// Merges the approved head through the app, with a commit message the app
/// writes. The run's lock is held across the merge call, so a cancel, a pause
/// or an answer that lands meanwhile either wins before it (nothing merges) or
/// waits and finds the run merged.
async fn merge_now(
    state: &AppState,
    db: &PgPool,
    run: &FactoryRun,
    engine: &GithubClient,
    number: i64,
) -> Result<(), String> {
    let (owner, repo) = (&run.ticket.repo_owner, &run.ticket.repo_name);
    let subjects = engine
        .pull_request_commit_subjects(owner, repo, number)
        .await
        .map_err(|e| e.to_string())?;
    let (headline, body) = merge_message(run, number, &subjects);
    let held = HeldSecrets::read(state, run).await?;
    if let Some(finding) = scan("the merge message", headline.as_bytes(), &held)
        .or_else(|| scan("the merge message", body.as_bytes(), &held))
    {
        let why = format!(
            "The factory's merge message for PR #{number} holds {}",
            finding.message()
        );
        ask_about_blocked_merge(db, run, MergeBlock::Stuck(why)).await;
        return Ok(());
    }
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    let Some(locked) = lock_and_get_ticket_run(&mut tx, run.ticket.id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    if locked.ticket.status != "pr_open"
        || locked.paused_at.is_some()
        || locked.ticket.approval_sha != run.ticket.approval_sha
        || locked.ticket.shipped_base_ref != run.ticket.shipped_base_ref
    {
        return Ok(());
    }
    // A retarget since the tick read the PR would merge into a branch the
    // review never read. The next tick asks about it.
    let fresh = under_lock(engine.factory_pr_state(owner, repo, number)).await?;
    if fresh.base_ref.is_none() || fresh.base_ref != run.ticket.shipped_base_ref {
        return Ok(());
    }
    let approved = run.ticket.approval_sha.as_deref().unwrap_or_default();
    let merge = engine.merge_pull_request_with_message(
        owner,
        repo,
        number,
        MergeMethod::Squash,
        approved,
        &headline,
        &body,
    );
    // A merge that timed out may have landed: the next tick reads the PR.
    let merged = tokio::time::timeout(LOCKED_CALL_TIMEOUT, merge)
        .await
        .map_err(|_| "GitHub took too long to answer the merge".to_string())?;
    match merged {
        Ok(()) => {
            let cancelled = end_shipping_in(&mut tx, run.ticket.id, ShipEnd::Merged, None)
                .await
                .map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())?;
            clear_request_bells(db, &cancelled.unwrap_or_default()).await;
            Ok(())
        }
        Err(e) => {
            drop(tx);
            let _ = record_ticket_event(db, run, "merge_failed", Some(&e.to_string())).await;
            ask_about_blocked_merge(db, run, MergeBlock::Refused(e.to_string())).await;
            Ok(())
        }
    }
}

/// Every tick: checks each app-identity PR waiting to merge, and merges the
/// ones whose recorded approval and CI allow it. One run's failure doesn't
/// stop the rest, and a run another tick is moving on is skipped.
pub async fn follow_app_prs(state: &AppState, db: &PgPool) -> Result<(), String> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM factory_tickets WHERE status = 'pr_open' AND github_identity = 'app'",
    )
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    for id in ids {
        let until = match claim_ticket(db, id, "pr_open", FOLLOW_CLAIM_SECONDS).await {
            Ok(Some(until)) => until,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!("[factory] couldn't claim ticket {id}: {e}");
                continue;
            }
        };
        // Read after the claim, so the decision is on the run as it is now.
        let followed = match get_ticket_run(db, id).await {
            Ok(Some(run)) => follow(state, db, &run).await,
            Ok(None) => Ok(()),
            Err(e) => Err(e.to_string()),
        };
        release_ticket(db, id, until).await;
        if let Err(e) = followed {
            tracing::warn!("[factory] couldn't move app PR for ticket {id} on: {e}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, Utc};
    use yarvis_db::Timestamp;

    use super::*;

    fn pr(head: &str, checks: Vec<CheckOutcome>) -> FactoryPrState {
        FactoryPrState {
            state: "OPEN".into(),
            merged: false,
            is_draft: false,
            head_sha: Some(head.into()),
            base_ref: Some("main".into()),
            merge_state_status: Some("CLEAN".into()),
            checks_sha: Some(head.into()),
            checks,
            changes_requested: false,
            merge_queue: false,
            merge_methods: Vec::new(),
        }
    }

    fn passed(head: &str) -> FactoryPrState {
        pr(head, vec![CheckOutcome::Success])
    }

    fn review(state: &str, commit: &str) -> PrReviewState {
        PrReviewState {
            id: 9,
            state: state.into(),
            commit_id: Some(commit.into()),
            author_login: Some("user".into()),
        }
    }

    /// A run approved on `approved` (if any) and marked ready ten minutes
    /// ago, whose published head is `published`.
    fn run(approved: Option<&str>, published: &str) -> FactoryRun {
        let mut run = FactoryRun::for_tests();
        run.status = "pr_open".into();
        run.ticket.status = "pr_open".into();
        run.ticket.github_identity = Some("app".into());
        run.ticket.pr_number = Some(5);
        run.ticket.published_head_sha = Some(published.into());
        run.ticket.shipped_head_sha = Some(published.into());
        run.ticket.shipped_base_ref = Some("main".into());
        run.ticket.approval_review_id = approved.map(|_| 9);
        run.ticket.approval_sha = approved.map(str::to_string);
        run.ticket.pr_ready_at = Some(Timestamp(Utc::now() - Duration::minutes(10)));
        run
    }

    fn judged(run: &FactoryRun, pr: &FactoryPrState, review: Option<&PrReviewState>) -> Next {
        judge(run, pr, review, Utc::now())
    }

    #[test]
    fn only_the_recorded_approval_on_the_published_head_merges() {
        let ok = run(Some("p1"), "p1");
        let approved = review("APPROVED", "p1");
        assert_eq!(judged(&ok, &passed("p1"), Some(&approved)), Next::Merge);
        assert_eq!(
            judged(&run(None, "p1"), &passed("p1"), None),
            Next::AwaitApproval
        );
        assert!(matches!(
            judged(&ok, &passed("p1"), Some(&review("DISMISSED", "p1"))),
            Next::Lapsed(_)
        ));
        assert_eq!(judged(&ok, &passed("p2"), Some(&approved)), Next::HeadMoved);
        assert!(matches!(judged(&ok, &passed("p1"), None), Next::Lapsed(_)));
        assert!(matches!(
            judged(&run(Some("p1"), "p2"), &passed("p1"), Some(&approved)),
            Next::Lapsed(_)
        ));
    }

    #[test]
    fn a_head_that_moved_before_approval_has_nothing_to_approve() {
        assert_eq!(
            judged(&run(None, "p1"), &passed("p2"), None),
            Next::Unpublished
        );
        let mut reviewed_elsewhere = run(None, "p1");
        reviewed_elsewhere.ticket.shipped_head_sha = Some("p2".into());
        assert_eq!(
            judged(&reviewed_elsewhere, &passed("p1"), None),
            Next::Unpublished
        );
    }

    #[test]
    fn a_draft_or_a_pr_never_marked_ready_is_marked_ready_before_anything_merges() {
        let approved = review("APPROVED", "p1");
        let mut unmarked = run(Some("p1"), "p1");
        unmarked.ticket.pr_ready_at = None;
        assert_eq!(
            judged(&unmarked, &passed("p1"), Some(&approved)),
            Next::MarkReady
        );
        let draft = FactoryPrState {
            is_draft: true,
            ..passed("p1")
        };
        assert_eq!(
            judged(&run(Some("p1"), "p1"), &draft, Some(&approved)),
            Next::MarkReady
        );
    }

    #[test]
    fn nothing_merges_until_the_settle_time_after_ready_passes() {
        let approved = review("APPROVED", "p1");
        let mut just_ready = run(Some("p1"), "p1");
        let ready = Utc::now();
        just_ready.ticket.pr_ready_at = Some(Timestamp(ready));
        assert_eq!(
            judge(&just_ready, &passed("p1"), Some(&approved), ready),
            Next::Settling
        );
        let later = ready + Duration::minutes(READY_SETTLE_MINUTES) + Duration::seconds(1);
        assert_eq!(
            judge(&just_ready, &passed("p1"), Some(&approved), later),
            Next::Merge
        );
    }

    #[test]
    fn only_a_check_that_passed_on_the_approved_commit_counts() {
        let ok = run(Some("p1"), "p1");
        let approved = review("APPROVED", "p1");
        let not_run = pr("p1", vec![CheckOutcome::Skipped, CheckOutcome::Skipped]);
        assert_eq!(judged(&ok, &not_run, Some(&approved)), Next::NoChecks);
        assert_eq!(
            judged(&ok, &pr("p1", vec![]), Some(&approved)),
            Next::NoChecks
        );
        let elsewhere = FactoryPrState {
            checks_sha: Some("p0".into()),
            ..passed("p1")
        };
        assert_eq!(judged(&ok, &elsewhere, Some(&approved)), Next::NoChecks);
        let with_a_skip = pr("p1", vec![CheckOutcome::Success, CheckOutcome::Skipped]);
        assert_eq!(judged(&ok, &with_a_skip, Some(&approved)), Next::Merge);
    }

    #[test]
    fn ci_decides_when_an_approved_pr_merges() {
        let ok = run(Some("p1"), "p1");
        let approved = review("APPROVED", "p1");
        let running = pr("p1", vec![CheckOutcome::Success, CheckOutcome::Pending]);
        assert_eq!(judged(&ok, &running, Some(&approved)), Next::WaitForChecks);
        let failed = pr("p1", vec![CheckOutcome::Success, CheckOutcome::Failure]);
        assert_eq!(judged(&ok, &failed, Some(&approved)), Next::ChecksFailed);
    }

    #[test]
    fn a_merge_state_github_doesnt_call_clean_waits() {
        let ok = run(Some("p1"), "p1");
        let blocked = FactoryPrState {
            merge_state_status: Some("BLOCKED".into()),
            ..passed("p1")
        };
        assert_eq!(
            judged(&ok, &blocked, Some(&review("APPROVED", "p1"))),
            Next::NotClean("BLOCKED".into())
        );
    }

    #[test]
    fn a_pr_retargeted_after_its_review_asks_before_anything_else() {
        let retargeted = FactoryPrState {
            base_ref: Some("release".into()),
            ..passed("p1")
        };
        assert_eq!(
            judged(
                &run(Some("p1"), "p1"),
                &retargeted,
                Some(&review("APPROVED", "p1"))
            ),
            Next::BaseChanged {
                head: "p1".into(),
                base: "release".into()
            }
        );
    }

    #[test]
    fn a_pr_merged_or_closed_on_github_ends_the_run() {
        let ok = run(None, "p1");
        let merged = FactoryPrState {
            merged: true,
            state: "MERGED".into(),
            ..passed("p1")
        };
        assert_eq!(judged(&ok, &merged, None), Next::End(PrEnded::Merged));
        let closed = FactoryPrState {
            state: "CLOSED".into(),
            ..passed("p1")
        };
        assert_eq!(judged(&ok, &closed, None), Next::End(PrEnded::Closed));
    }

    #[test]
    fn a_branch_behind_its_base_is_told_how_to_get_unstuck() {
        let why = stuck_reason(5, &Next::NotClean("BEHIND".into()));
        assert!(why.contains("update the branch on GitHub"), "{why}");
        assert!(why.contains("Fix again"), "{why}");
    }
}
