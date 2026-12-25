//! Queueing a ticket on a line, and cancelling a run. Queueing is the one
//! path for the Factory page's queue button and for queueing a ticket again
//! after its PR was closed.

use sqlx::PgConnection;
use uuid::Uuid;
use yarvis_forge::github::GithubClient;

use super::config::get_factory_config;
use super::engine::tick_soon;
use super::feeder::file_start_request;
use super::lines::{DEFAULT_LINE_ID, current_lines, default_line};
use super::notes::send_step_message_with;
use super::protocol::RESUMED_PUBLISH;
use super::protocol::send_to_session;
use super::refine::stop_sessions_of;
use super::requests::ring_for;
use super::review_run::pool;
use super::shaping::plan::lock_plan;
use super::ship::drop_ship_stream;
use super::store::{
    FactoryRun, FedSource, NewRun, RetryRefusal, SOURCE_DESCRIPTION, SOURCE_GITHUB_ISSUE,
    cancel_run, enqueue_in, get_run, lock_and_get_ticket_run, lock_claims, replace_ticket_in,
    set_paused,
};
use crate::AppState;
use crate::factory_lines::{FactoryLine, LinePriority};
use crate::features::github::github_client;
use crate::features::web::extract::has_invisible_chars;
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

/// What to queue when there is no tracker issue: a ticket written in Yarvis.
pub struct QueueDescription<'a> {
    pub line_id: &'a str,
    pub repo_id: Uuid,
    pub title: &'a str,
    pub body: &'a str,
    /// Where the description came from, such as a feeder's source. A source
    /// that already has a live run is refused.
    pub source_key: Option<&'a str>,
    /// The shaping run whose plan this builds, and the criteria the user
    /// accepted with it.
    pub shaping_run_id: Option<Uuid>,
    pub accepted: Option<&'a [String]>,
    /// The line's priority when `None`.
    pub priority: Option<i32>,
}

/// GitHub's own limits on an issue's title and body, so a description is
/// no bigger than an issue the factory could have built instead.
pub const MAX_DESCRIPTION_TITLE_CHARS: usize = 256;
pub const MAX_DESCRIPTION_BODY_CHARS: usize = 65_536;
pub const MAX_SOURCE_KEY_CHARS: usize = 500;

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
    let (line, priority) = line_for(state, input.line_id, input.repo_id, input.priority)?;
    let number = input.number;
    if number <= 0 {
        return Err(QueueError::Refused(
            "number must be a positive issue number".into(),
        ));
    }
    let repo = get_repo(db, input.repo_id)
        .await?
        .ok_or_else(|| QueueError::Refused("repo not found".into()))?;
    let run = queue_issue(state, &line, &repo, number, priority).await?;
    tick_soon(state);
    Ok(run)
}

/// Queues a description on a line. Like an issue, its text and the line are
/// copied, and the builder works from those copies.
pub async fn queue_description(
    state: &AppState,
    input: QueueDescription<'_>,
) -> Result<FactoryRun, QueueError> {
    let db = state
        .db
        .pool()
        .map_err(|e| QueueError::Internal(e.to_string()))?;
    let copy = DescriptionCopy::checked(input.title, input.body, input.source_key)?;
    let (line, priority) = line_for(state, input.line_id, input.repo_id, input.priority)?;
    let repo = get_repo(db, input.repo_id)
        .await?
        .ok_or_else(|| QueueError::Refused("repo not found".into()))?;
    let github = github_client(state).await.map_err(QueueError::Internal)?;
    let repo_private = match &github {
        Some(github) => repo_privacy(github, &repo).await,
        None => None,
    };
    let run = NewRun {
        shaping_run_id: input.shaping_run_id,
        accepted: input.accepted,
        ..description_run(&line, &repo, &copy, priority, repo_private)
    };
    let run = enqueue_new(state, &run, || {
        "that source already has a run queued, building or shipping its PR".into()
    })
    .await?;
    tick_soon(state);
    Ok(run)
}

