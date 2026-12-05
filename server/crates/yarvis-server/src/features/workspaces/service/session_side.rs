//! Adapters from this service's types to the session-side workspace modules
//! (claude_settings, mcp_config, issues::close), whose inputs are shaped for
//! their own callers.

use std::path::Path;
use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use super::{IssueCloser, WorkspaceDetail};
use crate::AppState;
use crate::features::issues::close::{LinkedIssue, close_issue};
use crate::features::workspaces::claude_settings::{
    self, ExtraWorktreeForSettings, RepoForSettings, WorkspaceForSettings,
};
use crate::features::workspaces::mcp_config::{self, current_relay_command};

/// (Re)writes the workspace root's `.claude/settings.json`, with the sandbox
/// grants for its worktrees.
pub fn write_claude_settings(detail: &WorkspaceDetail) {
    claude_settings::write_claude_settings(&settings_view(detail));
}

fn settings_view(detail: &WorkspaceDetail) -> WorkspaceForSettings {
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
    }
}

/// (Re)writes the workspace root's `.mcp.json`. The channel relay is added
/// only while channel messaging is on.
pub fn write_mcp_config(root: &Path, workspace_id: Uuid, channel_messaging: bool) {
    let relay = if channel_messaging {
        match current_relay_command() {
            Ok(relay) => Some(relay),
            Err(e) => {
                tracing::error!("[workspaces] can't name the channel relay: {e}");
                None
            }
        }
    } else {
        None
    };
    mcp_config::write_mcp_config(root, &workspace_id.to_string(), relay.as_ref());
}

/// `claude_session::stop_claude_session`: closes the session's registration,
/// then kills it through the core.
pub async fn stop_claude_session(_state: &AppState, _workspace_id: Uuid) {
    unimplemented!("claude_session: stop_claude_session")
}

/// `review_comments::delete_workspace_review_comments`.
pub async fn delete_workspace_review_comments(
    _db: &PgPool,
    _workspace_id: Uuid,
) -> sqlx::Result<()> {
    unimplemented!("review_comments: delete_workspace_review_comments")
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
