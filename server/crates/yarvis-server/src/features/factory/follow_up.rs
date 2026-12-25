//! Reporting a problem with work the factory finished. It queues a new run in
//! the same repo, on the same line, whose ticket carries the user's report and
//! what the earlier work was. A run still going takes a note instead
//! ([`super::notes`]).

use uuid::Uuid;

use super::queue::{QueueDescription, QueueError, queue_description};
use super::review_run::pool;
use super::store::{FactoryRun, get_ticket_run, record_event, record_ticket_event};
use crate::AppState;

/// Queues a run for a problem with what `ticket_id` of `run_id` delivered.
pub async fn report_problem(
    state: &AppState,
    run_id: Uuid,
    ticket_id: Uuid,
    title: &str,
    details: &str,
) -> Result<FactoryRun, QueueError> {
    let refused = |why: &str| QueueError::Refused(why.into());
    let db = pool(state)?;
    let earlier = get_ticket_run(db, ticket_id)
        .await?
        .filter(|run| run.id == run_id)
        .ok_or_else(|| refused("no such ticket"))?;
    // Other endings left no code in the repo to have a problem with.
    if !matches!(earlier.ticket.status.as_str(), "merged" | "handed_off") {
        return Err(refused(
            "only merged work, or a PR you took over, can have a problem reported",
        ));
    }
    let line_id = earlier
        .line_id
        .as_deref()
        .ok_or_else(|| refused("the run has no line to queue the fix on"))?;
    let queued = queue_description(
        state,
        QueueDescription {
            line_id,
            repo_id: earlier.ticket.repo_id,
            title,
            body: &ticket_text(&earlier, details),
            source_key: None,
            shaping_run_id: None,
            accepted: None,
            priority: None,
        },
    )
    .await?;
    // The run is queued either way, so a lost timeline entry isn't an error.
    let of_earlier = format!("{} ({})", earlier.source_title, pr_name(&earlier));
    for recorded in [
        record_ticket_event(db, &earlier, "problem_reported", Some(&queued.source_title)).await,
        record_event(db, queued.id, "follows_up", Some(&of_earlier)).await,
    ] {
        if let Err(e) = recorded {
            tracing::warn!("[factory] couldn't record the reported problem: {e}");
        }
    }
    Ok(queued)
}

fn pr_name(run: &FactoryRun) -> String {
    match run.ticket.pr_number {
        Some(number) => format!(
            "{}/{}#{number}",
            run.ticket.repo_owner, run.ticket.repo_name
        ),
        None => format!("{}/{}", run.ticket.repo_owner, run.ticket.repo_name),
    }
}

/// The new ticket's text: the report, then what the earlier work was meant to
/// do, so the planner knows what the fix must not undo.
fn ticket_text(earlier: &FactoryRun, details: &str) -> String {
    let details = details.trim();
    let title = earlier
        .ticket
        .title
        .as_deref()
        .unwrap_or(&earlier.source_title);
    let state = if earlier.ticket.status == "merged" {
        "It has merged."
    } else {
        "The user took that pull request over, so check whether it has merged."
    };
    let url = earlier.ticket.pr_url.as_deref().unwrap_or_default();
    let criteria: String = earlier
        .criteria()
        .iter()
        .enumerate()
        .map(|(i, criterion)| format!("{}. {criterion}\n", i + 1))
        .collect();
    let criteria = if criteria.is_empty() {
        String::new()
    } else {
        format!("\nThat work had to meet these criteria, which should still hold:\n\n{criteria}")
    };
    format!(
        "{details}

## The earlier work

This is a problem with \"{title}\", which was built in {pr} {url}. {state}
{criteria}",
        pr = pr_name(earlier),
    )
    .trim_start()
    .to_string()
}