/// Queues a finished description run's text again on its line, as it was
/// built: the one path for **Queue it again** on a description run.
pub(super) async fn requeue_description(
    state: &AppState,
    ended: &FactoryRun,
) -> Result<FactoryRun, QueueError> {
    let line_id = ended
        .line_id
        .as_deref()
        .ok_or_else(|| QueueError::Refused("the run has no line to queue the ticket on".into()))?;
    queue_description(
        state,
        QueueDescription {
            line_id,
            repo_id: ended.ticket.repo_id,
            title: &ended.source_title,
            body: &ended.source_body,
            source_key: ended.source_key.as_deref(),
            shaping_run_id: ended.shaping_run_id,
            accepted: ended.criteria_accepted.then(|| ended.criteria()),
            priority: None,
        },
    )
    .await
}

/// Builds one of a several-ticket run's tickets again, after it failed or its
/// PR was closed: a fresh ticket for the same repo and criteria takes its
/// place in the run, which is building again. The run's other tickets are
/// left as they are. Returns the new ticket.
pub async fn retry_ticket(state: &AppState, ticket_id: Uuid) -> Result<Uuid, QueueError> {
    let mut tx = pool(state)?.begin().await?;
    lock_for_retry(&mut tx, ticket_id).await?;
    let ticket = retry_ticket_in(&mut tx, ticket_id).await?;
    tx.commit().await?;
    tick_soon(state);
    Ok(ticket)
}

/// Takes what [`retry_ticket_in`] needs held. Before any run's lock.
pub(super) async fn lock_for_retry(conn: &mut PgConnection, ticket_id: Uuid) -> sqlx::Result<()> {
    // So the plan can't be accepted again while this looks for a live run.
    let plan: Option<Uuid> = sqlx::query_scalar(
        "SELECT f.shaping_run_id FROM factory_runs f JOIN factory_tickets t ON t.run_id = f.id
         WHERE t.id = $1",
    )
    .bind(ticket_id)
    .fetch_optional(&mut *conn)
    .await?
    .flatten();
    if let Some(plan) = plan {
        lock_plan(&mut *conn, plan).await?;
    }
    lock_claims(conn).await
}

/// [`retry_ticket`] inside the caller's transaction. A refusal has written
/// nothing.
pub(super) async fn retry_ticket_in(
    conn: &mut PgConnection,
    ticket_id: Uuid,
) -> Result<Uuid, QueueError> {
    let run = lock_and_get_ticket_run(&mut *conn, ticket_id)
        .await?
        .ok_or_else(|| QueueError::Refused("no such ticket".into()))?;
    replace_ticket_in(conn, &run).await?.map_err(|why| {
        QueueError::Refused(match why {
            RetryRefusal::NotEnded => {
                "only a failed or closed ticket of a run with several can be built again".into()
            }
            RetryRefusal::Full => {
                "the factory is building as much as it can; try again when a build finishes".into()
            }
            RetryRefusal::QueuedAgain => "the same work has another run going".into(),
        })
    })
}

/// The line named `line_id` as it is now, if it builds in `repo_id`, and
/// the priority a run queued on it gets.
pub(super) fn line_for(
    state: &AppState,
    line_id: &str,
    repo_id: Uuid,
    priority: Option<i32>,
) -> Result<(FactoryLine, i32), QueueError> {
    if line_id == DEFAULT_LINE_ID {
        let line = default_line(state, repo_id).map_err(QueueError::Refused)?;
        let priority = priority.unwrap_or_else(|| line.priority.run_priority());
        return Ok((line, clamped(priority)));
    }
    let lines = current_lines(state);
    if lines.is_empty() {
        return Err(QueueError::Refused(
            "the factory has no lines yet: add one in Settings → Repositories → Factory lines"
                .into(),
        ));
    }
    let line = lines
        .into_iter()
        .find(|l| l.id == line_id)
        .ok_or_else(|| QueueError::Refused(format!("no line named \"{line_id}\"")))?;
    if !line.repos.contains(&repo_id) {
        return Err(QueueError::Refused(format!(
            "the {} line doesn't build in that repo",
            line.name
        )));
    }
    let priority = priority.unwrap_or_else(|| line.priority.run_priority());
    Ok((line, clamped(priority)))
}

