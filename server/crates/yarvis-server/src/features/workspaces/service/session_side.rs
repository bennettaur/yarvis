//! The calls this service makes into the session-side workspace modules
//! (claude_assets, claude_settings, mcp_config, integrity, agent_sessions,
//! claude_session, review_comments, sandbox_paths, worktrees, files). Kept in
//! one place so the contract with them is easy to read and to swap for their
//! real functions once they land.

use std::path::{Path, PathBuf};

use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::GitRunner;

use super::WorkspaceDetail;
use crate::AppState;

/// The skill and agent entries `claude_assets` copied into a workspace root.
#[derive(Debug, Clone, Default)]
pub struct CopiedAssets {
    pub skills: Vec<String>,
    pub agents: Vec<String>,
}

/// One trace `integrity` found of a session reaching past its sandbox.
#[derive(Debug, Clone, serde::Serialize)]
pub struct IntegrityFinding {
    /// What was found, for the user.
    pub problem: String,
    /// The path or ref it was found at.
    #[serde(rename = "where")]
    pub location: String,
}

/// `claude_assets::sync_claude_assets`: copies each repo's `.claude/skills`
/// and `.claude/agents` into the workspace root.
pub fn sync_claude_assets(_root: &Path, _worktrees: &[PathBuf]) -> CopiedAssets {
    unimplemented!("claude_assets: sync_claude_assets")
}

/// `claude_settings::write_claude_settings`: the workspace root's
/// `.claude/settings.json`, with the sandbox grants for its worktrees.
pub fn write_claude_settings(_detail: &WorkspaceDetail) {
    unimplemented!("claude_settings: write_claude_settings")
}

/// `mcp_config::write_mcp_config`: the workspace root's `.mcp.json`.
pub fn write_mcp_config(_root: &Path, _workspace_id: Uuid, _channel_messaging: bool) {
    unimplemented!("mcp_config: write_mcp_config")
}

/// `integrity::check_repo_integrity` for one repo's clone and worktrees.
pub async fn check_repo_integrity(
    _git: &dyn GitRunner,
    _clone: &Path,
    _worktrees: &[PathBuf],
) -> Vec<IntegrityFinding> {
    unimplemented!("integrity: check_repo_integrity")
}

/// `integrity::check_before_write`: the check run right before a merge or
/// push. Fails closed: a check that can't run reports a finding.
pub async fn check_before_write(
    _git: &dyn GitRunner,
    _clone: &Path,
    _worktree: &Path,
) -> Vec<IntegrityFinding> {
    unimplemented!("integrity: check_before_write")
}

/// `integrity::describe_findings`: the findings as text for the user.
pub fn describe_findings(findings: &[IntegrityFinding]) -> String {
    findings
        .iter()
        .map(|f| format!("{}: {}", f.problem, f.location))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `agent_sessions::end_workspace_agent_sessions`.
pub async fn end_workspace_agent_sessions(
    _db: &PgPool,
    _workspace_id: Uuid,
    _reason: &str,
    _session_key: Option<&str>,
) -> sqlx::Result<()> {
    unimplemented!("agent_sessions: end_workspace_agent_sessions")
}

/// `agent_sessions::ARCHIVED_END_REASON`.
pub const ARCHIVED_END_REASON: &str = "archived";

/// `worktrees::extra_worktrees`: the worktrees git lists for the clone inside
/// the workspace folder, other than the repo's own.
pub async fn extra_worktrees(
    _git: &dyn GitRunner,
    _clone: &Path,
    _root: &Path,
    _own: &Path,
) -> Result<Vec<PathBuf>, yarvis_git::GitError> {
    unimplemented!("worktrees: extra_worktrees")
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

/// `sandbox_paths::resolve_admin_name`: the folder under `<clone>/.git/worktrees`
/// git gave a worktree.
pub fn resolve_admin_name(_clone: &Path, _worktree: &Path) -> Option<String> {
    unimplemented!("sandbox_paths: resolve_admin_name")
}

/// `sandbox_paths::is_safe_branch`: a branch name the sandbox grants may name.
pub fn is_safe_branch(_branch: &str) -> bool {
    unimplemented!("sandbox_paths: is_safe_branch")
}

/// `claude_assets::user_claude_entries`: the entries of a root's `.claude`
/// folder that the user put there, as against what Yarvis copied.
pub fn user_claude_entries(_root: &Path) -> Vec<String> {
    unimplemented!("claude_assets: user_claude_entries")
}

/// `issues::close::create_issue_closer`: closes a linked issue on its tracker
/// with the configured credentials.
pub fn issue_closer_for(_state: &AppState) -> super::IssueCloser {
    std::sync::Arc::new(|_issue| {
        Box::pin(async { unimplemented!("issues::close: create_issue_closer") })
    })
}
