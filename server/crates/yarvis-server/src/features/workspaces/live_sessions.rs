//! The Claude Code sessions running in the workspaces and what each is doing:
//! the registered sessions, joined with what their hooks last reported and
//! how full their context is.

use std::collections::HashSet;

use futures_util::stream::{self, StreamExt};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::agent_sessions::pid_is_alive;
use crate::AppState;
use crate::features::activity::clip_label;
use crate::features::activity::sessions::{SubagentSnapshot, WorkKind};
use crate::features::attention::service::{AttentionKind, AttentionSource, AttentionStatus};
use crate::features::cc::read_context_use;

/// How many transcripts are read at once.
const READS_AT_ONCE: usize = 4;

/// A field is `None` when Claude Code hasn't reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveSession {
    pub workspace_id: Uuid,
    pub workspace_name: String,
    /// The terminal it runs in.
    pub session_key: String,
    pub claude_session_id: String,
    /// Waiting on a permission prompt.
    pub blocked: bool,
    pub work: Option<WorkKind>,
    pub last_action: Option<String>,
    pub model: Option<String>,
    pub context_tokens: Option<u64>,
    pub context_window: Option<u64>,
    pub subagents: Vec<SubagentSnapshot>,
}

#[derive(sqlx::FromRow)]
struct Row {
    workspace_id: Uuid,
    name: String,
    root_path: String,
    session_key: String,
    claude_session_id: String,
    pid: i32,
}

/// Read-only, like `workspaces_agent_activity`: a session whose process is
/// gone is left out, not closed, so the startup resume sweep still finds it.
pub async fn list_live_sessions(
    state: &AppState,
    db: &PgPool,
    workspace_id: Option<Uuid>,
) -> sqlx::Result<Vec<LiveSession>> {
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT w.id AS workspace_id, w.name, w.root_path, s.session_key,
                s.claude_session_id, s.pid
         FROM workspace_agent_sessions s JOIN workspaces w ON w.id = s.workspace_id
         WHERE w.status = 'active' AND s.ended_at IS NULL
           AND ($1::uuid IS NULL OR w.id = $1)
         ORDER BY w.name, w.id, s.first_seen_at",
    )
    .bind(workspace_id)
    .fetch_all(db)
    .await?;
    let live: Vec<Row> = rows.into_iter().filter(|r| pid_is_alive(r.pid)).collect();
    if live.is_empty() {
        return Ok(Vec::new());
    }
    let blocked_keys: HashSet<String> = sqlx::query_scalar(
        "SELECT DISTINCT session_key FROM attention_items
         WHERE source = $1 AND kind = $2 AND status = $3 AND session_key IS NOT NULL",
    )
    .bind(AttentionSource::ClaudeHook)
    .bind(AttentionKind::Permission)
    .bind(AttentionStatus::Pending)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect();
    let blocked_keys = &blocked_keys;
    Ok(stream::iter(live)
        .map(|row| async move {
            let context =
                read_context_use(&state.claude_home, &row.root_path, &row.claude_session_id).await;
            let reported = state
                .activity
                .sessions
                .snapshot(&row.session_key, &row.claude_session_id);
            let context_tokens = context.as_ref().and_then(|c| c.tokens);
            // After a switch the transcript names the old model until the next
            // reply, so a hook's comes first. The one it started with is last,
            // since it may have switched since.
            let model = reported
                .as_ref()
                .and_then(|s| s.model.clone())
                .or(context.map(|c| clip_label(&c.model)))
                .or_else(|| reported.as_ref().and_then(|s| s.start_model.clone()));
            LiveSession {
                blocked: blocked_keys.contains(&row.session_key),
                workspace_id: row.workspace_id,
                workspace_name: row.name,
                session_key: row.session_key,
                claude_session_id: row.claude_session_id,
                model,
                context_tokens,
                context_window: reported.as_ref().and_then(|s| s.context_window),
                work: reported.as_ref().and_then(|s| s.work),
                last_action: reported.as_ref().and_then(|s| s.last_action.clone()),
                subagents: reported.map(|s| s.subagents).unwrap_or_default(),
            }
        })
        .buffered(READS_AT_ONCE)
        .collect()
        .await)
}
