//! Shipping: once its PR passed review, a run is `pr_open` and its PR rides a
//! ship stream, the same work stream a user's "ship this PR" starts. The run
//! isn't a work stream itself; the stream is its view on the Work page, and
//! the run follows it.
//!
//! The factory opens the stream itself (the chat tool's "only the user starts
//! a ship stream" rule is about models), or takes over an open one already
//! shipping the PR. Its links are `factory`-sourced, so heads-down doesn't
//! count the PR as work the user handed it, and asks before acting on it.
//! The PR stays a draft: the stream waits at its reviewer stage until the
//! user marks it ready, and the user merges it, unless the run's line merges its
//! own PRs ([`auto_merge`](super::auto_merge)). Only a stream the factory
//! opened is dropped when the run ends early; one it took over is left to
//! the user.
//!
//! In a run with several tickets each one ships its own PR this way, so
//! "run" below is one ticket and its run. A run the user paused is left as it
//! is until they resume it.
//!
//! Each tick, [`follow_shipping_runs`] reads every shipping run's PR from the
//! workspace PR poller's cache and its stream:
//!
//! | Seen                                    | Then                                  |
//! |-----------------------------------------|---------------------------------------|
//! | the PR merged                           | the run is `merged`                   |
//! | the PR closed unmerged                  | the user is asked (`pr_closed`)       |
//! | no stream yet                           | the hand-off opens one                |
//! | the stream dropped, deleted or done     | the user is asked (`stream_dropped`)  |
//! | the stream's stage unmoved too long     | the user is asked (`ship_stalled`)    |
//!
//! A stream marked done while the PR isn't merged counts as dropped: only
//! the PR merging ends a run as `merged`. A run waiting on one of those
//! requests isn't asked anything else until it is answered.

use chrono::Utc;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;
use yarvis_forge::types::pr::PrRef;

use super::app_identity::GithubIdentity;
use super::app_identity::approve::{ask_about_unpublished, request_approval};
use super::auto_merge;
use super::engine::tick_soon;
use super::feeder::requeue_fed;
use super::pr_review::snapshot::{checked_branch, forge_head};
use super::queue::{
    QueueError, QueueTicket, lock_for_retry, queue_ticket, requeue_description, retry_ticket_in,
};
use super::refine::stop_sessions_of;
use super::report::ticket;
use super::requests::{
    ACCEPT_CLOSE_OPTION, AnswerError, AnswerVia, Answered, BodySource, FAIL_OPTION, FAILED_BY_USER,
    FactoryRequest, KEEP_WAITING_OPTION, LEAVE_PR_OPTION, NewRunRequest, QUEUE_AGAIN_OPTION,
    REVIEW_AGAIN_OPTION, RequestKind, RequestOption, RequestPurpose, SHIP_AS_IS_OPTION,
    STOP_RUN_OPTION, answer_pool, choose_one_of, insert_run_request, lock_run_of, record_answer,
    ring_for,
};
use super::steps::{StepKind, start_step};
use super::store::{
    FactoryRun, SOURCE_DESCRIPTION, ShipEnd, Stage, clear_request_bells, end_shipping_in,
    lock_and_get_ticket_run, record_ticket_event, reopen_shipping, shipping_runs,
};
use crate::AppState;
use crate::error::ApiError;
use crate::features::attention::nav_target::pr_nav_target;
use crate::features::attention::raise::{
    RaisableKind, RaiseAttention, raise_attention, resolve_raised_attention,
};
use crate::features::attention::service::{AttentionCategory, AttentionSource};
use crate::features::work_streams::service::{
    CreateStreamInput, LinkToStreamInput, UpdateOptions, UpdateStreamInput,
    create_stream_with_links, find_streams_linked_to, update_stream,
};
use crate::features::work_streams::ship::{ShipPr, initial_ship, ship_next_action};
use crate::features::work_streams::types::{
    PrProvider, ShipStage, WorkStreamLinkRef, WorkStreamLinkSource, WorkStreamStatus,
};

/// How long a ship stream's stage may stay put, with the PR open, before the
/// user is asked. A stage that hasn't moved in two days is stuck on CI, a
/// reviewer or the user, and a factory run shouldn't sit on it unseen.
pub const SHIP_STALL_LIMIT: chrono::Duration = chrono::Duration::hours(48);

fn pr_url(run: &FactoryRun, number: i32) -> String {
    run.ticket.pr_url.clone().unwrap_or_else(|| {
        format!(
            "https://github.com/{}/{}/pull/{number}",
            run.ticket.repo_owner, run.ticket.repo_name
        )
    })
}

fn pr_link(run: &FactoryRun, number: i32) -> WorkStreamLinkRef {
    WorkStreamLinkRef::Pr {
        provider: PrProvider::Github,
        url: pr_url(run, number),
    }
}

