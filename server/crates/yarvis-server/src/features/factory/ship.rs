//! Shipping: once its PR passed review, a run is `pr_open` and its PR rides a
//! ship stream, the same work stream a user's "ship this PR" starts. The run
//! isn't a work stream itself; the stream is its view on the Work page, and
//! the run follows it.
//!
//! The factory opens the stream itself (the chat tool's "only the user starts
//! a ship stream" rule is about models). Its links are `factory`-sourced, so
//! heads-down doesn't count the PR as work the user handed it, and asks
//! before steering or merging it. The PR stays a draft: the stream waits at
//! its reviewer stage until the user marks it ready, and the user merges it.
//!
//! Each tick, [`follow_shipping_runs`] reads every shipping run's PR from the
//! workspace PR poller's cache and its stream:
//!
//! | Seen                                  | Then                              |
//! |---------------------------------------|-----------------------------------|
//! | the PR merged, or the stream done     | the run is `merged`               |
//! | the PR closed unmerged                | the user is asked (`pr_closed`)   |
//! | no stream yet                         | the hand-off opens one            |
//! | the stream dropped or deleted         | the user is asked (`stream_dropped`) |
//! | the stream's stage unmoved too long   | the user is asked (`ship_stalled`)|
//!
//! A run waiting on one of those requests isn't asked anything else until it
//! is answered.

use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;

