//! Whether a workspace's agent is in the middle of something, so a caller
//! about to type at its prompt can ask the user first.
//!
//! Nothing reports "working" directly: the hooks a Yarvis session runs only
//! say when it is *waiting*: a `completed` item when a turn ends, `idle` when
//! it sits at its prompt, `permission` when it is blocked on a tool approval.
//! What a working agent does do is write its transcript. So a transcript
//! written after the last waiting signal is a turn under way, and a pending
//! permission prompt is a dialog the typed text would answer instead of
//! reaching the agent.
//!
//! This is a guess, not a guard. It errs towards asking: a session killed
//! mid-turn reads as busy until it next finishes one, and so does a workspace
//! where another Claude session was run by hand at the workspace root, since
//! its transcript lands in the same project folder. It can't see the other
//! dialogs an agent shows (plan approval, a question, a menu), which raise no
//! hook, so typing can still answer one of those. A caller should only ask it
//! about a session it knows is running.

use std::collections::HashMap;

use futures_util::stream::{self, StreamExt};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::agent_sessions::pid_is_alive;
use super::claude_session::agent_tab_session_key;
use crate::AppState;
use crate::features::attention::service::{
    AttentionItem, AttentionKind, AttentionSource, AttentionStatus, ListAttention, list_attention,
};
use crate::features::cc::{cc_project_dir_for, latest_session_file};

/// How long after a waiting signal a transcript write still counts as part of
/// the turn that signal ended. Claude Code appends a few bookkeeping lines
/// (the Stop hook's own result among them) once the turn is over.
pub const TRANSCRIPT_SETTLE_MS: f64 = 10_000.0;

/// What the user is told when the agent looks busy.
pub const AGENT_WORKING_REASON: &str = "The agent is working on something.";
pub const AGENT_PERMISSION_REASON: &str = "The agent is waiting on a permission prompt. Answer it in the workspace first, then try again.";

/// How many of the workspace's attention items are read for the check.
const ITEMS_READ: i64 = 100;

/// The parts of an attention item the decision reads.
#[derive(Debug, Clone, PartialEq)]
pub struct HookSignal {
    pub session_key: Option<String>,
    pub source: AttentionSource,
    pub kind: AttentionKind,
    pub status: AttentionStatus,
    pub created_ms: f64,
    pub updated_ms: f64,
}

impl From<&AttentionItem> for HookSignal {
    fn from(item: &AttentionItem) -> Self {
        Self {
            session_key: item.session_key.clone(),
            source: item.source,
            kind: item.kind,
            status: item.status,
            created_ms: item.created_at.0.timestamp_millis() as f64,
            updated_ms: item.updated_at.0.timestamp_millis() as f64,
        }
    }
}

/// What a workspace's agent looks to be doing, when it isn't idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentActivity {
    Working,
    /// Waiting on a permission prompt.
    Blocked,
}

impl AgentActivity {
    pub fn reason(self) -> &'static str {
        match self {
            Self::Working => AGENT_WORKING_REASON,
            Self::Blocked => AGENT_PERMISSION_REASON,
        }
    }
}

/// [`agent_activity`] as the message the user is shown.
pub fn agent_busy_reason(
    session_key: &str,
    items: &[HookSignal],
    transcript_mtime_ms: Option<f64>,
) -> Option<&'static str> {
    agent_activity(session_key, items, transcript_mtime_ms).map(AgentActivity::reason)
}

