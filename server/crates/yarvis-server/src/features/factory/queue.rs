//! Queueing a ticket on a line, and cancelling a run. Queueing is the one
//! path for the Factory page's queue button and for queueing a ticket again
//! after its PR was closed.

use uuid::Uuid;
use yarvis_forge::github::GithubClient;

use super::config::get_factory_config;
use super::engine::tick_soon;
use super::feeder::file_start_request;
use super::lines::current_lines;
use super::notes::send_step_message_with;
use super::protocol::RESUMED_PUBLISH;
use super::protocol::send_to_session;
use super::refine::stop_run_sessions;
use super::requests::ring_for;
use super::review_run::pool;
use super::ship::drop_ship_stream;
use super::store::{FactoryRun, FedSource, NewRun, cancel_run, enqueue_in, get_run, set_paused};
use crate::AppState;
use crate::factory_lines::{FactoryLine, LinePriority};
use crate::features::github::github_client;
use crate::features::workspaces::service::{Repo, get_repo};

/// What to queue.
pub struct QueueTicket<'a> {
    pub line_id: &'a str,
    pub repo_id: Uuid,
    pub number: i32,
    /// The line's priority when `None`.
    pub priority: Option<i32>,
}

/// Why a ticket wasn't queued.
#[derive(Debug)]
pub enum QueueError {
    /// The request can't be met as asked; the text says why.
    Refused(String),
    /// The ticket already has a live run: queued, building or shipping.
    AlreadyQueued(String),
    Internal(String),
}

impl From<sqlx::Error> for QueueError {
    fn from(e: sqlx::Error) -> Self {
        Self::Internal(e.to_string())
    }
}

/// Queues a GitHub issue on a line. The issue's title and body, and the line
/// as it is now, are copied, and the builder works from those copies.
pub async fn queue_ticket(
    state: &AppState,
    input: QueueTicket<'_>,
) -> Result<FactoryRun, QueueError> {
    let db = state
        .db
        .pool()
        .map_err(|e| QueueError::Internal(e.to_string()))?;
    let lines = current_lines(state);
    if lines.is_empty() {
        return Err(QueueError::Refused(
            "the factory has no lines yet: add one in Settings → Repositories → Factory lines"
                .into(),
        ));
    }
    let line = lines
        .iter()
        .find(|l| l.id == input.line_id)
        .ok_or_else(|| QueueError::Refused(format!("no line named \"{}\"", input.line_id)))?;
    if !line.repos.contains(&input.repo_id) {
        return Err(QueueError::Refused(format!(
            "the {} line doesn't build in that repo",
            line.name
        )));
    }
    let number = input.number;
    if number <= 0 {
        return Err(QueueError::Refused(
            "number must be a positive issue number".into(),
        ));
    }
    let repo = get_repo(db, input.repo_id)
        .await?
        .ok_or_else(|| QueueError::Refused("repo not found".into()))?;
    // Held to the range the line priorities map onto, so a request can't jump
    // every line's queue.
    let priority = input.priority.map_or_else(
        || line.priority.run_priority(),
        |p| {
            p.clamp(
                LinePriority::Low.run_priority(),
                LinePriority::Urgent.run_priority(),
            )
        },
    );
    let run = queue_issue(state, line, &repo, number, priority).await?;
    tick_soon(state);
    Ok(run)
}

/// Copies an open issue and queues it on `line`. The caller has checked that
/// the line builds in `repo`.
async fn queue_issue(
    state: &AppState,
    line: &FactoryLine,
    repo: &Repo,
    number: i32,
    priority: i32,
) -> Result<FactoryRun, QueueError> {
    let github = github_client(state)
        .await
        .map_err(QueueError::Internal)?
        .ok_or_else(|| QueueError::Refused("GitHub token not configured".into()))?;
    let issue = github
        .issue_detail(&repo.owner, &repo.repo, i64::from(number))
        .await
        .map_err(|e| QueueError::Refused(format!("couldn't load issue #{number}: {e}")))?;
    if issue.summary.state != "open" {
        return Err(QueueError::Refused(format!("issue #{number} isn't open")));
    }
    let copy = IssueCopy {
        number,
        title: &issue.summary.title,
        body: &issue.body,
        url: &issue.summary.url,
    };
    enqueue_copy(state, &github, line, repo, &copy, priority, None).await
}

/// The issue text a run is built from, copied when it is queued.
pub(super) struct IssueCopy<'a> {
    pub number: i32,
    pub title: &'a str,
    pub body: &'a str,
    pub url: &'a str,
}