/// Opens the ship stream for a shipping run's PR, or takes over an open one
/// already shipping it, records it on the ticket, and tells the user the PR is
/// ready. Does nothing when the run isn't shipping or already has a stream.
/// An app-identity run gets no stream: its PR waits for the user's approval
/// instead. Holds the run lock throughout, so two callers can't both open a
/// stream. A paused run is left for the tick after it resumes.
pub async fn hand_off(state: &AppState, ticket_id: Uuid) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    let Some(run) = lock_and_get_ticket_run(&mut tx, ticket_id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    if run.ticket.status != "pr_open"
        || run.paused_at.is_some()
        || run.ticket.work_stream_id.is_some()
        || run.ticket.ship_stage.is_some()
    {
        return Ok(());
    }
    if run.ticket.github_identity() == GithubIdentity::App {
        // No stream: the engine merges the bot's PR once the user approves
        // it, and asks for that approval here, unless the review passed a
        // head the engine didn't publish. The lock is released first, since
        // filing a request takes it again.
        drop(tx);
        if run.ticket.shipped_head_sha.is_some()
            && run.ticket.shipped_head_sha == run.ticket.published_head_sha
        {
            request_approval(db, &run, None).await;
        } else {
            ask_about_unpublished(db, &run).await;
        }
        return Ok(());
    }
    let number = run.ticket.pr_number.ok_or("the run has no PR")?;
    let merges_itself = auto_merge::applies(state, db, &run)
        .await
        .map_err(|e| e.to_string())?;
    let link = pr_link(&run, number);
    let existing = find_streams_linked_to(db, &link)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|s| s.ship.is_some() && s.status.is_open());
    let (stream_id, stage, owned) = match existing {
        Some(stream) => {
            let stage = stream.ship.as_ref().map_or(ShipStage::Ci, |s| s.stage);
            let owned = factory_opened(db, stream.id)
                .await
                .map_err(|e| e.to_string())?;
            (stream.id, stage, owned)
        }
        None => {
            let repo = format!("{}/{}", run.ticket.repo_owner, run.ticket.repo_name);
            // The app's words only: the ticket's title was written by whoever
            // filed it, and a ship stream's text is read by unattended passes.
            let title = format!("Ship {repo}#{number}");
            let summary = format!(
                "The factory built {} and its PR passed review. {}",
                ticket(&run),
                if merges_itself {
                    "Yarvis marks it ready and merges it once CI passes."
                } else {
                    "It stays a draft until you mark it ready, and you merge it."
                }
            );
            let mut links = vec![LinkToStreamInput {
                created_by: WorkStreamLinkSource::Factory,
                ..LinkToStreamInput::new(link)
            }];
            if let Some(workspace) = run.ticket.workspace_id {
                links.push(LinkToStreamInput {
                    created_by: WorkStreamLinkSource::Factory,
                    ..LinkToStreamInput::new(WorkStreamLinkRef::Workspace {
                        workspace_id: workspace.to_string(),
                    })
                });
            }
            let stream = create_stream_with_links(
                db,
                CreateStreamInput {
                    summary: Some(summary),
                    category: Some(AttentionCategory::Build),
                    next_action: Some(ship_next_action(ShipStage::Ci).to_string()),
                    ship: Some(initial_ship(ShipPr {
                        repo,
                        number: i64::from(number),
                        url: pr_url(&run, number),
                    })),
                    ..CreateStreamInput::new(title)
                },
                links,
            )
            .await
            .map_err(|e| e.to_string())?;
            (stream.stream.id, ShipStage::Ci, true)
        }
    };
    sqlx::query(
        "UPDATE factory_tickets
         SET work_stream_id = $2, work_stream_owned = $3, ship_stage = $4,
             ship_stage_changed_at = now(), updated_at = now()
         WHERE id = $1",
    )
    .bind(run.ticket.id)
    .bind(stream_id)
    .bind(owned)
    .bind(stage.as_str())
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    record_ticket_event(&mut *tx, &run, "shipping", Some(&stream_id.to_string()))
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    if merges_itself {
        return Ok(());
    }
    let body = format!(
        "The factory built {} ({}). The PR is a draft waiting for your review.",
        ticket(&run),
        run.build_title()
    );
    if let Err(e) = tell_user_pr_is_ready(db, &run, &body).await {
        tracing::warn!("[factory] couldn't raise the PR-ready bell: {e}");
    }
    Ok(())
}

/// Whether only the factory linked anything to the stream. A hand-off whose
/// commit failed leaves such a stream behind, and the next try takes it over
/// as its own; a stream the user or heads-down linked to is theirs.
async fn factory_opened(db: &PgPool, stream_id: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM work_stream_links WHERE stream_id = $1)
            AND NOT EXISTS (SELECT 1 FROM work_stream_links
                            WHERE stream_id = $1 AND created_by <> 'factory')",
    )
    .bind(stream_id)
    .fetch_one(db)
    .await
}

fn pr_bell(run: &FactoryRun) -> String {
    format!("factory-pr:{}", run.build_key())
}

/// Rings when the PR needs the user to take it on. Keyed by build, so ringing
/// again for the same one (a hand-off retried after a crash) is harmless.
pub(super) async fn tell_user_pr_is_ready(
    db: &PgPool,
    run: &FactoryRun,
    body: &str,
) -> sqlx::Result<()> {
    let number = run.ticket.pr_number.unwrap_or_default();
    let title = format!(
        "Factory PR ready: {}/{}#{number}",
        run.ticket.repo_owner, run.ticket.repo_name
    );
    raise_attention(
        db,
        RaiseAttention {
            body: Some(body.to_string()),
            nav_target: Some(pr_nav_target(&PrRef::Github {
                owner: run.ticket.repo_owner.clone(),
                repo: run.ticket.repo_name.clone(),
                number: i64::from(number),
            })),
            dedupe_key: Some(pr_bell(run)),
            ..RaiseAttention::new(AttentionCategory::Review, RaisableKind::Action, title)
        },
    )
    .await?;
    Ok(())
}

/// What the tick reads about a shipping run besides the run itself.
#[derive(sqlx::FromRow)]
struct Followed {
    ticket_id: Uuid,
    /// The PR's state as the workspace PR poller last stored it.
    pr_state: Option<String>,
    /// The PR's head as the poller last stored it.
    pr_head_sha: Option<String>,
    /// `None` when the run has no stream or it was deleted.
    stream_status: Option<WorkStreamStatus>,
    stream_stage: Option<String>,
    /// The ticket already has a request open.
    waiting: bool,
    /// What the open request is for, when there is one.
    open_purpose: Option<String>,
}