/// The decision itself, apart from where its inputs come from. `items` are
/// the workspace's attention items in any status; only the agent tab's own
/// hook items count. `transcript_mtime_ms` is when the session's transcript
/// was last written, or `None` when it has none.
pub fn agent_activity(
    session_key: &str,
    items: &[HookSignal],
    transcript_mtime_ms: Option<f64>,
) -> Option<AgentActivity> {
    let own: Vec<_> = items
        .iter()
        .filter(|i| {
            i.session_key.as_deref() == Some(session_key) && i.source == AttentionSource::ClaudeHook
        })
        .collect();
    if own
        .iter()
        .any(|i| i.kind == AttentionKind::Permission && i.status == AttentionStatus::Pending)
    {
        return Some(AgentActivity::Blocked);
    }
    // A session that has never written a transcript hasn't been given anything.
    let transcript = transcript_mtime_ms?;

    // A pending item coalesces repeat signals onto itself, bumping
    // `updated_at`; once read or resolved its `updated_at` is when the user
    // looked, not when the agent signalled, so `created_at` is the safer floor.
    let last_waiting = own
        .iter()
        .filter(|i| matches!(i.kind, AttentionKind::Completed | AttentionKind::Idle))
        .map(|i| {
            if i.status == AttentionStatus::Pending {
                i.updated_ms
            } else {
                i.created_ms
            }
        })
        .reduce(f64::max);
    match last_waiting {
        Some(at) if transcript <= at + TRANSCRIPT_SETTLE_MS => None,
        _ => Some(AgentActivity::Working),
    }
}

/// [`workspace_agent_activity`] as the message the user is shown.
pub async fn workspace_agent_busy_reason(
    state: &AppState,
    db: &PgPool,
    workspace_id: Uuid,
    root_path: &str,
) -> sqlx::Result<Option<&'static str>> {
    Ok(workspace_agent_activity(state, db, workspace_id, root_path)
        .await?
        .map(AgentActivity::reason))
}

/// Reads the inputs for [`agent_activity`] for a workspace's agent tab.
pub async fn workspace_agent_activity(
    state: &AppState,
    db: &PgPool,
    workspace_id: Uuid,
    root_path: &str,
) -> sqlx::Result<Option<AgentActivity>> {
    let options = ListAttention {
        workspace_id: Some(workspace_id),
        limit: Some(ITEMS_READ),
        ..ListAttention::default()
    };
    // The agent tab is launched at the workspace root, so that is the project
    // its transcripts are filed under.
    let project = cc_project_dir_for(root_path);
    let (items, transcript) = tokio::join!(
        list_attention(db, &options),
        latest_session_file(&state.claude_home, &project),
    );
    let signals: Vec<HookSignal> = items?.iter().map(HookSignal::from).collect();
    let transcript_mtime_ms = transcript.ok().flatten().map(|t| t.mtime_ms);
    Ok(agent_activity(
        &agent_tab_session_key(workspace_id),
        &signals,
        transcript_mtime_ms,
    ))
}

/// How many workspaces are checked at once, so a poll can't hold the whole
/// connection pool.
const ACTIVITY_CHECKS_AT_ONCE: usize = 4;

