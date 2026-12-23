//! Noticing that an open task is probably done.
//!
//! Nothing here completes anything on its own: the evidence is handed to the
//! agent, which asks the user. Auto-completing on a guess would quietly erase
//! work the user still means to do, and the signals below are circumstantial:
//! an archived workspace, or a merged PR whose title resembles the task.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::similarity::{token_set, token_similarity};
use super::{Task, TaskFilter, TaskStatus, emit_task_event, list_tasks};
use crate::features::events::{EventRow, EventType, ListEvents, list_events};

/// Event types that suggest a piece of work reached its end.
const COMPLETION_EVENTS: [EventType; 2] = [EventType::PrMerged, EventType::WorkspaceArchived];

/// How alike an event's subject and a task's title must be to count as evidence.
const EVIDENCE_THRESHOLD: f64 = 0.45;

/// Longest `subject` kept, so a pasted PR body can't flood a prompt.
const MAX_SUBJECT_CHARS: usize = 300;

const DEFAULT_WINDOW_DAYS: i64 = 14;
const DEFAULT_EVENT_LIMIT: i64 = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceSource {
    Workspace,
    Event,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionEvidence {
    /// What suggests the task is done, in words the agent can relay. Never
    /// contains third-party text; that is in `subject`.
    pub reason: String,
    /// The third-party text the match was made against (a PR title, a
    /// workspace name), capped at [`MAX_SUBJECT_CHARS`]. Untrusted: a caller
    /// that puts it in a prompt must fence it as data first (the `AGENTS.md`
    /// rule on third-party text), not pass it off as the system's reasoning.
    pub subject: String,
    /// Where the signal came from, for the agent to name.
    pub source: EvidenceSource,
    pub occurred_at: Timestamp,
}

#[derive(Debug, Clone, Serialize)]
pub struct CompletionCandidate {
    pub task: Task,
    pub evidence: Vec<CompletionEvidence>,
}

#[derive(Debug, Default)]
pub struct ReconcileOptions {
    /// How far back to look for completion signals. Two weeks when `None`.
    pub since: Option<Timestamp>,
    /// Cap on events scanned, so a busy log can't make this unbounded. 200
    /// when `None`.
    pub event_limit: Option<i64>,
}

/// The strings in an event payload that name what the event was about, cut
/// to [`MAX_SUBJECT_CHARS`] characters.
fn event_subject(payload: Option<&Value>) -> String {
    let Some(Value::Object(record)) = payload else {
        return String::new();
    };
    let joined = ["name", "title", "summary", "ref", "key"]
        .iter()
        .filter_map(|key| record.get(*key).and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    match joined.char_indices().nth(MAX_SUBJECT_CHARS) {
        Some((end, _)) => joined[..end].to_owned(),
        None => joined,
    }
}

#[derive(sqlx::FromRow)]
struct ArchivedWorkspace {
    id: Uuid,
    name: String,
    archived_at: Option<Timestamp>,
}

/// Open tasks that look finished, with why. Two signals: the workspace the
/// task was linked to has been archived (strong: archiving is what the user
/// does when the work is done), and a completion event whose subject resembles
/// the task title (weak, hence the threshold and the fact it is only ever a
/// suggestion).
pub async fn completion_candidates(
    db: &PgPool,
    options: &ReconcileOptions,
) -> sqlx::Result<Vec<CompletionCandidate>> {
    let open_tasks = list_tasks(
        db,
        &TaskFilter {
            status: Some(TaskStatus::Open),
            ..TaskFilter::default()
        },
    )
    .await?;
    if open_tasks.is_empty() {
        return Ok(Vec::new());
    }

    let since = options.since.unwrap_or_else(|| {
        Timestamp(Timestamp::now().0 - chrono::Duration::days(DEFAULT_WINDOW_DAYS))
    });
    let event_query = ListEvents {
        types: COMPLETION_EVENTS.to_vec(),
        since: Some(since),
        limit: Some(options.event_limit.unwrap_or(DEFAULT_EVENT_LIMIT)),
        ..ListEvents::default()
    };
    let (archived, events) = tokio::try_join!(
        archived_workspaces(db, &open_tasks),
        list_events(db, &event_query)
    )?;

    let mut by_task: HashMap<Uuid, Vec<CompletionEvidence>> = HashMap::new();
    workspace_evidence(&open_tasks, &archived, since, &mut by_task);
    event_evidence(&open_tasks, &events, &mut by_task);

    let mut candidates: Vec<CompletionCandidate> = open_tasks
        .into_iter()
        .filter_map(|task| {
            let evidence = by_task.remove(&task.id)?;
            Some(CompletionCandidate { task, evidence })
        })
        .collect();
    // Stable: equal evidence counts keep the task list's order.
    candidates.sort_by_key(|c| std::cmp::Reverse(c.evidence.len()));
    Ok(candidates)
}

/// The archived workspaces among those the open tasks are linked to.
async fn archived_workspaces(
    db: &PgPool,
    open_tasks: &[Task],
) -> sqlx::Result<Vec<ArchivedWorkspace>> {
    let linked_ids: Vec<Uuid> = open_tasks.iter().filter_map(|t| t.workspace_id).collect();
    if linked_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "SELECT id, name, archived_at FROM workspaces
         WHERE id = ANY($1) AND status = 'archived'",
    )
    .bind(&linked_ids)
    .fetch_all(db)
    .await
}

/// A task whose workspace is archived: the strongest signal available, and it
/// needs no title matching at all.
fn workspace_evidence(
    open_tasks: &[Task],
    archived: &[ArchivedWorkspace],
    since: Timestamp,
    by_task: &mut HashMap<Uuid, Vec<CompletionEvidence>>,
) {
    let archived_by_id: HashMap<Uuid, &ArchivedWorkspace> =
        archived.iter().map(|w| (w.id, w)).collect();
    for task in open_tasks {
        let Some(workspace) = task.workspace_id.and_then(|id| archived_by_id.get(&id)) else {
            continue;
        };
        by_task
            .entry(task.id)
            .or_default()
            .push(CompletionEvidence {
                reason: "the workspace it was linked to has been archived".to_owned(),
                subject: workspace.name.clone(),
                source: EvidenceSource::Workspace,
                // An archived row with no timestamp (archived by hand in the
                // database) is dated to the start of the window.
                occurred_at: workspace.archived_at.unwrap_or(since),
            });
    }
}

/// Completion events whose subject reads like an open task's title.
fn event_evidence(
    open_tasks: &[Task],
    events: &[EventRow],
    by_task: &mut HashMap<Uuid, Vec<CompletionEvidence>>,
) {
    // Tokenized once each: this is a nested loop over every open task x every
    // event in the window.
    let task_tokens: Vec<_> = open_tasks.iter().map(|t| token_set(&t.title)).collect();
    for event in events {
        let subject = event_subject(event.payload.as_ref());
        if subject.is_empty() {
            continue;
        }
        let reason = match EventType::parse(&event.kind) {
            Some(EventType::WorkspaceArchived) => {
                "an archived workspace whose name reads like this task"
            }
            _ => "a merged PR whose title reads like this task",
        };
        let subject_tokens = token_set(&subject);
        for (task, tokens) in open_tasks.iter().zip(&task_tokens) {
            if token_similarity(tokens, &subject_tokens) < EVIDENCE_THRESHOLD {
                continue;
            }
            by_task
                .entry(task.id)
                .or_default()
                .push(CompletionEvidence {
                    reason: reason.to_owned(),
                    subject: subject.clone(),
                    source: EvidenceSource::Event,
                    occurred_at: event.occurred_at,
                });
        }
    }
}

/// Marks several tasks done in one statement, for a confirmed reconciliation.
/// Each completion is logged like any other, so a reconciled task shows up in
/// the day's summary the same way one the user closed by hand does.
pub async fn complete_tasks(db: &PgPool, ids: &[Uuid]) -> sqlx::Result<Vec<Task>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let completed: Vec<Task> = sqlx::query_as(
        "UPDATE tasks SET status = 'done', stage = NULL, completed_at = now(), updated_at = now()
         WHERE id = ANY($1) AND status = 'open' RETURNING *",
    )
    .bind(ids)
    .fetch_all(db)
    .await?;
    for task in &completed {
        emit_task_event(db, EventType::TaskCompleted, "reconcile", task).await;
    }
    Ok(completed)
}