/// Follows every shipping run's PR and stream: one query for the runs, one
/// for what their PRs and streams say.
pub(super) async fn follow_shipping_runs(state: &AppState, db: &PgPool) -> sqlx::Result<()> {
    let runs = shipping_runs(db).await?;
    if runs.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = runs.iter().map(|r| r.ticket.id).collect();
    let followed: Vec<Followed> = sqlx::query_as(
        "SELECT t.id AS ticket_id,
                (SELECT p.pr_state FROM workspace_repo_pr p
                 JOIN workspace_repos wr ON wr.id = p.workspace_repo_id
                 WHERE wr.workspace_id = t.workspace_id AND wr.repo_id = t.repo_id
                   AND p.pr_number = t.pr_number
                 LIMIT 1) AS pr_state,
                (SELECT p.head_sha FROM workspace_repo_pr p
                 JOIN workspace_repos wr ON wr.id = p.workspace_repo_id
                 WHERE wr.workspace_id = t.workspace_id AND wr.repo_id = t.repo_id
                   AND p.pr_number = t.pr_number
                 LIMIT 1) AS pr_head_sha,
                s.status AS stream_status,
                s.ship->>'stage' AS stream_stage,
                EXISTS (SELECT 1 FROM factory_requests q
                        WHERE q.ticket_id = t.id AND q.status = 'open') AS waiting,
                (SELECT q.purpose FROM factory_requests q
                 WHERE q.ticket_id = t.id AND q.status = 'open' LIMIT 1) AS open_purpose
         FROM factory_tickets t
         LEFT JOIN work_streams s ON s.id = t.work_stream_id
         WHERE t.id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(db)
    .await?;
    for run in runs {
        let Some(facts) = followed.iter().find(|f| f.ticket_id == run.ticket.id) else {
            continue;
        };
        if let Err(e) = follow(state, &run, facts).await {
            tracing::warn!("[factory] couldn't follow shipping run {}: {e}", run.id);
        }
    }
    Ok(())
}

/// What a shipping run's PR and stream say, before anything changes.
#[derive(Debug, PartialEq, Eq)]
enum Seen {
    Merged,
    PrClosed,
    NeedsStream,
    StreamDropped,
    StageMoved(String),
    Stalled,
    HeadChanged,
    Nothing,
}

fn parse_stage(raw: &str) -> Option<ShipStage> {
    serde_json::from_value(serde_json::Value::String(raw.to_string())).ok()
}

/// Decides what a shipping run needs from its PR's state and its stream.
/// `stream` is `None` when the run has no stream or it was deleted.
fn judge(
    run: &FactoryRun,
    pr_state: Option<&str>,
    stream: Option<(WorkStreamStatus, Option<ShipStage>)>,
    now: chrono::DateTime<Utc>,
) -> Seen {
    match pr_state {
        Some("merged") => return Seen::Merged,
        Some("closed") => return Seen::PrClosed,
        _ => {}
    }
    let Some((status, stage)) = stream else {
        return if run.ticket.work_stream_id.is_none() && run.ticket.ship_stage.is_none() {
            Seen::NeedsStream
        } else {
            Seen::StreamDropped
        };
    };
    // A stream marked done with the PR not merged didn't ship it.
    if matches!(status, WorkStreamStatus::Done | WorkStreamStatus::Dropped) {
        return Seen::StreamDropped;
    }
    if let Some(stage) = stage
        && run.ticket.ship_stage.as_deref() != Some(stage.as_str())
    {
        return Seen::StageMoved(stage.as_str().to_string());
    }
    let since = run.ticket.ship_stage_changed_at.as_ref().map(|at| at.0);
    if since.is_none_or(|at| now - at > SHIP_STALL_LIMIT) {
        return Seen::Stalled;
    }
    Seen::Nothing
}

/// Whether the PR's head, as the poller last read it, moved past the one the
/// run ships. Pushes after the review weren't reviewed.
fn head_moved(run: &FactoryRun, facts: &Followed) -> bool {
    matches!(
        (facts.pr_head_sha.as_deref(), run.ticket.shipped_head_sha.as_deref()),
        (Some(now), Some(shipped)) if now != shipped
    )
}

async fn follow(state: &AppState, run: &FactoryRun, facts: &Followed) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let stream = facts
        .stream_status
        .map(|status| (status, facts.stream_stage.as_deref().and_then(parse_stage)));
    let seen = match judge(run, facts.pr_state.as_deref(), stream, Utc::now()) {
        Seen::Nothing | Seen::Stalled if head_moved(run, facts) => Seen::HeadChanged,
        seen => seen,
    };
    let ask_about = match seen {
        Seen::Nothing if !facts.waiting => return recheck(state, run, None).await,
        Seen::Nothing if facts.open_purpose.as_deref() == Some(STALLED) => {
            return while_waiting(state, run, facts).await;
        }
        Seen::Nothing => return Ok(()),
        Seen::NeedsStream => return hand_off(state, run.ticket.id).await,
        Seen::StageMoved(stage) => {
            sqlx::query(
                "UPDATE factory_tickets
                 SET ship_stage = $2, ship_stage_changed_at = now(), updated_at = now()
                 WHERE id = $1 AND status = 'pr_open'",
            )
            .bind(run.ticket.id)
            .bind(&stage)
            .execute(db)
            .await
            .map_err(|e| e.to_string())?;
            return Ok(());
        }
        Seen::Merged => return end_as_merged(state, run.ticket.id).await,
        Seen::PrClosed => Ask::PrClosed,
        Seen::StreamDropped => Ask::StreamDropped,
        Seen::Stalled => Ask::Stalled,
        Seen::HeadChanged if facts.waiting => return while_waiting(state, run, facts).await,
        Seen::HeadChanged => return confirm_head_changed(state, run).await,
    };
    if facts.waiting {
        return while_waiting(state, run, facts).await;
    }
    let ask_about = match ask_about {
        Ask::StreamDropped => match pr_state_on_github(state, run).await {
            PrOnGithub::Merged => return end_as_merged(state, run.ticket.id).await,
            PrOnGithub::Closed => Ask::PrClosed,
            PrOnGithub::Open => Ask::StreamDropped,
            PrOnGithub::Unknown => return Ok(()),
        },
        other => other,
    };
    ask(state, run, ask_about).await
}

const STALLED: &str = "ship_stalled";

/// While a request waits on the user, a dropped-stream one keeps the GitHub
/// read going: the poller may be gone, and a merge or close settles it. So
/// does a stalled one on a line that merges its own PRs, which a late review
/// or check can still let through.
async fn while_waiting(state: &AppState, run: &FactoryRun, facts: &Followed) -> Result<(), String> {
    let open = facts.open_purpose.as_deref();
    let dropped = RequestPurpose::StreamDropped;
    if open == Some(dropped.as_str()) {
        return recheck(state, run, Some(dropped)).await;
    }
    if open == Some(STALLED) && auto_merge::wanted(state, run) {
        return recheck(state, run, Some(RequestPurpose::ShipStalled)).await;
    }
    Ok(())
}

