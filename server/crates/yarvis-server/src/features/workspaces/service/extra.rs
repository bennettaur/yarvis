//! `add_worktree`: another worktree of one of a workspace's repos, beside its
//! own, with the workspace's sandbox widened to that worktree and branch only.

use std::path::{Path, PathBuf};

use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::{
    GitRunOptions, GitRunner, NewWorktreeBranch, add_worktree_without_hooks, delete_branch,
    fetch_remote, list_local_branches, list_remote_branches,
};

use super::remote::assert_safe_branch_name;
use super::session_side::write_claude_settings;
use super::{
    WorkspaceDetail, WorkspaceError, WorkspaceRepoDetail, WorkspaceRepoStatus, WorkspaceStatus,
    find_ready_repo, get_workspace, ready_repo_folders,
};
use crate::AppState;
use crate::features::workspaces::extra_worktree::{
    AddExtraWorktreeInput, AddExtraWorktreeResult, WorktreeRefusal, branch_collision,
    is_reserved_branch_name,
};
use crate::features::workspaces::sandbox_paths::{is_safe_branch, resolve_admin_name};

/// Why `add_extra_worktree` didn't add one. A refusal is written for the agent
/// that asked; a failure is git or the database going wrong.
#[derive(Debug, thiserror::Error)]
pub enum ExtraWorktreeError {
    #[error(transparent)]
    Refused(#[from] WorktreeRefusal),
    #[error(transparent)]
    Failed(#[from] WorkspaceError),
}

impl From<sqlx::Error> for ExtraWorktreeError {
    fn from(e: sqlx::Error) -> Self {
        Self::Failed(e.into())
    }
}

impl From<yarvis_git::GitError> for ExtraWorktreeError {
    fn from(e: yarvis_git::GitError) -> Self {
        Self::Failed(e.into())
    }
}

fn refuse<T>(message: impl Into<String>) -> Result<T, ExtraWorktreeError> {
    Err(WorktreeRefusal::new(message).into())
}

/// Adds a worktree for another branch of one of the workspace's repos, at
/// `<workspace>/<folder>-<branch>`, and grants the workspace's sandbox that
/// worktree and branch. Agents ask for this over MCP: inside the sandbox they
/// can't create a worktree, since that writes to the clone's shared `.git`.
///
/// The branch must not be in the clone yet, in any case. Checking out one that
/// is would grant the sandbox a branch that may be another workspace's, or the
/// base branch the user merges into. A remote branch is fine, unless an active
/// workspace on the repo works on it or stacks on it.
///
/// The worktree is checked out in a staging folder the sandbox can't write,
/// then renamed into the workspace. The agent can write the workspace folder,
/// so a checkout straight into it could follow a symlink the agent planted; a
/// rename refuses a symlink, or anything but an empty folder, in its way.
pub async fn add_extra_worktree(
    state: &AppState,
    workspace_id: Uuid,
    input: AddExtraWorktreeInput,
) -> Result<AddExtraWorktreeResult, ExtraWorktreeError> {
    let db = state.db.pool().map_err(WorkspaceError::from)?;
    let Some(detail) = get_workspace(db, workspace_id).await? else {
        return refuse("workspace not found");
    };
    assert_open_for_worktrees(state, &detail)?;
    let Some(workspace_repo) = find_ready_repo(&detail, &input.repo) else {
        return refuse(format!(
            "no ready repo \"{}\" in this workspace (repos: {})",
            input.repo,
            ready_repo_folders(&detail)
        ));
    };

    let branch = input.branch.trim().to_string();
    assert_usable_branch(&branch, "branch")?;
    if is_reserved_branch_name(&branch) {
        return refuse(format!(
            "{branch} can't be used as a branch name here; pick another"
        ));
    }
    let base = input
        .base
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_string);
    if let Some(base) = &base {
        assert_usable_branch(base, "base")?;
    }

    let folder = format!("{}-{}", workspace_repo.folder(), branch.replace('/', "-"));
    let path = format!("{}/{folder}", detail.root_path);
    let clone = PathBuf::from(&workspace_repo.repo.primary_clone_path);
    let ws = &state.workspaces;
    let git = ws.git();

    let _lock = ws
        .repo_locks()
        .lock(&workspace_repo.repo_id.to_string())
        .await;
    // Again under the lock: an archive or provision run that started since the
    // read above would tear down or rewrite what this adds.
    let Some(current) = get_workspace(db, workspace_id).await? else {
        return refuse("workspace not found");
    };
    assert_open_for_worktrees(state, &current)?;
    // An archive or a failed provision run moves the repo off `ready`.
    let repo_status = current
        .repos
        .iter()
        .find(|r| r.id == workspace_repo.id)
        .map(|r| r.status);
    if repo_status != Some(WorkspaceRepoStatus::Ready) {
        return refuse(format!("{} is no longer ready", workspace_repo.folder()));
    }
    fetch_remote(git, &clone).await?;
    let (local, remote, taken) = tokio::try_join!(
        async { Ok::<_, ExtraWorktreeError>(list_local_branches(git, &clone).await?) },
        async { Ok(list_remote_branches(git, &clone).await?) },
        async { Ok(branches_in_use(db, workspace_repo).await?) },
    )?;
    if let Some(collision) = branch_collision(&branch, local.iter().chain(taken.iter())) {
        return refuse(format!(
            "{branch} collides with the existing branch {collision}; pick a new name"
        ));
    }
    let on_remote = remote
        .iter()
        .find(|r| r.to_lowercase() == branch.to_lowercase())
        .cloned();
    if let Some(on_remote) = on_remote.as_ref().filter(|r| **r != branch) {
        return refuse(format!(
            "the remote has {on_remote}; use that exact name to check it out"
        ));
    }
    // `stack` beside a remote `stack/two` makes `refs/remotes/origin/stack` a
    // folder, and the sandbox grant for that path would then cover every ref in
    // it. The exact name is left out: checking it out is allowed.
    if let Some(colliding) = branch_collision(&branch, remote.iter().filter(|r| **r != branch)) {
        return refuse(format!(
            "{branch} collides with the remote branch {colliding}; pick a new name"
        ));
    }
    if on_remote.is_some() && base.is_some() {
        return refuse(format!(
            "{branch} is already on the remote; leave out base to check it out"
        ));
    }
    let start_point = on_remote
        .clone()
        .or(base)
        .unwrap_or_else(|| workspace_repo.base_branch.clone());
    if !remote.contains(&start_point) {
        return refuse(format!("no remote branch {start_point} to start from"));
    }
    if path_taken(Path::new(&path)) {
        return refuse(format!("{path} already exists"));
    }

    // Beside the workspace folders, where the sandbox can't write. A dot-name
    // can't be a workspace's: slugs are letters, digits and dashes.
    let parent = Path::new(&detail.root_path)
        .parent()
        .unwrap_or_else(|| Path::new("/"));
    let staging = tempfile::Builder::new()
        .prefix(".worktree-staging-")
        .tempdir_in(parent)
        .map_err(|e| WorkspaceError::invalid(e.to_string()))?;
    let staged_path = staging.path().join(&folder);
    add_worktree_without_hooks(
        git,
        &clone,
        &staged_path,
        NewWorktreeBranch {
            branch: &branch,
            start_point: &start_point,
            track: on_remote.is_some(),
        },
    )
    .await?;
    let recorded = async {
        move_staged_worktree(&clone, &staged_path, Path::new(&path))?;
        sqlx::query(
            "INSERT INTO workspace_extra_worktrees (workspace_repo_id, branch, worktree_path)
             VALUES ($1, $2, $3)
             ON CONFLICT (workspace_repo_id, worktree_path)
             DO UPDATE SET branch = EXCLUDED.branch, created_at = now()",
        )
        .bind(workspace_repo.id)
        .bind(&branch)
        .bind(&path)
        .execute(db)
        .await
        .map_err(|e| e.to_string())?;
        Ok::<_, String>(())
    }
    .await;
    if let Err(e) = recorded {
        undo_worktree(git, &clone, &branch, &staged_path, Path::new(&path)).await;
        return Err(WorkspaceError::invalid(e).into());
    }
    drop(staging);

    if let Some(after) = get_workspace(db, workspace_id).await? {
        write_claude_settings(&after);
    }
    Ok(AddExtraWorktreeResult {
        path,
        branch,
        started_from: format!("origin/{start_point}"),
        note: locked_builder_note(state, workspace_id).await,
    })
}

/// A locked builder's sandbox settings are fixed when its session starts,
/// since Claude Code never reads its settings file again, and every start
/// builds them afresh from the workspace's rows. So the git grants for a new
/// worktree reach it only on its next start.
async fn locked_builder_note(state: &AppState, workspace_id: Uuid) -> Option<String> {
    use crate::features::factory::app_identity::{BuilderKind, workspace_builder_kind};
    let kind = match workspace_builder_kind(&state.db, workspace_id).await {
        Ok(kind) => kind,
        Err(e) => {
            tracing::warn!("[workspaces] couldn't tell whether the builder is locked: {e}");
            return None;
        }
    };
    (kind == BuilderKind::Locked).then(|| {
        "This workspace's builder is locked, and its sandbox is set when its session \
         starts. You can edit files in the new worktree now, but git can commit there \
         only after the session restarts."
            .to_string()
    })
}

fn assert_open_for_worktrees(
    state: &AppState,
    detail: &WorkspaceDetail,
) -> Result<(), WorktreeRefusal> {
    // A container build's code is in its container: a worktree on the host
    // would check its branch out on this Mac, unseen and never removed.
    if detail.workspace.code_in_container {
        return Err(WorktreeRefusal::new(
            "this build's code lives in its container, not on this Mac",
        ));
    }
    if detail.status != WorkspaceStatus::Active {
        return Err(WorktreeRefusal::new(format!(
            "the workspace is {}, not active",
            detail.status.as_str()
        )));
    }
    if state.workspaces.is_provisioning(detail.id) {
        return Err(WorktreeRefusal::new(
            "provisioning is still running for this workspace",
        ));
    }
    Ok(())
}

/// True when anything, a dangling symlink included, is already at `path`.
fn path_taken(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Renames a worktree checked out at `staged` to `path`, and points its admin
/// directory at the new place. Git's own `worktree move` isn't used: it moves
/// into a directory found at the destination, and would follow a symlink there.
fn move_staged_worktree(clone: &Path, staged: &Path, path: &Path) -> Result<(), String> {
    let admin = resolve_admin_name(clone, staged)
        .ok_or_else(|| format!("git registered no worktree at {}", staged.display()))?;
    std::fs::rename(staged, path).map_err(|e| e.to_string())?;
    std::fs::write(
        clone
            .join(".git")
            .join("worktrees")
            .join(admin)
            .join("gitdir"),
        format!("{}/.git\n", path.display()),
    )
    .map_err(|e| e.to_string())
}

/// Best-effort removal of a worktree that was added but couldn't be recorded.
///
/// Before the move, git removes it at the staging path, which the agent can't
/// write. After the move, the agent may have replaced `path` with a symlink to
/// another worktree of the clone, and `git worktree remove` would follow it.
/// So the folder is deleted directly, which removes a symlink rather than its
/// target, and the stale registration is pruned.
async fn undo_worktree(
    git: &dyn GitRunner,
    clone: &Path,
    branch: &str,
    staged: &Path,
    path: &Path,
) {
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    if staged.exists() {
        let staged = staged.to_string_lossy();
        let _ = git
            .run(
                args(&["worktree", "remove", "--force", &staged]),
                GitRunOptions::in_dir(clone),
            )
            .await;
    } else if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir_all(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
    let _ = git
        .run(args(&["worktree", "prune"]), GitRunOptions::in_dir(clone))
        .await;
    if let Err(e) = delete_branch(git, clone, branch, None).await {
        tracing::warn!("[workspaces] couldn't delete branch {branch} after a failed add: {e}");
    }
}

/// The branches active workspaces on this repo work on or stack on, the
/// branches other active workspaces added with `add_worktree`, and the repo's
/// default branch. They can be on the remote alone, or gone from the clone
/// while their row stays, so the clone's own branch list misses them.
pub(super) async fn branches_in_use(
    db: &PgPool,
    workspace_repo: &WorkspaceRepoDetail,
) -> sqlx::Result<Vec<String>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT wr.branch, wr.base_branch
         FROM workspace_repos wr JOIN workspaces w ON w.id = wr.workspace_id
         WHERE wr.repo_id = $1 AND w.status <> 'archived'",
    )
    .bind(workspace_repo.repo_id)
    .fetch_all(db)
    .await?;
    let extra: Vec<String> = sqlx::query_scalar(
        "SELECT e.branch
         FROM workspace_extra_worktrees e
         JOIN workspace_repos wr ON wr.id = e.workspace_repo_id
         JOIN workspaces w ON w.id = wr.workspace_id
         WHERE wr.repo_id = $1 AND w.status <> 'archived' AND wr.id <> $2",
    )
    .bind(workspace_repo.repo_id)
    .bind(workspace_repo.id)
    .fetch_all(db)
    .await?;
    let mut names: Vec<String> = rows.into_iter().flat_map(|(b, base)| [b, base]).collect();
    names.extend(extra);
    names.extend(workspace_repo.repo.default_branch.clone());
    Ok(names)
}

/// Refuses a name git could misread, or one the sandbox grant can't express as a path.
fn assert_usable_branch(branch: &str, label: &str) -> Result<(), WorktreeRefusal> {
    if assert_safe_branch_name(branch).is_err() {
        return Err(WorktreeRefusal::new(format!(
            "unsupported {label} name: {branch}"
        )));
    }
    if !is_safe_branch(branch) {
        return Err(WorktreeRefusal::new(format!(
            "unsupported {label} name: {branch} (use letters, digits, \".\", \"_\", \"-\" and \"/\")"
        )));
    }
    Ok(())
}