/// [`AgentActivity`] for every active workspace whose agent tab has a live
/// registered session, keyed by workspace; idle ones are left out. Only live
/// sessions are asked about, since a killed session's transcript would read
/// as a turn in progress indefinitely.
///
/// Read-only on purpose: this is polled, and closing dead rows here (as
/// [`reap_and_list_agent_sessions`] does) could beat the startup resume sweep
/// to the sessions it is about to bring back.
///
/// [`reap_and_list_agent_sessions`]: super::agent_sessions::reap_and_list_agent_sessions
pub async fn workspaces_agent_activity(
    state: &AppState,
    db: &PgPool,
) -> sqlx::Result<HashMap<Uuid, AgentActivity>> {
    let rows: Vec<(Uuid, String, String, i32)> = sqlx::query_as(
        "SELECT w.id, w.root_path, s.session_key, s.pid
         FROM workspace_agent_sessions s JOIN workspaces w ON w.id = s.workspace_id
         WHERE w.status = 'active' AND s.ended_at IS NULL",
    )
    .fetch_all(db)
    .await?;
    let running: HashMap<Uuid, String> = rows
        .into_iter()
        .filter(|(id, _, key, pid)| *key == agent_tab_session_key(id) && pid_is_alive(*pid))
        .map(|(id, root, _, _)| (id, root))
        .collect();
    let checks: Vec<_> = stream::iter(running)
        .map(|(id, root)| async move {
            let activity = workspace_agent_activity(state, db, id, &root).await?;
            Ok::<_, sqlx::Error>((id, activity))
        })
        .buffer_unordered(ACTIVITY_CHECKS_AT_ONCE)
        .collect()
        .await;
    let mut by_workspace = HashMap::new();
    for check in checks {
        let (id, activity) = check?;
        if let Some(activity) = activity {
            by_workspace.insert(id, activity);
        }
    }
    Ok(by_workspace)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "ws-claude:w1";

    fn item() -> HookSignal {
        HookSignal {
            session_key: Some(KEY.into()),
            source: AttentionSource::ClaudeHook,
            kind: AttentionKind::Completed,
            status: AttentionStatus::Pending,
            created_ms: 1_000_000.0,
            updated_ms: 1_000_000.0,
        }
    }

    #[test]
    fn is_idle_when_the_session_has_never_written_a_transcript() {
        assert_eq!(agent_busy_reason(KEY, &[], None), None);
    }

    #[test]
    fn is_working_when_it_has_written_a_transcript_but_never_signalled_waiting() {
        assert_eq!(
            agent_busy_reason(KEY, &[], Some(1_000_000.0)),
            Some(AGENT_WORKING_REASON)
        );
    }

    #[test]
    fn is_idle_when_the_last_turn_ended_after_the_transcript_was_written() {
        assert_eq!(agent_busy_reason(KEY, &[item()], Some(995_000.0)), None);
    }

    // Claude Code appends a few lines once the turn is over.
    #[test]
    fn ignores_transcript_writes_just_after_the_turn_ended() {
        let idle = HookSignal {
            kind: AttentionKind::Idle,
            ..item()
        };
        assert_eq!(
            agent_busy_reason(KEY, &[idle], Some(1_000_000.0 + TRANSCRIPT_SETTLE_MS)),
            None
        );
    }

    #[test]
    fn is_working_when_the_transcript_moved_on_after_the_last_turn_ended() {
        assert_eq!(
            agent_busy_reason(
                KEY,
                &[item()],
                Some(1_000_000.0 + TRANSCRIPT_SETTLE_MS + 1.0)
            ),
            Some(AGENT_WORKING_REASON)
        );
    }

    // Viewing the workspace marks items read, which bumps `updated_at` to when
    // the user looked; that must not hide a turn that started before they looked.
    #[test]
    fn dates_a_read_item_by_when_it_was_raised_not_when_it_was_read() {
        let resolved = HookSignal {
            status: AttentionStatus::Resolved,
            updated_ms: 9_000_000.0,
            ..item()
        };
        assert_eq!(
            agent_busy_reason(KEY, &[resolved], Some(2_000_000.0)),
            Some(AGENT_WORKING_REASON)
        );
    }

    #[test]
    fn is_blocked_when_a_permission_prompt_is_pending() {
        let permission = HookSignal {
            kind: AttentionKind::Permission,
            ..item()
        };
        assert_eq!(
            agent_busy_reason(KEY, &[item(), permission], Some(1_000_000.0)),
            Some(AGENT_PERMISSION_REASON)
        );
    }

    #[test]
    fn only_counts_the_agent_tabs_own_hook_items() {
        let pane = Some("ws:w1/tab/pane".to_string());
        let items = [
            HookSignal {
                session_key: pane.clone(),
                ..item()
            },
            HookSignal {
                source: AttentionSource::ChatAgent,
                ..item()
            },
            HookSignal {
                session_key: pane,
                kind: AttentionKind::Permission,
                ..item()
            },
        ];
        assert_eq!(
            agent_busy_reason(KEY, &items, Some(900_000.0)),
            Some(AGENT_WORKING_REASON)
        );
    }
}