/// Asks about a head the poller saw move, once GitHub agrees: the poller can
/// lag a pass, so only GitHub's head says the PR changed.
async fn confirm_head_changed(state: &AppState, run: &FactoryRun) -> Result<(), String> {
    let Some(number) = run.ticket.pr_number else {
        return Ok(());
    };
    match forge_head(state, run, number).await {
        Ok(head) if changed_since_review(run, &head) => {
            let what = Ask::HeadChanged {
                head_sha: head.head_sha,
                base_ref: head.base_ref,
            };
            ask(state, run, what).await
        }
        Ok(_) => Ok(()),
        Err(e) => {
            tracing::warn!(
                "[factory] couldn't read run {}'s PR, trying again: {e}",
                run.id
            );
            Ok(())
        }
    }
}

/// How often a shipping run reads its PR from GitHub when nothing else
/// prompted a read and its line doesn't merge it.
const PR_RECHECK: chrono::Duration = chrono::Duration::minutes(10);

/// Whether GitHub's head or base branch differs from what the run's last
/// review read.
fn changed_since_review(run: &FactoryRun, head: &yarvis_forge::types::pr::PrHead) -> bool {
    run.ticket
        .shipped_head_sha
        .as_deref()
        .is_some_and(|sha| sha != head.head_sha)
        || run
            .ticket
            .shipped_base_ref
            .as_deref()
            .is_some_and(|base| base != head.base_ref)
}

/// Reads a shipping run's PR from GitHub every few minutes. The poller stops
/// once the build workspace is archived and never reports a retargeted
/// base, so a merge, a close, a push or a new base can otherwise go unseen.
/// A merge ends the run. A close or a change files its request; with a
/// request `open`, that one is cancelled first, since the new one supersedes
/// it.
async fn recheck(
    state: &AppState,
    run: &FactoryRun,
    open: Option<RequestPurpose>,
) -> Result<(), String> {
    let every = if auto_merge::wanted(state, run) {
        auto_merge::RECHECK
    } else {
        PR_RECHECK
    };
    let due = run
        .ticket
        .pr_checked_at
        .as_ref()
        .is_none_or(|at| Utc::now() - at.0 > every);
    let Some(number) = run.ticket.pr_number else {
        return Ok(());
    };
    if !due {
        return Ok(());
    }
    let db = state.db.pool().map_err(|e| e.to_string())?;
    sqlx::query("UPDATE factory_tickets SET pr_checked_at = now() WHERE id = $1")
        .bind(run.ticket.id)
        .execute(db)
        .await
        .map_err(|e| e.to_string())?;
    let head = match forge_head(state, run, number).await {
        Ok(head) => head,
        Err(e) => {
            tracing::warn!(
                "[factory] couldn't read run {}'s PR, trying again: {e}",
                run.id
            );
            return Ok(());
        }
    };
    let next = if head.merged {
        return end_as_merged(state, run.ticket.id).await;
    } else if head.state == "closed" {
        Ask::PrClosed
    } else if changed_since_review(run, &head) {
        Ask::HeadChanged {
            head_sha: head.head_sha,
            base_ref: head.base_ref,
        }
    } else if open == Some(RequestPurpose::StreamDropped) {
        return Ok(());
    } else {
        return auto_merge::advance(state, db, run, i64::from(number)).await;
    };
    if let Some(open) = open {
        let mut tx = db.begin().await.map_err(|e| e.to_string())?;
        let Some(locked) = lock_and_get_ticket_run(&mut tx, run.ticket.id)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        if locked.ticket.status != "pr_open" || locked.paused_at.is_some() {
            return Ok(());
        }
        let cancelled: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE factory_requests SET status = 'cancelled'
             WHERE ticket_id = $1 AND status = 'open' AND purpose = $2 RETURNING id",
        )
        .bind(run.ticket.id)
        .bind(open.as_str())
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        clear_request_bells(db, &cancelled).await;
    }
    ask(state, run, next).await
}

enum PrOnGithub {
    Merged,
    Closed,
    Open,
    Unknown,
}

/// The PR's state read from GitHub, not the workspace poller, which stops
/// refreshing a PR once its build workspace is archived. A stream that ended
/// may have ended because the PR merged, so this is checked before asking.
async fn pr_state_on_github(state: &AppState, run: &FactoryRun) -> PrOnGithub {
    let Some(number) = run.ticket.pr_number else {
        return PrOnGithub::Open;
    };
    match forge_head(state, run, number).await {
        Ok(head) if head.merged => PrOnGithub::Merged,
        Ok(head) if head.state == "closed" => PrOnGithub::Closed,
        Ok(_) => PrOnGithub::Open,
        Err(e) => {
            tracing::warn!(
                "[factory] couldn't read run {}'s PR, trying again: {e}",
                run.id
            );
            PrOnGithub::Unknown
        }
    }
}

/// Why Yarvis won't merge a factory PR whose change since review the user
/// hasn't settled.
pub const CHANGED_AFTER_REVIEW: &str =
    "This factory PR changed after its review. Answer the 'changed after review' request first.";

/// Why Yarvis won't merge a factory PR the factory is still working on.
pub const STILL_BUILDING: &str = "The factory is still building or reviewing this PR. Wait for it to finish, or cancel the run first.";

/// Why Yarvis won't merge an app-identity factory PR itself.
pub const APPROVE_IN_YARVIS: &str = "Approve it in Yarvis; the factory merges it once CI passes.";

/// What Yarvis's own merge and auto-merge make of a PR a factory run opened.
pub struct FactoryMerge {
    /// The PR belongs to a factory run, so merging it needs the approve scope.
    pub belongs: bool,
    /// Why the merge is refused, in the user's words.
    pub refusal: Option<&'static str>,
}