use super::queue::{QueueError, QueueTicket, queue_ticket};
use super::report::ticket;
use super::requests::{
    ACCEPT_CLOSE_OPTION, AnswerError, Answered, BodySource, FAIL_OPTION, FactoryRequest,
    KEEP_WAITING_OPTION, LEAVE_PR_OPTION, NewRunRequest, QUEUE_AGAIN_OPTION, RequestKind,
    RequestOption, RequestPurpose, STOP_RUN_OPTION, choose_one_of, insert_run_request,
    record_answer, ring_for,
};
use super::store::{
    FactoryRun, ShipEnd, clear_request_bells, end_shipping_run_in, lock_and_get_run,
};
use crate::AppState;
use crate::features::attention::service::AttentionCategory;
use crate::features::work_streams::service::{
    CreateStreamInput, LinkToStreamInput, UpdateOptions, UpdateStreamInput,
    create_stream_with_links, find_streams_linked_to, get_stream, update_stream,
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
    run.pr_url.clone().unwrap_or_else(|| {
        format!(
            "https://github.com/{}/{}/pull/{number}",
            run.repo_owner, run.repo_name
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
/// already shipping it, and records it on the run. Does nothing when the run
/// isn't shipping or already has one. Holds the run lock throughout, so two
/// callers can't both open a stream.
pub async fn hand_off(state: &AppState, run_id: Uuid) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    let Some(run) = lock_and_get_run(&mut tx, run_id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    if run.status != "pr_open" || run.work_stream_id.is_some() || run.ship_stage.is_some() {
        return Ok(());
    }
    let number = run.pr_number.ok_or("the run has no PR")?;
    let link = pr_link(&run, number);
    let existing = find_streams_linked_to(db, &link)
        .await
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|s| s.ship.is_some() && s.status.is_open());
    let (stream_id, stage) = match existing {
        Some(stream) => {
            let stage = stream.ship.as_ref().map_or(ShipStage::Ci, |s| s.stage);
            (stream.id, stage)
        }
        None => {
            let repo = format!("{}/{}", run.repo_owner, run.repo_name);
            // The app's words only: the ticket's title was written by whoever
            // filed it, and a ship stream's text is read by unattended passes.
            let title = format!("Ship {repo}#{number}");
            let summary = format!(
                "The factory built ticket #{} and its PR passed review. It stays a draft until you mark it ready, and you merge it.",
                run.source_number
            );
            let mut links = vec![LinkToStreamInput {
                created_by: WorkStreamLinkSource::Factory,
                ..LinkToStreamInput::new(link)
            }];
            if let Some(workspace) = run.workspace_id {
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
            (stream.stream.id, ShipStage::Ci)
        }
    };
    sqlx::query(
        "UPDATE factory_runs
         SET work_stream_id = $2, ship_stage = $3, ship_stage_changed_at = now(),
             updated_at = now()
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(stream_id)
    .bind(stage.as_str())
    .execute(&mut *tx)
    .await
    .map_err(|e| e.to_string())?;
    super::store::record_event(&mut *tx, run_id, "shipping", Some(&stream_id.to_string()))
        .await
        .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(())
}

/// Follows every shipping run's PR and stream.
pub(super) async fn follow_shipping_runs(state: &AppState, db: &PgPool) -> sqlx::Result<()> {
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM factory_runs WHERE status = 'pr_open'")
        .fetch_all(db)
        .await?;
    for id in ids {
        if let Err(e) = follow(state, id).await {
            tracing::warn!("[factory] couldn't follow shipping run {id}: {e}");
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
    StreamGone,
    StageMoved(String),
    Stalled,
    Nothing,
}

/// The PR's state as the workspace PR poller last stored it.
async fn pr_state(db: &PgPool, run: &FactoryRun) -> sqlx::Result<Option<String>> {
    let (Some(workspace), Some(number)) = (run.workspace_id, run.pr_number) else {
        return Ok(None);
    };
    let state: Option<Option<String>> = sqlx::query_scalar(
        "SELECT p.pr_state FROM workspace_repo_pr p
         JOIN workspace_repos wr ON wr.id = p.workspace_repo_id
         WHERE wr.workspace_id = $1 AND wr.repo_id = $2 AND p.pr_number = $3
         LIMIT 1",
    )
    .bind(workspace)
    .bind(run.repo_id)
    .bind(number)
    .fetch_optional(db)
    .await?;
    Ok(state.flatten())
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
        return if run.work_stream_id.is_none() && run.ship_stage.is_none() {
            Seen::NeedsStream
        } else {
            Seen::StreamGone
        };
    };
    match status {
        WorkStreamStatus::Done => return Seen::Merged,
        WorkStreamStatus::Dropped => return Seen::StreamGone,
        _ => {}
    }
    if let Some(stage) = stage
        && run.ship_stage.as_deref() != Some(stage.as_str())
    {
        return Seen::StageMoved(stage.as_str().to_string());
    }
    let since = run.ship_stage_changed_at.as_ref().map(|at| at.0);
    if since.is_none_or(|at| now - at > SHIP_STALL_LIMIT) {
        return Seen::Stalled;
    }
    Seen::Nothing
}

async fn follow(state: &AppState, run_id: Uuid) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let Some(run) = super::store::get_run(db, run_id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    if run.status != "pr_open" {
        return Ok(());
    }
    let pr_state = pr_state(db, &run).await.map_err(|e| e.to_string())?;
    let stream = match run.work_stream_id {
        Some(id) => get_stream(db, id)
            .await
            .map_err(|e| e.to_string())?
            .map(|s| (s.stream.status, s.stream.ship.map(|ship| ship.stage))),
        None => None,
    };
    match judge(&run, pr_state.as_deref(), stream, Utc::now()) {
        Seen::Nothing => Ok(()),
        Seen::NeedsStream => hand_off(state, run_id).await,
        Seen::StageMoved(stage) => {
            sqlx::query(
                "UPDATE factory_runs
                 SET ship_stage = $2, ship_stage_changed_at = now(), updated_at = now()
                 WHERE id = $1 AND status = 'pr_open'",
            )
            .bind(run_id)
            .bind(&stage)
            .execute(db)
            .await
            .map_err(|e| e.to_string())?;
            Ok(())
        }
        Seen::Merged => end(state, run_id, ShipEnd::Merged, None, false)
            .await
            .map(|_| ()),
        Seen::PrClosed => ask(state, &run, Ask::PrClosed).await,
        Seen::StreamGone => ask(state, &run, Ask::StreamDropped).await,
        Seen::Stalled => ask(state, &run, Ask::Stalled).await,
    }
}

/// Ends a shipping run, under its lock, and optionally drops its stream.
/// False when the run had already ended.
async fn end(
    state: &AppState,
    run_id: Uuid,
    how: ShipEnd,
    error: Option<&str>,
    drop_stream: bool,
) -> Result<bool, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    let Some(run) = lock_and_get_run(&mut tx, run_id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    let Some(cancelled) = end_shipping_run_in(&mut tx, run_id, how, error)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(false);
    };
    tx.commit().await.map_err(|e| e.to_string())?;
    clear_request_bells(db, &cancelled).await;
    if drop_stream && let Some(stream) = run.work_stream_id {
        drop_ship_stream(db, stream).await;
    }
    Ok(true)
}

/// Drops a run's ship stream. The PR itself is left alone. Logged on
/// failure, since the run has already ended.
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

#[derive(Clone, Copy)]
enum Ask {
    PrClosed,
    StreamDropped,
    Stalled,
}

/// Files a shipping request, unless the run already waits on one.
async fn ask(state: &AppState, run: &FactoryRun, what: Ask) -> Result<(), String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let number = run.pr_number.unwrap_or_default();
    let (purpose, title, body, labels): (_, String, String, [&str; 2]) = match what {
        Ask::PrClosed => (
            RequestPurpose::PrClosed,
            format!("Factory PR closed: {}", ticket(run)),
            format!(
                "PR #{number} was closed without merging. Accept the close to end the run, or queue the ticket again as a new run on its line."
            ),
            [ACCEPT_CLOSE_OPTION, QUEUE_AGAIN_OPTION],
        ),
        Ask::StreamDropped => (
            RequestPurpose::StreamDropped,
            format!("Factory PR's ship stream ended: {}", ticket(run)),
            format!(
                "The ship stream carrying PR #{number} was dropped or deleted while the PR is still open. Leave the PR to you to end the run and keep the PR, or fail the run."
            ),
            [LEAVE_PR_OPTION, FAIL_OPTION],
        ),
        Ask::Stalled => (
            RequestPurpose::ShipStalled,
            format!("Factory PR stalled: {}", ticket(run)),
            format!(
                "PR #{number}'s ship stream hasn't moved in {} hours. Keep waiting to check again later, or stop the run: its ship stream is dropped and the PR is left to you.",
                SHIP_STALL_LIMIT.num_hours()
            ),
            [KEEP_WAITING_OPTION, STOP_RUN_OPTION],
        ),
    };
    let options = labels.map(|label| RequestOption {
        label: label.into(),
        recommended: label == labels[0],
    });
    let mut tx = db.begin().await.map_err(|e| e.to_string())?;
    let Some(locked) = lock_and_get_run(&mut tx, run.id)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(());
    };
    if locked.status != "pr_open" {
        return Ok(());
    }
    let request = insert_run_request(
        &mut tx,
        &NewRunRequest {
            run_id: run.id,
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
) -> Result<Answered, AnswerError> {
    let purpose = RequestPurpose::parse(&request.purpose);
    let ending = match (purpose, choice) {
        (Some(RequestPurpose::ShipStalled), Some(KEEP_WAITING_OPTION)) => {
            return keep_waiting(state, request, text).await;
        }
        (Some(RequestPurpose::PrClosed), Some(QUEUE_AGAIN_OPTION)) => {
            return queue_again(state, request, text).await;
        }
        (Some(RequestPurpose::ShipStalled), Some(STOP_RUN_OPTION)) => (ShipEnd::HandedOff, true),
        (Some(RequestPurpose::PrClosed), Some(ACCEPT_CLOSE_OPTION)) => (ShipEnd::Closed, true),
        (Some(RequestPurpose::StreamDropped), Some(LEAVE_PR_OPTION)) => (ShipEnd::HandedOff, false),
        (Some(RequestPurpose::StreamDropped), Some(FAIL_OPTION)) => (ShipEnd::Failed, false),
        _ => return Err(AnswerError::Invalid(choose_one_of(request))),
    };
    let (how, drop_stream) = ending;
    let choice = choice.unwrap_or_default();
    let run = settle_answer(state, request, text, choice, how).await?;
    if drop_stream && let Some(stream) = run.work_stream_id {
        drop_ship_stream(answer_pool(state)?, stream).await;
    }
    Ok(match how {
        ShipEnd::Failed => Answered::Failed,
        _ => Answered::Ended,
    })
}

fn answer_pool(state: &AppState) -> Result<&PgPool, AnswerError> {
    state
        .db
        .pool()
        .map_err(|e| AnswerError::Invalid(e.to_string()))
}

/// Locks the run, records the answer and ends the run as `how`. Refuses
/// when the run stopped shipping or the request was already settled.
async fn settle_answer(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
    choice: &str,
    how: ShipEnd,
) -> Result<FactoryRun, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = lock_and_get_run(&mut tx, request.run_id)
        .await?
        .ok_or(AnswerError::NotFound)?;
    if !record_answer(&mut tx, request.id, text, Some(choice)).await? {
        return Err(AnswerError::Closed);
    }
    let error = (how == ShipEnd::Failed).then_some(super::requests::FAILED_BY_USER);
    let Some(cancelled) = end_shipping_run_in(&mut tx, run.id, how, error).await? else {
        return Err(AnswerError::Closed);
    };
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    clear_request_bells(db, &cancelled).await;
    Ok(run)
}

/// Starts the stall clock again.
async fn keep_waiting(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let mut tx = db.begin().await?;
    let run = lock_and_get_run(&mut tx, request.run_id)
        .await?
        .ok_or(AnswerError::NotFound)?;
    if !record_answer(&mut tx, request.id, text, Some(KEEP_WAITING_OPTION)).await? {
        return Err(AnswerError::Closed);
    }
    if run.status != "pr_open" {
        return Err(AnswerError::Closed);
    }
    sqlx::query(
        "UPDATE factory_runs SET ship_stage_changed_at = now(), updated_at = now() WHERE id = $1",
    )
    .bind(run.id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    Ok(Answered::KeptWaiting)
}

/// Queues the ticket again through the normal queue path, line checks
/// included, then ends this run as `closed`. A refused queue leaves the
/// request open, so the user can accept the close instead.
async fn queue_again(
    state: &AppState,
    request: &FactoryRequest,
    text: Option<&str>,
) -> Result<Answered, AnswerError> {
    let db = answer_pool(state)?;
    let run = super::store::get_run(db, request.run_id)
        .await?
        .ok_or(AnswerError::NotFound)?;
    if run.status != "pr_open" || request.status != "open" {
        return Err(AnswerError::Closed);
    }
    let Some(line) = run.line() else {
        return Err(AnswerError::Invalid(
            "this run has no line to queue the ticket on; accept the close instead".into(),
        ));
    };
    let queued = queue_ticket(
        state,
        QueueTicket {
            line_id: &line.id,
            repo_id: run.repo_id,
            number: run.source_number,
            priority: None,
        },
    )
    .await
    .map_err(|e| match e {
        QueueError::Refused(why) | QueueError::AlreadyQueued(why) => {
            AnswerError::Invalid(format!("couldn't queue the ticket again: {why}"))
        }
        QueueError::Internal(why) => AnswerError::Db(sqlx::Error::Protocol(why)),
    })?;
    let ended = settle_answer(state, request, text, QUEUE_AGAIN_OPTION, ShipEnd::Closed).await?;
    if let Some(stream) = ended.work_stream_id {
        drop_ship_stream(db, stream).await;
    }
    Ok(Answered::Requeued { run_id: queued.id })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shipping_run(stage: Option<&str>, stream: bool, hours_ago: i64) -> FactoryRun {
        let mut run = FactoryRun::for_tests();
        run.status = "pr_open".into();
        run.ship_stage = stage.map(String::from);
        run.work_stream_id = stream.then(Uuid::new_v4);
        run.ship_stage_changed_at = Some(yarvis_db::Timestamp(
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
        assert_eq!(judge(&lost, None, None, Utc::now()), Seen::StreamGone);
    }

    #[test]
    fn the_stream_ending_settles_the_run() {
        let run = shipping_run(Some("ci"), true, 1);
        let done = Some((WorkStreamStatus::Done, Some(ShipStage::Done)));
        assert_eq!(judge(&run, None, done, Utc::now()), Seen::Merged);
        let dropped = Some((WorkStreamStatus::Dropped, Some(ShipStage::Ci)));
        assert_eq!(judge(&run, None, dropped, Utc::now()), Seen::StreamGone);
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
}
