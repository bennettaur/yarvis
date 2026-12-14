//! Queueing a ticket on a line: the one path for the Factory page's queue
//! button and for queueing a ticket again after its PR was closed.

use uuid::Uuid;

use super::engine::tick_soon;
use super::lines::current_lines;
use super::store::{FactoryRun, NewRun, enqueue};
use crate::AppState;
use crate::factory_lines::LinePriority;
use crate::features::github::github_client;
use crate::features::workspaces::service::get_repo;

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
    let queued = enqueue(
        db,
        &NewRun {
            repo_id: input.repo_id,
            source_kind: "github_issue",
            source_number: number,
            source_title: &issue.summary.title,
            source_body: &issue.body,
            source_url: &issue.summary.url,
            // Held to the range the line priorities map onto, so a request
            // can't jump every line's queue.
            priority: input.priority.map_or_else(
                || line.priority.run_priority(),
                |p| {
                    p.clamp(
                        LinePriority::Low.run_priority(),
                        LinePriority::Urgent.run_priority(),
                    )
                },
            ),
            line,
            repo_private,
        },
    )
    .await?;
    let Some(run) = queued else {
        return Err(QueueError::AlreadyQueued(format!(
            "issue #{number} is already queued, building or shipping its PR"
        )));
    };
    tick_soon(state);
    Ok(run)
}
