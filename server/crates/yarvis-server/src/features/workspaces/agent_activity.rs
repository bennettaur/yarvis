//! What each workspace's agent is doing, for the indicator beside its name.
//!
//! Working is what the session's hooks report, never a guess: an agent that
//! has reported nothing isn't shown as working. Waiting on the user comes from
//! its unanswered permission prompts and the questions it can't go on without.
//! A caller about to type at the agent's prompt has to err the other way, and
//! uses [`super::agent_busy`].

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::agent_sessions::pid_is_alive;
use super::claude_session::agent_tab_session_key;
use crate::AppState;
use crate::features::activity::sessions::WorkKind;
use crate::features::attention::service::{AttentionKind, AttentionSource, AttentionStatus};
use crate::features::questions::service::sessions_waiting_on_answer;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentActivity {
    Working,
    /// Waiting on the user, at a permission prompt or a question.
    Blocked,
}

/// The session keys of the terminals waiting on a permission prompt. Going to
/// the session from a prompt's attention item marks it read without answering
/// the prompt, so a prompt still held, or handed back to the terminal, counts
/// whatever its item says.
///
/// An item that names no workspace is left out: `/ingest/attention` checks a
/// session key only against the workspace named, so this key went unchecked.
pub async fn sessions_waiting_on_permission(
    state: &AppState,
    db: &PgPool,
) -> sqlx::Result<HashSet<String>> {
    let mut keys: HashSet<String> = sqlx::query_scalar(
        "SELECT DISTINCT session_key FROM attention_items
         WHERE source = $1 AND kind = $2 AND status = $3
           AND session_key IS NOT NULL AND workspace_id IS NOT NULL",
    )
    .bind(AttentionSource::ClaudeHook)
    .bind(AttentionKind::Permission)
    .bind(AttentionStatus::Pending)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    keys.extend(state.attention_permissions.waiting_sessions());
    Ok(keys)
}

/// [`AgentActivity`] for every active workspace whose agent tab has a live
/// registered session, keyed by workspace; idle ones are left out.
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
        "SELECT w.id, s.session_key, s.claude_session_id, s.pid
         FROM workspace_agent_sessions s JOIN workspaces w ON w.id = s.workspace_id
         WHERE w.status = 'active' AND s.ended_at IS NULL",
    )
    .fetch_all(db)
    .await?;
    let running: Vec<_> = rows
        .into_iter()
        .filter(|(id, key, _, pid)| *key == agent_tab_session_key(id) && pid_is_alive(*pid))
        .collect();
    if running.is_empty() {
        return Ok(HashMap::new());
    }
    let mut waiting = sessions_waiting_on_permission(state, db).await?;
    waiting.extend(sessions_waiting_on_answer(db, &state.questions).await?);

    let mut by_workspace = HashMap::new();
    for (id, key, claude_session_id, _) in running {
        if waiting.contains(&key) {
            by_workspace.insert(id, AgentActivity::Blocked);
            continue;
        }
        let work = state
            .activity
            .sessions
            .snapshot(&key, &claude_session_id)
            .and_then(|session| session.work);
        if work.is_some_and(|work| work != WorkKind::Idle) {
            by_workspace.insert(id, AgentActivity::Working);
        }
    }
    Ok(by_workspace)
}
