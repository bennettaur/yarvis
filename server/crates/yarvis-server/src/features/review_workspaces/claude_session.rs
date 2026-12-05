//! An interactive Claude Code session for a review workspace, for asking
//! questions about its PRs. One session covers every PR checked out in the
//! workspace, so it can answer across a stack. The user drives it in a tab;
//! the core owns the PTY.
//!
//! The user drives the session, so their own Claude Code config loads: their
//! settings, skills, plugins, hooks and MCP servers. The checkouts are code
//! the PRs' authors wrote, so the repos' own skills and CLAUDE.md load only
//! when the user ticks the workspace's option for it. Whatever loads, the
//! session can't edit files, since its job is answering questions, and Bash
//! runs in the review runs' sandbox: no network, no writes to the checkouts,
//! and the home folder's credentials unreadable. The core picks the setting
//! sources and adds a guardrail prompt when it builds the launch line
//! (`spawn_review_claude_session` in `pty/review.rs`).
//!
//! The launch line is typed into the user's login shell, whose hooks (mise,
//! direnv, a dotenv plugin) act on the folder it starts in and that folder's
//! parents. So the shell starts in a folder of Yarvis's own, emptied before
//! every start, and the checkouts reach the session as additional
//! directories.
//! Ported from `sidecar/src/reviewWorkspaces/claudeSession.ts`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::service::{
    ReviewResult, ReviewWorkspaceError, WORKSPACE_ACTIVE, assert_worktree_in_workspace,
    get_review_workspace, ref_dom_key, review_clone_path, review_session_folder,
    review_workspace_dir, safe_message,
};
use crate::AppState;
use crate::features::core::{Core, CoreError, SpawnReviewSession};

/// The most checkouts one session reads; matches `MAX_REVIEW_DIRS` in
/// `pty/review.rs`.
pub const MAX_SESSION_PRS: usize = 20;

/// The edit tools, which a session that answers questions never needs.
const DENIED_TOOLS: [&str; 3] = ["Write", "Edit", "NotebookEdit"];

/// Settings only an unattended run needs; the user's own hooks, memory and
/// plugins work in a session they drive.
const UNATTENDED_ONLY: [&str; 3] = ["disableAllHooks", "autoMemoryEnabled", "enabledPlugins"];

/// The settings a review session runs with, on top of the user's own: the
/// review runs' denies and sandbox, minus edits, and without what only an
/// unattended run needs.
///
/// Sandboxed commands can't write to any checkout, so one PR's code can't
/// change another's, which a later setup run would execute. Nor to the clones
/// the checkouts share a `.git` with, whose hooks and config the server's own
/// git runs. Nor to the session's own folder, which the next session's shell
/// opens in, nor to the review workspace's folder, where the core writes the
/// session's settings and prompt.
pub fn review_session_settings(
    home: &Path,
    session_folder: &str,
    workspace_folder: &str,
    checkouts: &[String],
    clones: &[String],
) -> Value {
    let mut settings = yarvis_agent_cli::args::locked_down_settings(home);
    let object = settings
        .as_object_mut()
        .expect("locked-down settings are an object");
    for key in UNATTENDED_ONLY {
        object.remove(key);
    }
    if let Some(deny) = object
        .get_mut("permissions")
        .and_then(|p| p.get_mut("deny"))
        .and_then(Value::as_array_mut)
    {
        deny.extend(DENIED_TOOLS.iter().map(|t| json!(t)));
    }
    let deny_write: Vec<&str> = [session_folder, workspace_folder]
        .into_iter()
        .chain(checkouts.iter().map(String::as_str))
        .chain(clones.iter().map(String::as_str))
        .collect();
    if let Some(filesystem) = object
        .get_mut("sandbox")
        .and_then(|s| s.get_mut("filesystem"))
        .and_then(Value::as_object_mut)
    {
        filesystem.insert("denyWrite".into(), json!(deny_write));
    }
    settings
}

/// The folder a workspace's session starts in, emptied first. The session's
/// sandboxed commands can't write there, but anything else that did (a
/// `mise.toml`, an `.envrc`) is removed before the next shell starts in it.
/// It keeps its path, since Claude Code remembers folder trust by path.
fn fresh_session_folder(root: &Path, workspace_id: Uuid) -> ReviewResult<PathBuf> {
    let io = |e: std::io::Error| ReviewWorkspaceError::internal(e);
    let real = review_session_folder(&std::fs::canonicalize(root).map_err(io)?, workspace_id);
    let dir = review_session_folder(root, workspace_id);
    if let Some(parent) = dir.parent() {
        create_private_dir_all(parent).map_err(io)?;
    }
    // A link in its place would send the shell somewhere else.
    if std::fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
        std::fs::remove_file(&dir).map_err(io)?;
    }
    create_private_dir_all(&dir).map_err(io)?;
    // Checked again before anything is removed: a link swapped in for either
    // folder would point the emptying below at whatever it names.
    if std::fs::canonicalize(&dir).map_err(io)? != real {
        return Err(ReviewWorkspaceError::conflict(format!(
            "{} is a link or under one; remove it so Ask Claude can start",
            dir.display()
        )));
    }
    for entry in std::fs::read_dir(&real).map_err(io)? {
        let path = entry.map_err(io)?.path();
        let removed = if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match removed {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io(e)),
            _ => {}
        }
    }
    Ok(real)
}

fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

/// How the session reaches the core. Behind a trait so tests can see what is
/// spawned and killed without a PTY.
#[async_trait]
pub trait ReviewClaudeDeps: Send + Sync {
    async fn spawn(&self, request: SpawnReviewSession) -> Result<(), CoreError>;
    async fn kill(&self, workspace_id: &str) -> Result<(), CoreError>;
}

struct CoreClaudeDeps {
    state: AppState,
}

#[async_trait]
impl ReviewClaudeDeps for CoreClaudeDeps {
    async fn spawn(&self, request: SpawnReviewSession) -> Result<(), CoreError> {
        Core::new(&self.state).spawn_review_session(request).await
    }

    async fn kill(&self, workspace_id: &str) -> Result<(), CoreError> {
        Core::new(&self.state)
            .kill_review_session(workspace_id)
            .await
    }
}

/// A test's session launcher, else the core.
pub fn review_claude_deps(state: &AppState) -> Arc<dyn ReviewClaudeDeps> {
    match &state.review_workspaces.claude_deps {
        Some(deps) => deps.clone(),
        None => Arc::new(CoreClaudeDeps {
            state: state.clone(),
        }),
    }
}

#[derive(Debug, Clone, Default)]
pub struct StartOptions {
    /// Saves whether the workspace's sessions load the repos' own skills and
    /// CLAUDE.md. Left out, the saved choice is used. A running session keeps
    /// the config it started with, so the caller ends it first to apply this.
    pub load_repo_config: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedSession {
    /// Whether a session started now loads the repos' own config.
    pub load_repo_config: bool,
}

/// Starts the workspace's session over every PR whose checkout is ready. If a
/// session is already running, the core keeps it and ignores this start; the
/// session folder is still emptied first, which is safe because a running
/// session can't write to it and reads its settings from elsewhere. A PR
/// checked out later joins on the next start. Runs under the workspace's
/// lock, so it can't start a session between a removal ending the old one and
/// deleting a checkout.
pub async fn start_review_claude_session(
    state: &AppState,
    workspace_id: Uuid,
    options: StartOptions,
) -> ReviewResult<StartedSession> {
    let _guard = state
        .review_workspaces
        .workspace_lock
        .lock(&workspace_id.to_string())
        .await;
    start_locked(state, workspace_id, options).await
}

async fn start_locked(
    state: &AppState,
    workspace_id: Uuid,
    options: StartOptions,
) -> ReviewResult<StartedSession> {
    let db = state.db.pool()?;
    let root = state.workspaces.root();
    let ws = get_review_workspace(db, workspace_id)
        .await?
        .ok_or_else(|| ReviewWorkspaceError::not_found("review workspace not found"))?;
    if ws.workspace.status != WORKSPACE_ACTIVE {
        return Err(ReviewWorkspaceError::conflict(format!(
            "review workspace is {}",
            ws.workspace.status
        )));
    }
    let load_repo_config = options
        .load_repo_config
        .unwrap_or(ws.workspace.ask_claude_repo_config);
    if load_repo_config != ws.workspace.ask_claude_repo_config {
        sqlx::query(
            "UPDATE review_workspaces SET ask_claude_repo_config = $2, updated_at = now() \
             WHERE id = $1",
        )
        .bind(workspace_id)
        .bind(load_repo_config)
        .execute(db)
        .await?;
    }
    let ready: Vec<_> = ws.prs.iter().filter(|pr| pr.is_checked_out()).collect();
    if ready.is_empty() {
        return Err(ReviewWorkspaceError::conflict(
            "no pull request in this workspace is checked out yet",
        ));
    }
    if ready.len() > MAX_SESSION_PRS {
        return Err(ReviewWorkspaceError::conflict(format!(
            "Ask Claude reads at most {MAX_SESSION_PRS} pull requests; this workspace has {}",
            ready.len()
        )));
    }
    for pr in &ready {
        assert_worktree_in_workspace(root, pr)?;
    }

    let cwd = path_text(&fresh_session_folder(root, workspace_id)?);
    // Real paths, as the sandbox compares them, so a linked workspaces folder
    // doesn't leave the write deny naming a path the sandbox never sees.
    let checkouts = ready
        .iter()
        .map(|pr| real_folder(Path::new(&pr.worktree_path)))
        .collect::<ReviewResult<Vec<_>>>()?;
    let mut clones = BTreeSet::new();
    for pr in &ready {
        clones.insert(real_folder(&review_clone_path(root, &pr.pr_ref)?)?);
    }
    let clones: Vec<String> = clones.into_iter().collect();
    // Paths and sanitized ref keys only: titles are the authors' text, and an
    // Azure project or repo name is free text its owner chose.
    let context = format!(
        "The pull requests are checked out at: {}.",
        ready
            .iter()
            .zip(&checkouts)
            .map(|(pr, checkout)| format!("{} in {checkout}", ref_dom_key(&pr.pr_ref)))
            .collect::<Vec<_>>()
            .join("; ")
    );
    let settings = review_session_settings(
        &yarvis_agent_cli::args::home_dir(),
        &cwd,
        &real_folder(&review_workspace_dir(root, workspace_id))?,
        &checkouts,
        &clones,
    );
    let deps = review_claude_deps(state);
    let spawned = deps
        .spawn(SpawnReviewSession {
            workspace_id: workspace_id.to_string(),
            cwd,
            add_dirs: checkouts,
            settings: settings.to_string(),
            context,
            load_repo_config,
        })
        .await;
    if let Err(e) = spawned {
        // A spawn that timed out may still land in the core, after a removal
        // queued behind this start has ended the session, so it's ended while
        // the lock is held. That also ends a session that was already
        // running, which can't be told apart from one that landed late.
        if matches!(e, CoreError::Timeout) {
            let _ = deps.kill(&workspace_id.to_string()).await;
        }
        // The core refuses for reasons the user can act on (the agent isn't
        // Claude Code, too many terminals open), so its message is the answer.
        return Err(ReviewWorkspaceError::bad_gateway(safe_message(&e)));
    }
    Ok(StartedSession { load_repo_config })
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// A checkout or clone's real path; a 409 when it went missing after it was
/// marked ready.
fn real_folder(path: &Path) -> ReviewResult<String> {
    match std::fs::canonicalize(path) {
        Ok(real) => Ok(path_text(&real)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ReviewWorkspaceError::conflict(
            "a pull request's checkout is missing; refresh it and try again",
        )),
        Err(e) => Err(ReviewWorkspaceError::internal(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_review_runs_denies_and_sandbox_without_the_unattended_only_settings() {
        let settings = review_session_settings(
            Path::new("/home/u"),
            "/root/.review-sessions/w",
            "/root/.review/w",
            &["/root/.review/w/a".into()],
            &["/root/.review-repos/github/o/r".into()],
        );
        for key in UNATTENDED_ONLY {
            assert!(settings.get(key).is_none(), "{key} should be left out");
        }
        let deny: Vec<&str> = settings["permissions"]["deny"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for tool in DENIED_TOOLS {
            assert!(deny.contains(&tool), "{tool} should be denied");
        }
        assert!(deny.iter().any(|rule| rule.starts_with("Read(~/")));
        assert_eq!(settings["sandbox"]["enabled"], true);
        assert_eq!(settings["sandbox"]["failIfUnavailable"], true);
        assert_eq!(
            settings["sandbox"]["filesystem"]["denyWrite"],
            json!([
                "/root/.review-sessions/w",
                "/root/.review/w",
                "/root/.review/w/a",
                "/root/.review-repos/github/o/r"
            ])
        );
        assert!(
            settings["sandbox"]["filesystem"]["denyRead"]
                .as_array()
                .is_some_and(|paths| !paths.is_empty())
        );
    }

    #[test]
    fn empties_the_session_folder_but_keeps_its_path() {
        let root = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        let first = fresh_session_folder(root.path(), id).unwrap();
        std::fs::write(first.join(".envrc"), "export X=1").unwrap();
        std::fs::create_dir(first.join("nested")).unwrap();
        let second = fresh_session_folder(root.path(), id).unwrap();
        assert_eq!(first, second);
        assert_eq!(std::fs::read_dir(&second).unwrap().count(), 0);
    }

    #[test]
    fn replaces_a_link_in_place_of_the_session_folder() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::write(elsewhere.path().join("keep"), "mine").unwrap();
        let id = Uuid::new_v4();
        let dir = review_session_folder(root.path(), id);
        std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &dir).unwrap();
        fresh_session_folder(root.path(), id).unwrap();
        assert!(elsewhere.path().join("keep").exists());
        assert!(!std::fs::symlink_metadata(&dir).unwrap().is_symlink());
    }

    #[test]
    fn refuses_a_session_folder_under_a_linked_parent() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4();
        std::fs::create_dir_all(elsewhere.path().join(id.to_string())).unwrap();
        std::fs::write(elsewhere.path().join(id.to_string()).join("keep"), "mine").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.path().join(".review-sessions")).unwrap();
        let err = fresh_session_folder(root.path(), id).unwrap_err();
        assert_eq!(err.status(), Some(axum::http::StatusCode::CONFLICT));
        assert!(elsewhere.path().join(id.to_string()).join("keep").exists());
    }
}