/// Holds a priority to the range the line priorities map onto, so a request
/// can't jump every line's queue.
fn clamped(priority: i32) -> i32 {
    priority.clamp(
        LinePriority::Low.run_priority(),
        LinePriority::Urgent.run_priority(),
    )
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

/// A description's text, checked against the limits an issue has.
pub(super) struct DescriptionCopy<'a> {
    pub title: &'a str,
    pub body: &'a str,
    pub source_key: Option<&'a str>,
}

impl<'a> DescriptionCopy<'a> {
    pub(super) fn checked(
        title: &'a str,
        body: &'a str,
        source_key: Option<&'a str>,
    ) -> Result<Self, QueueError> {
        let refused = |why: String| Err(QueueError::Refused(why));
        let title = title.trim();
        if title.is_empty() {
            return refused("a description needs a title".into());
        }
        // The title names the workspace and the PR, so it stays one line, and
        // what the user sees in the approval is what the PR gets.
        if title.chars().any(char::is_control) || has_invisible_chars(title) {
            return refused("a description's title must be one line of visible text".into());
        }
        if title.chars().count() > MAX_DESCRIPTION_TITLE_CHARS {
            return refused(format!(
                "a description's title is at most {MAX_DESCRIPTION_TITLE_CHARS} characters"
            ));
        }
        // Postgres text can't hold NUL.
        if body.contains('\0') {
            return refused("a description can't contain a NUL character".into());
        }
        if body.chars().count() > MAX_DESCRIPTION_BODY_CHARS {
            return refused(format!(
                "a description is at most {MAX_DESCRIPTION_BODY_CHARS} characters"
            ));
        }
        let source_key = source_key.map(str::trim).filter(|k| !k.is_empty());
        if source_key.is_some_and(|k| k.chars().count() > MAX_SOURCE_KEY_CHARS) {
            return refused(format!(
                "a description's source key is at most {MAX_SOURCE_KEY_CHARS} characters"
            ));
        }
        Ok(Self {
            title,
            body,
            source_key,
        })
    }
}

/// The row for a checked description on `line`. The caller has checked that
/// the line builds in `repo`.
pub(super) fn description_run<'a>(
    line: &'a FactoryLine,
    repo: &Repo,
    copy: &DescriptionCopy<'a>,
    priority: i32,
    repo_private: Option<bool>,
) -> NewRun<'a> {
    NewRun {
        repo_id: repo.id,
        source_kind: SOURCE_DESCRIPTION,
        source_number: None,
        source_title: copy.title,
        source_body: copy.body,
        source_url: None,
        source_key: copy.source_key,
        priority,
        line,
        repo_private,
        fed: None,
        shaping_run_id: None,
        accepted: None,
        more_tickets: &[],
    }
}

/// Whether the repo is private, snapshotted so a builder on a public repo is
/// kept from the user's memories. A failed read leaves it unknown, which
/// counts as public.
pub(super) async fn repo_privacy(github: &GithubClient, repo: &Repo) -> Option<bool> {
    match github.repo_is_private(&repo.owner, &repo.repo).await {
        Ok(private) => private,
        Err(e) => {
            tracing::warn!(
                "[factory] couldn't read whether {}/{} is private: {e}",
                repo.owner,
                repo.repo
            );
            None
        }
    }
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
    let number = issue.number;
    let run = NewRun {
        repo_id: repo.id,
        source_kind: SOURCE_GITHUB_ISSUE,
        source_number: Some(number),
        source_title: issue.title,
        source_body: issue.body,
        source_url: Some(issue.url),
        source_key: None,
        priority,
        line,
        repo_private: repo_privacy(github, repo).await,
        fed,
        shaping_run_id: None,
        accepted: None,
        more_tickets: &[],
    };
    enqueue_new(state, &run, || {
        format!("issue #{number} is already queued, building or shipping its PR")
    })
    .await
}