/// Whether Yarvis may merge `owner/repo#number` at `head_sha`. It refuses
/// while the factory is building or reviewing the PR, when the merge would
/// ship commits the run's review didn't read (a "changed after review"
/// request is open, or the head isn't the one the run ships), and, for a PR
/// the app opened, unless that head is the published one and the user
/// approved it from Yarvis. The user can still merge on GitHub.
///
/// A ticket has no PR number until its first build reports done, though the
/// builder has opened the PR and linked it to the workspace by then. So a
/// ticket without a number is matched by its workspace's linked PRs, which also
/// covers a first build that was cancelled or failed. A PR the builder hasn't
/// linked yet, or that was unlinked, isn't recognised.
pub async fn factory_merge(
    db: &PgPool,
    owner: &str,
    repo: &str,
    number: i64,
    head_sha: &str,
) -> sqlx::Result<FactoryMerge> {
    // `github_identity` can be null, and `=` would then give a null that doesn't
    // decode into a bool.
    let tickets: Vec<(String, bool, bool)> = sqlx::query_as(
        "SELECT t.status,
                (t.shipped_head_sha IS NOT NULL AND t.shipped_head_sha <> $4)
                  OR EXISTS (SELECT 1 FROM factory_requests q
                             WHERE q.ticket_id = t.id AND q.status = 'open' AND q.purpose = $5),
                t.github_identity IS NOT DISTINCT FROM 'app'
                  AND (t.published_head_sha IS DISTINCT FROM $4
                       OR t.approval_sha IS DISTINCT FROM $4)
         FROM factory_tickets t JOIN repos p ON p.id = t.repo_id
         WHERE lower(p.owner) = lower($1) AND lower(p.repo) = lower($2)
           AND (t.pr_number = $3
                OR (t.pr_number IS NULL
                    AND EXISTS (SELECT 1 FROM workspace_repo_pr l
                                JOIN workspace_repos wr ON wr.id = l.workspace_repo_id
                                WHERE wr.workspace_id = t.workspace_id
                                  AND wr.repo_id = t.repo_id
                                  AND l.pr_number = $3 AND NOT l.dismissed)))",
    )
    .bind(owner)
    .bind(repo)
    .bind(number)
    .bind(head_sha)
    .bind(RequestPurpose::PrHeadChanged.as_str())
    .fetch_all(db)
    .await?;
    let refusal = tickets
        .iter()
        .find_map(|(status, changed, unapproved)| match status.as_str() {
            "build" | "pr_review" => Some(STILL_BUILDING),
            "pr_open" if *changed => Some(CHANGED_AFTER_REVIEW),
            "pr_open" if *unapproved => Some(APPROVE_IN_YARVIS),
            _ => None,
        });
    Ok(FactoryMerge {
        belongs: !tickets.is_empty(),
        refusal,
    })
}

/// Why a merge is refused when [`factory_merge`] itself failed.
pub fn check_failed(e: &ApiError) -> String {
    format!(
        "couldn't check whether the factory is done with it: {}",
        e.detail.as_deref().unwrap_or(&e.error)
    )
}

/// Ends a shipping run as merged, under its lock. A merge settles whatever
/// the run was waiting on, so its open requests close with their bells.
pub(super) async fn end_as_merged(state: &AppState, ticket_id: Uuid) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    let Some(run) = lock_and_get_ticket_run(&mut tx, ticket_id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    let Some(cancelled) = end_shipping_in(&mut tx, ticket_id, ShipEnd::Merged, None)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    tx.commit().await.map_err(|e| e.to_string())?;
    clear_request_bells(db, &cancelled).await;
    if let Err(e) = resolve_raised_attention(db, &pr_bell(&run), AttentionSource::System).await {
        tracing::warn!("[factory] couldn't clear a merged PR's bell: {e}");
    }
    Ok(())
}

/// Drops a ship stream. The PR itself is left alone. Logged on failure,
/// since the run has already ended.
pub async fn drop_ship_stream(db: &PgPool, stream_id: Uuid) {
    let dropped = update_stream(
        db,
        stream_id,
        UpdateStreamInput {
            status: Some(WorkStreamStatus::Dropped),
            ..UpdateStreamInput::default()
        },
        UpdateOptions::default(),
    )
    .await;
    if let Err(e) = dropped {
        tracing::warn!("[factory] couldn't drop ship stream {stream_id}: {e}");
    }
}

#[derive(Clone)]
enum Ask {
    PrClosed,
    StreamDropped,
    Stalled,
    HeadChanged { head_sha: String, base_ref: String },
}

fn short_sha(sha: Option<&str>) -> String {
    sha.map_or_else(
        || "an unknown commit".into(),
        |sha| sha.chars().take(7).collect(),
    )
}

/// Asks the user about a run whose PR closed without merging, as a shipping
/// run does. App-identity runs call it from their own follow-up.
pub(super) async fn ask_about_closed_pr(state: &AppState, run: &FactoryRun) -> Result<(), String> {
    ask(state, run, Ask::PrClosed).await
}

/// Asks the user about a run whose PR moved or was retargeted after its
/// review, as a shipping run does. App-identity runs call it from their own
/// follow-up.
pub(super) async fn ask_about_changed_pr(
    state: &AppState,
    run: &FactoryRun,
    head_sha: String,
    base_ref: String,
) -> Result<(), String> {
    ask(state, run, Ask::HeadChanged { head_sha, base_ref }).await
}

/// Sends a shipping run's PR back to the PR reviewer, as Review again on a
/// "changed after review" question does.
pub(super) async fn review_shipping_pr_again(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    review_new_head(state, request, text, via).await
}

