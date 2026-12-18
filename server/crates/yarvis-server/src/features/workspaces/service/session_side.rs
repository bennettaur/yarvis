//! Adapters from this service's types to the session-side workspace modules
//! (claude_settings, mcp_config, claude_session, issues::close), whose inputs
//! are shaped for their own callers.

use std::path::Path;
use std::sync::Arc;

use uuid::Uuid;

use super::{IssueCloser, WorkspaceDetail};
use crate::AppState;
use crate::features::issues::close::{LinkedIssue, close_issue};
use crate::features::workspaces::claude_session;
use crate::features::workspaces::claude_settings::{
    self, ExtraWorktreeForSettings, RepoForSettings, WorkspaceForSettings,
};
use crate::features::workspaces::mcp_config::{self, current_relay_command};

/// (Re)writes the workspace root's `.claude/settings.json`, with the sandbox
/// grants for its worktrees.
pub fn write_claude_settings(detail: &WorkspaceDetail) {
    // A container build has no host session: settings here would grant a
    // sandbox for worktrees it doesn't have.
    if detail.workspace.code_in_container {
        tracing::warn!(
            "[workspaces] not writing host settings for container build {}",
            detail.id
        );
        return;
    }
    claude_settings::write_claude_settings(&settings_view(detail));
}

pub(crate) fn settings_view(detail: &WorkspaceDetail) -> WorkspaceForSettings {
    WorkspaceForSettings {
        id: detail.id.to_string(),
        root_path: detail.root_path.clone().into(),
        repos: detail
            .repos
            .iter()
            .map(|wr| RepoForSettings {
                status: wr.status.as_str().to_string(),
                branch: wr.branch.clone(),
                worktree_path: wr.worktree_path.clone().into(),
                primary_clone_path: wr.repo.primary_clone_path.clone().into(),
                extra_worktrees: wr
                    .extra_worktrees
                    .iter()
                    .map(|e| ExtraWorktreeForSettings {
                        branch: e.branch.clone(),
                        worktree_path: e.worktree_path.clone().into(),
                    })
                    .collect(),
            })
            .collect(),
        denied_tools: detail.denied_tools.clone(),
    }
}

/// (Re)writes the workspace root's `.mcp.json`. The channel relay is added
/// only while channel messaging is on.
pub fn write_mcp_config(detail: &WorkspaceDetail, channel_messaging: bool) {
    if detail.workspace.code_in_container {
        tracing::warn!(
            "[workspaces] not writing .mcp.json for container build {}",
            detail.id
        );
        return;
    }
    let (root, workspace_id) = (Path::new(&detail.root_path), detail.id);
    let relay = if channel_messaging {
        match current_relay_command() {
            Ok(relay) => Some(relay),
            Err(e) => {
                tracing::error!("[workspaces] can't name the channel relay's binary: {e}");
                None
            }
        }
    } else {
        None
    };
    mcp_config::write_mcp_config(root, &workspace_id.to_string(), relay.as_ref());
}

/// Points the channel relay in each open workspace's `.mcp.json` at this
/// server, for files an earlier release wrote (or this server at another
/// path), and drops it where channel messaging is off. Runs before
/// sessions resume, since a resumed session reads the file as it starts.
pub async fn refresh_channel_relays(state: &AppState) -> Result<usize, String> {
    let relay = if crate::features::channel::channel_messaging_enabled(state) {
        Some(current_relay_command().map_err(|e| e.to_string())?)
    } else {
        None
    };
    let pool = state.db.pool().map_err(|e| e.to_string())?;
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, root_path FROM workspaces WHERE archived_at IS NULL AND NOT code_in_container",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        rows.iter()
            .filter(|(id, root)| {
                mcp_config::refresh_channel_relay(Path::new(root), &id.to_string(), relay.as_ref())
            })
            .count()
    })
    .await
    .map_err(|e| e.to_string())
}

/// Closes the session's registration, then kills it through the core.
/// Best-effort: a failure is logged, since archiving goes on either way.
pub async fn stop_claude_session(state: &AppState, workspace_id: Uuid) {
    if let Err(e) = claude_session::stop_claude_session(state, workspace_id).await {
        tracing::error!("[workspaces] could not stop the agent session for {workspace_id}: {e}");
    }
}

/// Closes a linked issue on its tracker with the configured credentials.
pub fn issue_closer_for(state: &AppState) -> IssueCloser {
    let state = state.clone();
    Arc::new(move |issue| {
        let state = state.clone();
        Box::pin(async move {
            close_issue(
                &state,
                &LinkedIssue {
                    provider: &issue.provider,
                    source_key: &issue.source_key,
                    external_id: &issue.external_id,
                },
            )
            .await
        })
    })
}