/// Inserts `run`, files its Start request when it waits for one, and rings
/// for it. `already` says why when the source already has a live run.
async fn enqueue_new(
    state: &AppState,
    run: &NewRun<'_>,
    already: impl FnOnce() -> String,
) -> Result<FactoryRun, QueueError> {
    let db = state
        .db
        .pool()
        .map_err(|e| QueueError::Internal(e.to_string()))?;
    // A fed run's Start request goes in with it, so the run is never left
    // waiting with nothing to start it.
    let mut tx = db.begin().await?;
    let Some(run_id) = enqueue_in(&mut tx, run).await? else {
        return Err(QueueError::AlreadyQueued(already()));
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
    for ticket in &cancelled {
        stop_sessions_of(state, ticket).await;
        // A shipping ticket's stream is dropped, unless the factory took it
        // over; its PR stays for the user.
        if let Some(stream) = ticket.ticket.work_stream_id
            && ticket.ticket.work_stream_owned
        {
            drop_ship_stream(db, stream).await;
        }
        // An approval Yarvis submitted for an app ticket no longer stands
        // for anything.
        super::app_identity::approve::dismiss_approval(state, ticket).await;
    }
    // One in its final check has no open ticket to stop it by.
    super::integration::cancel_check(state, db, id).await;
    tick_soon(state);
    Ok(true)
}

/// Pauses a queued or building run, or resumes a paused one: the one path for the run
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
    if paused {
        "no such run, it is finished or shipping, or it is already paused".into()
    } else {
        "no such run, it is finished, or it is not paused".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refusal(title: &str, body: &str, key: Option<&str>) -> Option<String> {
        match DescriptionCopy::checked(title, body, key) {
            Ok(_) => None,
            Err(QueueError::Refused(why)) => Some(why),
            Err(other) => panic!("not a refusal: {other:?}"),
        }
    }

    #[test]
    fn a_description_at_its_limits_is_accepted() {
        let title = "t".repeat(MAX_DESCRIPTION_TITLE_CHARS);
        let body = "b".repeat(MAX_DESCRIPTION_BODY_CHARS);
        let key = "k".repeat(MAX_SOURCE_KEY_CHARS);
        assert_eq!(refusal(&title, &body, Some(&key)), None);
    }

    #[test]
    fn a_description_past_its_limits_is_refused() {
        let long_title = "t".repeat(MAX_DESCRIPTION_TITLE_CHARS + 1);
        let long_body = "b".repeat(MAX_DESCRIPTION_BODY_CHARS + 1);
        let long_key = "k".repeat(MAX_SOURCE_KEY_CHARS + 1);
        assert!(refusal(&long_title, "", None).unwrap().contains("256"));
        assert!(
            refusal("Fix it", &long_body, None)
                .unwrap()
                .contains("65536")
        );
        assert!(
            refusal("Fix it", "", Some(&long_key))
                .unwrap()
                .contains("500")
        );
    }

    #[test]
    fn a_title_is_one_line_of_visible_text() {
        assert!(refusal("  ", "", None).is_some());
        assert!(refusal("Two\nlines", "", None).is_some());
        assert!(refusal("Fix \u{202E}txt.exe", "", None).is_some());
        assert!(refusal("Fix\u{200B}it", "", None).is_some());
        let copy = DescriptionCopy::checked("  Fix it  ", "", Some("  ")).unwrap();
        assert_eq!(copy.title, "Fix it");
        assert_eq!(copy.source_key, None);
    }

    #[test]
    fn a_body_with_nul_is_refused_but_newlines_and_tabs_are_fine() {
        assert!(refusal("Fix it", "a\0b", None).is_some());
        assert_eq!(refusal("Fix it", "line one\n\tline two", None), None);
    }
}
