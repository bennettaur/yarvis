//! Ported from `sidecar/src/workspaces/stack.ts`.

use std::path::Path;

use serde_json::Value;
use uuid::Uuid;
use yarvis_forge::types::pr::MergeMethod;

use super::service::WorkspaceResult;
use crate::AppState;

/// The stacked pull requests a workspace repo's branch belongs to, as the
/// right column's Stack tab reads it: `{ stack, ghStackError, prStackError }`.
/// `worktree` picks one of the repo's other worktrees; the primary one when
/// `None`. Errors carry the message the routes map by text ("not found" 404,
/// "being archived" 409, else 400).
pub async fn workspace_repo_stack(
    _state: &AppState,
    _workspace_id: Uuid,
    _workspace_repo_id: Uuid,
    _worktree: Option<&Path>,
) -> WorkspaceResult<Value> {
    unimplemented!("stack: workspace_repo_stack")
}

/// Merges the stack up to and including `up_to`, refusing unless a fresh read
/// gives the same plan as `expected`, the layers the user confirmed.
/// Answers `{ merged, output }`.
pub async fn merge_workspace_repo_stack(
    _state: &AppState,
    _workspace_id: Uuid,
    _workspace_repo_id: Uuid,
    _up_to: i64,
    _expected: &[i64],
    _method: Option<MergeMethod>,
    _worktree: Option<&Path>,
) -> WorkspaceResult<Value> {
    unimplemented!("stack: merge_workspace_repo_stack")
}