/// Queues a copied issue on `line`: the one path for the user's queueing and
/// the line's feeder (`fed`).
pub(super) async fn enqueue_copy(
    state: &AppState,
    github: &GithubClient,
    line: &FactoryLine,
    repo: &Repo,
    issue: &IssueCopy<'_>,
    priority: i32,
    fed: Option<FedSource<'_>>,
) -> Result<FactoryRun, QueueError> {
    let db = state
        .db
        .pool()
        .map_err(|e| QueueError::Internal(e.to_string()))?;
    let number = issue.number;
    // Snapshotted so a builder on a public repo is kept from the user's
    // memories. A failed read leaves it unknown, which counts as public.
    let repo_private = match github.repo_is_private(&repo.owner, &repo.repo).await {
        Ok(private) => private,
        Err(e) => {
            tracing::warn!(
                "[factory] couldn't read whether {}/{} is private: {e}",
                repo.owner,
                repo.repo
            );
            None
        }
    };
    // A fed run's Start request goes in with it, so the run is never left
    // waiting with nothing to start it.
    let mut tx = db.begin().await?;
    let queued = enqueue_in(
        &mut tx,
        &NewRun {
            repo_id: repo.id,
            source_kind: "github_issue",
            source_number: number,
            source_title: issue.title,
            source_body: issue.body,
            source_url: issue.url,
            priority,
            line,
            repo_private,
            fed,
        },
    )
    .await?;
    let Some(run_id) = queued else {
        return Err(QueueError::AlreadyQueued(format!(
            "issue #{number} is already queued, building or shipping its PR"
        )));
    };
    let request = file_start_request(&mut tx, run_id).await?;
    tx.commit().await?;
    // While paused the request is filed but rings nothing; the page shows it.
    let paused = get_factory_config(state).await.is_ok_and(|c| c.paused);
    if let Some(request) = request
        && !paused
    {
        ring_for(db, request).await;
    }
    get_run(db, run_id)
        .await?
        .ok_or_else(|| QueueError::Internal("the queued run is gone".into()))
}

/// Cancels a run that hasn't finished: the one path for the Factory page's
/// cancel button and the assistant's `factory_abandon_run`. `false` when the
/// run is unknown or already finished.
pub async fn abandon_run(state: &AppState, id: Uuid) -> sqlx::Result<bool> {
    let db = pool(state)?;
    let Some(cancelled) = cancel_run(db, id).await? else {
        return Ok(false);
    };
    // A cancelled run's sessions are stopped, or the builder would carry on,
    // open a PR nobody is waiting for, and run beside the next build past the
    // limit. The engine archives the planning workspace.
    stop_run_sessions(
        state,
        id,
        [cancelled.workspace_id, cancelled.planning_workspace_id],
    )
    .await;
    // A shipping run's stream is dropped; its PR stays for the user.
    if let Some(stream) = cancelled.owned_stream_id {
        drop_ship_stream(db, stream).await;
    }
    // An approval Yarvis submitted for an app run no longer stands for
    // anything.
    super::app_identity::approve::dismiss_approval(state, &cancelled.run).await;
    tick_soon(state);
    Ok(true)
}

/// Pauses or resumes a queued or building run: the one path for the run
/// page's button and the assistant's `factory_pause_run`. A resumed run is
/// picked up on the next tick, so it ticks soon. `false` when nothing
/// changed.
pub async fn pause_run(state: &AppState, id: Uuid, paused: bool) -> sqlx::Result<bool> {
    let db = pool(state)?;
    let changed = set_paused(db, id, paused).await?;
    if changed && !paused {
        nudge_paused_publish(state, id, |workspace, text| async move {
            send_to_session(state, workspace, &text).await
        })
        .await?;
        tick_soon(state);
    }
    Ok(changed)
}

/// Tells an app builder whose done report was refused while the run was
/// paused to report again, typing through `send`. The flag stays set until
/// a send gets through.
pub async fn nudge_paused_publish<F, Fut>(
    state: &AppState,
    run_id: Uuid,
    mut send: F,
) -> sqlx::Result<()>
where
    F: FnMut(Uuid, String) -> Fut,
    Fut: Future<Output = bool>,
{
    let db = pool(state)?;
    let waiting: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id, workspace_id FROM factory_steps
         WHERE run_id = $1 AND kind = 'build' AND status = 'running'
           AND publish_paused AND workspace_id IS NOT NULL",
    )
    .bind(run_id)
    .fetch_all(db)
    .await?;
    for (step, workspace) in waiting {
        if send_step_message_with(state, run_id, workspace, RESUMED_PUBLISH, &mut send).await {
            sqlx::query("UPDATE factory_steps SET publish_paused = false WHERE id = $1")
                .bind(step)
                .execute(db)
                .await?;
        }
    }
    Ok(())
}

/// Why pausing or resuming a run changed nothing, for the route and the
/// assistant's tool.
pub fn pause_refusal(paused: bool) -> String {
    let state = if paused {
        "already paused"
    } else {
        "not paused"
    };
    format!("no such run, it is finished or shipping, or it is {state}")
}