/// Files a shipping request, unless the run already waits on one or is
/// paused, when it couldn't be answered.
async fn ask(state: &AppState, run: &FactoryRun, what: Ask) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let number = run.ticket.pr_number.unwrap_or_default();
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    let Some(locked) = lock_and_get_ticket_run(&mut tx, run.ticket.id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    if locked.ticket.status != "pr_open" || locked.paused_at.is_some() {
        return Ok(());
    }
    // An answer that landed while GitHub was read may already ship this head.
    if let Ask::HeadChanged { head_sha, base_ref } = &what
        && locked.ticket.shipped_head_sha.as_deref() == Some(head_sha.as_str())
        && locked.ticket.shipped_base_ref.as_deref() == Some(base_ref.as_str())
    {
        return Ok(());
    }
    let run = &locked;
    let (purpose, title, body, labels): (_, String, String, [&str; 2]) = match &what {
        Ask::PrClosed => (
            RequestPurpose::PrClosed,
            format!("Factory PR closed: {}", ticket(run)),
            format!(
                "PR #{number} was closed without merging. {}",
                if run.has_many_tickets() {
                    "Accept the close to end this ticket, or queue it again to build it from scratch in this run."
                } else {
                    "Accept the close to end the run, or queue the ticket again as a new run on its line."
                }
            ),
            [ACCEPT_CLOSE_OPTION, QUEUE_AGAIN_OPTION],
        ),
        Ask::StreamDropped => (
            RequestPurpose::StreamDropped,
            format!("Factory PR's ship stream ended: {}", ticket(run)),
            format!(
                "The ship stream carrying PR #{number} was dropped, deleted or marked done while the PR is still not merged. Leave the PR to you to end the run as handed to you and keep the PR, or fail the run."
            ),
            [LEAVE_PR_OPTION, FAIL_OPTION],
        ),
        Ask::Stalled => (
            RequestPurpose::ShipStalled,
            format!("Factory PR stalled: {}", ticket(run)),
            format!(
                "PR #{number}'s ship stream hasn't moved in {} hours. Keep waiting to check again later, or stop the run: it ends as handed to you, the PR stays open for you, and a ship stream the factory opened is dropped.",
                SHIP_STALL_LIMIT.num_hours()
            ),
            [KEEP_WAITING_OPTION, STOP_RUN_OPTION],
        ),
        Ask::HeadChanged { head_sha, base_ref } => {
            let read_on = run
                .ticket
                .shipped_base_ref
                .as_deref()
                .unwrap_or("an unknown branch");
            let now_on = checked_branch(base_ref).unwrap_or("a branch git can't be given");
            let mut body = format!(
                "PR #{number} changed after its review. The review read {} on {read_on}; the PR is now at {} on {now_on}.",
                short_sha(run.ticket.shipped_head_sha.as_deref()),
                short_sha(Some(head_sha)),
            );
            if run.ticket.shipped_base_ref.as_deref() != Some(base_ref.as_str()) {
                body.push_str(&format!(
                    " The PR now targets {now_on}, not {read_on}, the branch the run was built against."
                ));
            }
            if run.ticket.github_identity() == GithubIdentity::App {
                body.push_str(&format!(
                    " Review again sends it back to the PR reviewer. Ship it as is keeps {} on {now_on}, drops your approval and asks you to approve again, or to review again if the head isn't the factory's commit; the factory merges only a commit it published.",
                    short_sha(Some(head_sha)),
                ));
            } else {
                body.push_str(&format!(
                    " Review again sends it back to the PR reviewer. Ship it as is ships {} on {now_on}, and asks again if the PR moves past it.",
                    short_sha(Some(head_sha)),
                ));
            }
            (
                RequestPurpose::PrHeadChanged,
                format!("Factory PR changed after review: {}", ticket(run)),
                body,
                [REVIEW_AGAIN_OPTION, SHIP_AS_IS_OPTION],
            )
        }
    };
    let options = labels.map(|label| RequestOption {
        label: label.into(),
        recommended: label == labels[0],
    });
    let request = insert_run_request(
        &mut tx,
        &NewRunRequest {
            run_id: run.id,
            ticket_id: Some(run.ticket.id),
            step_id: None,
            kind: RequestKind::Escalation,
            title: &title,
            body: &body,
            body_source: BodySource::App,
            purpose,
            checker_notes: None,
            options: &options,
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    // What "ship it as is" ships is the head the user was shown.
    if let (Some(id), Ask::HeadChanged { head_sha, base_ref }) = (request, &what) {
        sqlx::query("UPDATE factory_requests SET pr_head_sha = $2, pr_base_ref = $3 WHERE id = $1")
            .bind(id)
            .bind(head_sha)
            .bind(base_ref)
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    if let Some(request) = request {
        ring_for(db, request).await;
    }
    Ok(())
}

/// The user's answer to a shipping request.
pub(super) async fn answer_ship(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let purpose = RequestPurpose::parse(&request.purpose);
    let (how, drop_stream) = match (purpose, choice) {
        (Some(RequestPurpose::ShipStalled), Some(KEEP_WAITING_OPTION)) => {
            return keep_waiting(state, request, text, via).await;
        }
        (Some(RequestPurpose::PrClosed), Some(QUEUE_AGAIN_OPTION)) => {
            return queue_again(state, request, text, via).await;
        }
        (Some(RequestPurpose::PrHeadChanged), Some(SHIP_AS_IS_OPTION)) => {
            return ship_new_head(state, request, text, via).await;
        }
        (Some(RequestPurpose::PrHeadChanged), Some(REVIEW_AGAIN_OPTION)) => {
            return review_new_head(state, request, text, via).await;
        }
        (Some(RequestPurpose::ShipStalled), Some(STOP_RUN_OPTION)) => (ShipEnd::HandedOff, true),
        (Some(RequestPurpose::PrClosed), Some(ACCEPT_CLOSE_OPTION)) => (ShipEnd::Closed, true),
        (Some(RequestPurpose::StreamDropped), Some(LEAVE_PR_OPTION)) => (ShipEnd::HandedOff, false),
        (Some(RequestPurpose::StreamDropped), Some(FAIL_OPTION)) => (ShipEnd::Failed, false),
        _ => return Err(choose_one_of(request)),
    };
    let choice = choice.unwrap_or_default();
    let run = end_from_answer(state, request, text, via, choice, how).await?;
    after_ending(state, &run, drop_stream).await;
    Ok(match how {
        ShipEnd::Failed => Answered::Failed,
        ShipEnd::HandedOff => Answered::HandedOff,
        ShipEnd::Merged | ShipEnd::Closed => Answered::Ended,
    })
}

/// Locks the run, records the answer and ends the run as `how`. Refuses
/// when the run stopped shipping or the request was already settled.
async fn end_from_answer(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
    choice: &str,
    how: ShipEnd,
) -> Result<FactoryRun, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let (run, cancelled) = end_from_answer_in(&mut tx, request, text, via, choice, how).await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    clear_request_bells(db, &cancelled).await;
    Ok(run)
}

/// [`end_from_answer`] inside the caller's transaction. Also returns the
/// requests it cancelled, for [`clear_request_bells`] after commit.
async fn end_from_answer_in(
    conn: &mut PgConnection,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
    choice: &str,
    how: ShipEnd,
) -> Result<(FactoryRun, Vec<Uuid>), AnswerError> {
    let run = lock_run_of(&mut *conn, request).await?;
    if !record_answer(&mut *conn, request.id, text, Some(choice), via).await? {
        return Err(AnswerError::Closed);
    }
    let error = (how == ShipEnd::Failed).then_some(FAILED_BY_USER);
    let cancelled = end_shipping_in(conn, run.ticket.id, how, error)
        .await?
        .ok_or(AnswerError::Closed)?;
    Ok((run, cancelled))
}

/// After the user ended a shipping run: its sessions stop, as on a cancel,
/// and a ship stream the factory opened is dropped when `drop_stream`. A
/// stream it took over is left to the user.
async fn after_ending(state: &AppState, run: &FactoryRun, drop_stream: bool) {
    stop_sessions_of(state, run).await;
    if drop_stream
        && run.ticket.work_stream_owned
        && let Some(stream) = run.ticket.work_stream_id
        && let Ok(db) = state.db.pool()
    {
        drop_ship_stream(db, stream).await;
    }
}

/// Keeps shipping the PR as it is now: its current head becomes the one the
/// run ships, so the same change doesn't ask again.
async fn ship_new_head(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = lock_run_of(&mut tx, request).await?;
    if !record_answer(&mut tx, request.id, text, Some(SHIP_AS_IS_OPTION), via).await? {
        return Err(AnswerError::Closed);
    }
    if run.ticket.status != "pr_open" {
        return Err(AnswerError::Closed);
    }
    let shown: (Option<String>, Option<String>) =
        sqlx::query_as("SELECT pr_head_sha, pr_base_ref FROM factory_requests WHERE id = $1")
            .bind(request.id)
            .fetch_one(&mut *tx)
            .await?;
    let (Some(head_sha), Some(base_ref)) = shown else {
        return Err(AnswerError::Invalid(
            "the request doesn't say which head it would ship".into(),
        ));
    };
    // Exactly what the user was shown. The next tick reads GitHub, and a head
    // that moved past it since asks again. An app run's approval was given
    // on what the PR was before, so it goes, and the merge waits a fresh
    // settle time from the next ready mark.
    let app = run.ticket.github_identity() == GithubIdentity::App;
    sqlx::query(
        "UPDATE factory_tickets SET updated_at = now(), shipped_head_sha = $2, shipped_base_ref = $3,
             pr_checked_at = NULL,
             approval_review_id = CASE WHEN $4 THEN NULL ELSE approval_review_id END,
             approval_sha = CASE WHEN $4 THEN NULL ELSE approval_sha END,
             approved_at = CASE WHEN $4 THEN NULL ELSE approved_at END,
             pr_ready_at = CASE WHEN $4 THEN NULL ELSE pr_ready_at END
         WHERE id = $1",
    )
    .bind(run.ticket.id)
    .bind(&head_sha)
    .bind(&base_ref)
    .bind(app)
    .execute(&mut *tx)
    .await?;
    record_ticket_event(&mut *tx, &run, "pr_change_shipped", None).await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    if app {
        super::app_identity::approve::dismiss_approval(state, &run).await;
        if let Some(fresh) = super::store::get_ticket_run(db, run.ticket.id).await? {
            super::app_identity::approve::request_approval(db, &fresh, None).await;
        }
    }
    Ok(Answered::Shipped)
}

/// Sends a PR that changed after its review back to the PR reviewer. The run
/// is building again until the review settles; its ship stream stays.
async fn review_new_head(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = lock_run_of(&mut tx, request).await?;
    let Some(workspace) = run.ticket.workspace_id else {
        return Err(AnswerError::Invalid(
            "the build workspace is gone, so the PR can't be reviewed".into(),
        ));
    };
    if !record_answer(&mut tx, request.id, text, Some(REVIEW_AGAIN_OPTION), via).await? {
        return Err(AnswerError::Closed);
    }
    if !reopen_shipping(&mut tx, &run, Stage::PrReview).await? {
        return Err(AnswerError::Closed);
    }
    start_step(
        &mut tx,
        run.id,
        Some(run.ticket.id),
        StepKind::PrReview,
        workspace,
    )
    .await?;
    record_ticket_event(&mut *tx, &run, "pr_review_again", None).await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    // The approval Yarvis submitted for an app run was on the old head.
    if run.ticket.github_identity() == GithubIdentity::App {
        super::app_identity::approve::dismiss_approval(state, &run).await;
    }
    tick_soon(state);
    Ok(Answered::ReviewingAgain)
}

/// Starts the stall clock again.
async fn keep_waiting(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = lock_run_of(&mut tx, request).await?;
    if !record_answer(&mut tx, request.id, text, Some(KEEP_WAITING_OPTION), via).await? {
        return Err(AnswerError::Closed);
    }
    if run.ticket.status != "pr_open" {
        return Err(AnswerError::Closed);
    }
    sqlx::query(
        "UPDATE factory_tickets SET ship_stage_changed_at = now(), updated_at = now() WHERE id = $1",
    )
    .bind(run.ticket.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    Ok(Answered::KeptWaiting)
}

/// Ends this run as `closed` under its lock, then queues the ticket again
/// through the normal queue path, line checks included. The run has to end
/// first: a shipping run is live, so its ticket can't be queued beside it,
/// and a run that ended meanwhile (the tick saw a merge, or another answer
/// won) mustn't get a second one. A refused queue leaves the run closed and
/// says why.
async fn queue_again(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    // One of several tickets is built again in the same run, beside the
    // others. It ends and is replaced at once, or a tick in between would fail
    // the tickets that wait for it.
    if let Some(ticket) = request.ticket_id
        && request.run_tickets > 1
    {
        let mut tx = db.begin().await?;
        lock_for_retry(&mut tx, ticket).await?;
        let (ended, cancelled) = end_from_answer_in(
            &mut tx,
            request,
            text,
            via,
            QUEUE_AGAIN_OPTION,
            ShipEnd::Closed,
        )
        .await?;
        let retried = retry_ticket_in(&mut tx, ticket).await;
        if let Err(QueueError::Internal(e)) = retried {
            return Err(AnswerError::Db(sqlx::Error::Protocol(e)));
        }
        tx.commit().await?;
        clear_request_bells(db, &[request.id]).await;
        clear_request_bells(db, &cancelled).await;
        after_ending(state, &ended, true).await;
        tick_soon(state);
        return requeued(db, &ended, retried.map(|_| ended.id)).await;
    }
    let ended = end_from_answer(
        state,
        request,
        text,
        via,
        QUEUE_AGAIN_OPTION,
        ShipEnd::Closed,
    )
    .await?;
    after_ending(state, &ended, true).await;
    let Some(line) = ended.line() else {
        return Ok(Answered::RequeueRefused {
            reason: "the run has no line to queue the ticket on".into(),
        });
    };
    // A fed ticket goes back as the text that was checked and built, never
    // a fresh read of the issue, which nothing has vetted since.
    // A description goes back as the same text too: there is nothing to
    // read again.
    let queued = if ended.source_kind == SOURCE_DESCRIPTION {
        requeue_description(state, &ended).await
    } else if ended.queued_by == "feeder" {
        requeue_fed(state, &ended).await
    } else if let Some(number) = ended.source_number {
        queue_ticket(
            state,
            QueueTicket {
                line_id: &line.id,
                repo_id: ended.repo_id,
                number,
                priority: None,
            },
        )
        .await
    } else {
        Err(QueueError::Internal(
            "an issue run has no issue number".into(),
        ))
    };
    requeued(db, &ended, queued.map(|run| run.id)).await
}

/// What queueing an ended ticket again came to, with a refusal noted on its
/// run.
async fn requeued(
    db: &PgPool,
    ended: &FactoryRun,
    queued: Result<Uuid, QueueError>,
) -> Result<Answered, AnswerError> {
    match queued {
        Ok(run_id) => Ok(Answered::Requeued { run_id }),
        Err(QueueError::Refused(reason) | QueueError::AlreadyQueued(reason)) => {
            // On the run, since the request it answered is gone from the page.
            // With several repos, on the one it is about.
            let error = format!("Couldn't queue the ticket again: {reason}");
            let noted = if ended.has_many_tickets() {
                sqlx::query("UPDATE factory_tickets SET error = $2 WHERE id = $1")
                    .bind(ended.ticket.id)
            } else {
                sqlx::query("UPDATE factory_runs SET error = $2 WHERE id = $1").bind(ended.id)
            };
            if let Err(e) = noted.bind(&error).execute(db).await {
                tracing::warn!("[factory] couldn't note the refused queue: {e}");
            }
            if let Err(e) = record_ticket_event(db, ended, "requeue_refused", Some(&reason)).await {
                tracing::warn!("[factory] couldn't record the refused queue: {e}");
            }
            Ok(Answered::RequeueRefused { reason })
        }
        Err(QueueError::Internal(why)) => Err(AnswerError::Db(sqlx::Error::Protocol(why))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipping_run(stage: Option<&str>, stream: bool, hours_ago: i64) -> FactoryRun {
        let mut run = FactoryRun::for_tests();
        run.status = "pr_open".into();
        run.ticket.ship_stage = stage.map(String::from);
        run.ticket.work_stream_id = stream.then(Uuid::new_v4);
        run.ticket.ship_stage_changed_at = Some(yarvis_db::Timestamp(
            Utc::now() - chrono::Duration::hours(hours_ago),
        ));
        run
    }

    #[test]
    fn the_prs_state_wins_over_the_stream() {
        let run = shipping_run(Some("ci"), true, 1);
        let open = Some((WorkStreamStatus::Active, Some(ShipStage::Ci)));
        assert_eq!(judge(&run, Some("merged"), open, Utc::now()), Seen::Merged);
        assert_eq!(
            judge(&run, Some("closed"), open, Utc::now()),
            Seen::PrClosed
        );
        assert_eq!(judge(&run, Some("open"), open, Utc::now()), Seen::Nothing);
    }

    #[test]
    fn a_run_without_a_stream_gets_one_once() {
        let fresh = shipping_run(None, false, 0);
        assert_eq!(judge(&fresh, None, None, Utc::now()), Seen::NeedsStream);
        // It had one once: the stream was deleted.
        let lost = shipping_run(Some("ci"), false, 0);
        assert_eq!(judge(&lost, None, None, Utc::now()), Seen::StreamDropped);
    }

    #[test]
    fn only_a_merged_pr_ends_the_run_as_merged() {
        let run = shipping_run(Some("ci"), true, 1);
        let done = Some((WorkStreamStatus::Done, Some(ShipStage::Done)));
        assert_eq!(
            judge(&run, Some("open"), done, Utc::now()),
            Seen::StreamDropped
        );
        assert_eq!(judge(&run, Some("merged"), done, Utc::now()), Seen::Merged);
        let dropped = Some((WorkStreamStatus::Dropped, Some(ShipStage::Ci)));
        assert_eq!(judge(&run, None, dropped, Utc::now()), Seen::StreamDropped);
    }

    #[test]
    fn a_stage_that_moved_resets_and_one_that_sat_stalls() {
        let run = shipping_run(Some("ci"), true, 72);
        let moved = Some((WorkStreamStatus::Active, Some(ShipStage::Reviewer)));
        assert_eq!(
            judge(&run, None, moved, Utc::now()),
            Seen::StageMoved("reviewer".into())
        );
        let sat = Some((WorkStreamStatus::WaitingOnUser, Some(ShipStage::Ci)));
        assert_eq!(judge(&run, None, sat, Utc::now()), Seen::Stalled);
        let recent = shipping_run(Some("ci"), true, 47);
        assert_eq!(judge(&recent, None, sat, Utc::now()), Seen::Nothing);
    }

    #[test]
    fn a_streams_stage_reads_as_the_ship_stage() {
        assert_eq!(parse_stage("staging_test"), Some(ShipStage::StagingTest));
        assert_eq!(parse_stage("nonsense"), None);
    }
}
