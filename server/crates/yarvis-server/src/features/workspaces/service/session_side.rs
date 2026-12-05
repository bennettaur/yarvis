//! The calls this service makes into the session-side workspace modules
//! (claude_assets, claude_settings, mcp_config, integrity, agent_sessions,
//! claude_session, review_comments, sandbox_paths, worktrees). Kept in one
//! place so the contract with them is easy to read; each adapts the service's
//! types to what the module takes.

use std::path::{Path, PathBuf};

use uuid::Uuid;
use yarvis_git::GitRunner;

use super::WorkspaceDetail;
use crate::AppState;
use crate::features::workspaces::claude_settings::{
    ExtraWorktreeForSettings, RepoForSettings, WorkspaceForSettings,
};
use crate::features::workspaces::{
    claude_session, claude_settings, integrity, mcp_config, worktrees,
};

pub use crate::features::workspaces::agent_sessions::{
    ARCHIVED_END_REASON, end_workspace_agent_sessions,
};
pub use crate::features::workspaces::claude_assets::{sync_claude_assets, user_claude_entries};
pub use crate::features::workspaces::integrity::{
    IntegrityFinding, check_before_write, describe_findings,
};
pub use crate::features::workspaces::review_comments::delete_workspace_review_comments;
pub use crate::features::workspaces::sandbox_paths::{is_safe_branch, resolve_admin_name};

/// The workspace root's `.claude/settings.json`, with the sandbox grants for
/// its worktrees.
pub fn write_claude_settings(detail: &WorkspaceDetail) {
    claude_settings::write_claude_settings(&settings_view(detail));
}

fn settings_view(detail: &WorkspaceDetail) -> WorkspaceForSettings {
    WorkspaceForSettings {
        id: detail.id.to_string(),
        root_path: PathBuf::from(&detail.root_path),
        repos: detail
            .repos
            .iter()
            .map(|wr| RepoForSettings {
                status: wr.status.as_str().to_string(),
                branch: wr.branch.clone(),
                worktree_path: PathBuf::from(&wr.worktree_path),
                primary_clone_path: PathBuf::from(&wr.repo.primary_clone_path),
                extra_worktrees: wr
                    .extra_worktrees
                    .iter()
                    .map(|extra| ExtraWorktreeForSettings {
                        branch: extra.branch.clone(),
                        worktree_path: PathBuf::from(&extra.worktree_path),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// The workspace root's `.mcp.json`. The channel relay goes in only while
/// channel messaging is on.
pub fn write_mcp_config(root: &Path, workspace_id: Uuid, channel_messaging: bool) {
    let relay = if channel_messaging {
        match mcp_config::current_relay_command() {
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

/// Integrity findings for one repo's clone and the given worktrees. For the
/// checkpoints that only report: a check that can't run is logged and finds
/// nothing, while [`check_before_write`] fails closed.
pub async fn check_repo_integrity(
    git: &dyn GitRunner,
    clone: &Path,
    worktrees: &[PathBuf],
) -> Vec<IntegrityFinding> {
    let mut findings = Vec::new();
    for worktree in worktrees {
        match integrity::check_repo_integrity(git, clone, worktree, false).await {
            Ok(found) => findings.extend(found),
            Err(e) => tracing::error!(
                "[workspaces] git integrity check could not run for {}: {e}",
                worktree.display()
            ),
        }
    }
    findings
}

/// The worktrees git lists for the clone inside the workspace folder, other
/// than the repo's own.
pub async fn extra_worktrees(
    git: &dyn GitRunner,
    clone: &Path,
    root: &Path,
    own: &Path,
) -> Result<Vec<PathBuf>, yarvis_git::GitError> {
    worktrees::extra_worktrees(git, clone, root, own).await
}

/// Closes the session's registration, then kills it through the core.
/// Best-effort: a failure is logged, since archiving goes on either way.
pub async fn stop_claude_session(state: &AppState, workspace_id: Uuid) {
    if let Err(e) = claude_session::stop_claude_session(state, workspace_id).await {
        tracing::error!("[workspaces] could not stop the agent session for {workspace_id}: {e}");
    }
}

/// `issues::close::create_issue_closer`: closes a linked issue on its tracker
/// with the configured credentials.
pub fn issue_closer_for(_state: &AppState) -> super::IssueCloser {
    std::sync::Arc::new(|_issue| {
        Box::pin(async { unimplemented!("issues::close: create_issue_closer") })
    })
}
