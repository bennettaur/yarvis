//! Filling a repo's env template from 1Password into a workspace's worktree,
//! and taking the file away again.
//!
//! Secrets are read only when the user asks for them through the route here;
//! no agent tool does it. The values go from `op` to the file and nowhere
//! else: not into a log, a row, a response or an error.
//!
//! A file is Yarvis's only while its first line carries the marker on the
//! `workspace_env_files` row. Any other file at the path is left alone.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::Duration;

use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::{GitRunOptions, GitRunner};

use super::env_template::{DEFAULT_ENV_PATH, EnvTemplate};
use super::files::resolve_new_in_worktree;
use super::service::{
    WorkspaceEnvFile, WorkspaceError, WorkspaceRepoStatus, WorkspaceResult, WorkspaceStatus,
    get_repo, get_workspace_repo,
};
use crate::AppState;
use crate::features::jobs::schedule::JobSchedule;
use crate::features::jobs::scheduler::{JobDefinition, JobResult};
use crate::secret_store::onepassword;

/// How every file written here begins; the marker follows.
const HEADER: &str = "# Filled in from 1Password by Yarvis ";
const NOTE: &str = "# Don't commit or edit this file: Yarvis replaces and removes it.\n";

fn header_line(marker: Uuid) -> String {
    format!("{HEADER}{marker}\n")
}

/// Whether a file's bytes are an env file Yarvis filled in, which no view of
/// a worktree may show.
pub fn holds_filled_secrets(bytes: &[u8]) -> bool {
    bytes.starts_with(HEADER.as_bytes())
}

/// The first bytes of the file at `path`, enough for the header line. `None`
/// when nothing is there; a link or a special file reads as someone else's.
fn read_head(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Ok(Some(Vec::new())),
        Err(e) => return Err(e),
    };
    let mut head = Vec::new();
    if file.metadata()?.is_file() {
        file.take(header_line(Uuid::nil()).len() as u64)
            .read_to_end(&mut head)?;
    }
    Ok(Some(head))
}

/// Whether the worktree file a view names is one Yarvis filled in.
pub fn is_filled_env_file(worktree: &Path, path: &str) -> bool {
    resolve_new_in_worktree(worktree, path)
        .ok()
        .and_then(|full| read_head(&full).ok().flatten())
        .is_some_and(|head| holds_filled_secrets(&head))
}

/// Deletes the file at `path` when it carries `marker`. False when another
/// file is there, which stays.
fn remove_marked(worktree: &Path, path: &str, marker: Uuid) -> Result<bool, String> {
    let Ok(full) = resolve_new_in_worktree(worktree, path) else {
        // The worktree or the file's folder is gone, and the file with it.
        return Ok(true);
    };
    match read_head(&full).map_err(|e| format!("could not check {path}: {e}"))? {
        None => Ok(true),
        Some(head) if head == header_line(marker).as_bytes() => std::fs::remove_file(&full)
            .map(|()| true)
            .map_err(|e| format!("could not remove {path}: {e}")),
        Some(_) => Ok(false),
    }
}

/// Creates the file, readable only by the user. Never opens one that exists.
fn write_new(worktree: &Path, path: &str, text: &str) -> Result<(), String> {
    let full = resolve_new_in_worktree(worktree, path).map_err(|e| e.message)?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&full)
        .map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => not_ours(path),
            _ => format!("could not create {path}: {e}"),
        })?;
    if let Err(e) = file.write_all(text.as_bytes()) {
        let _ = std::fs::remove_file(&full);
        return Err(format!("could not write {path}: {e}"));
    }
    Ok(())
}

fn not_ours(path: &str) -> String {
    format!("{path} already exists and Yarvis didn't write it. Move or delete it first")
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> WorkspaceResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| WorkspaceError::invalid(e.to_string()))?
        .map_err(WorkspaceError::Invalid)
}

/// Refuses a path git would let someone commit. A tracked file never counts
/// as ignored, so this refuses those too.
async fn check_ignored(git: &dyn GitRunner, worktree: &Path, path: &str) -> WorkspaceResult<()> {
    let args = ["check-ignore", "-q", "--", path]
        .map(String::from)
        .to_vec();
    let result = git.run(args, GitRunOptions::in_dir(worktree)).await?;
    match result.exit_code {
        0 => Ok(()),
        1 => Err(WorkspaceError::invalid(format!(
            "git doesn't ignore {path} here, so the secrets could be committed. Add it to .gitignore first"
        ))),
        _ => Err(WorkspaceError::invalid(format!(
            "git couldn't check whether {path} is ignored: {}",
            result.stderr.trim()
        ))),
    }
}

async fn env_file_row(db: &PgPool, wr_id: Uuid) -> sqlx::Result<Option<WorkspaceEnvFile>> {
    sqlx::query_as("SELECT * FROM workspace_env_files WHERE workspace_repo_id = $1")
        .bind(wr_id)
        .fetch_optional(db)
        .await
}

/// The workspace repo's worktree path, refused unless the workspace is open
/// and its checkout is on this machine.
async fn ready_worktree(
    db: &PgPool,
    workspace_id: Uuid,
    wr_id: Uuid,
) -> WorkspaceResult<(Uuid, String)> {
    let wr = get_workspace_repo(db, wr_id).await?;
    if wr.workspace_id != workspace_id {
        return Err(WorkspaceError::not_found("workspace repo not found"));
    }
    let (status, in_container): (WorkspaceStatus, bool) =
        sqlx::query_as("SELECT status, code_in_container FROM workspaces WHERE id = $1")
            .bind(workspace_id)
            .fetch_one(db)
            .await?;
    if in_container {
        return Err(WorkspaceError::invalid(
            "this workspace's code is in a container, so there is no worktree to fill",
        ));
    }
    if status != WorkspaceStatus::Active || wr.status != WorkspaceRepoStatus::Ready {
        return Err(WorkspaceError::invalid(
            "the workspace has to be active and the repo ready",
        ));
    }
    Ok((wr.repo_id, wr.worktree_path))
}

/// Reads the repo's template from 1Password and writes its env file into the
/// worktree, replacing the one Yarvis wrote before. A failed read leaves that
/// one in place.
pub async fn fill_env_file(
    state: &AppState,
    workspace_id: Uuid,
    wr_id: Uuid,
) -> WorkspaceResult<WorkspaceEnvFile> {
    let db = state.db.pool()?;
    let (repo_id, worktree) = ready_worktree(db, workspace_id, wr_id).await?;
    let repo = get_repo(db, repo_id)
        .await?
        .ok_or_else(|| WorkspaceError::not_found("repo not found"))?;
    let template = repo
        .env_template
        .as_deref()
        .ok_or_else(|| WorkspaceError::invalid("this repo has no env template"))?;
    let template = EnvTemplate::parse(template).map_err(WorkspaceError::Invalid)?;
    let path = repo.env_path.unwrap_or_else(|| DEFAULT_ENV_PATH.into());
    let git = state.workspaces.git();

    // Checked before 1Password is asked, so a refusal costs no Touch ID prompt.
    check_ignored(git, Path::new(&worktree), &path).await?;
    let previous = env_file_row(db, wr_id).await?;
    let (dir, target) = (worktree.clone(), path.clone());
    blocking(move || {
        let full = resolve_new_in_worktree(Path::new(&dir), &target).map_err(|e| e.message)?;
        let head = read_head(&full).map_err(|e| format!("could not check {target}: {e}"))?;
        let ours =
            |p: WorkspaceEnvFile| p.path == target && head == Some(header_line(p.marker).into());
        if head.is_none() || previous.is_some_and(ours) {
            Ok(())
        } else {
            Err(not_ours(&target))
        }
    })
    .await?;

    let op_bin = state.workspaces.op_bin();
    let marker = Uuid::new_v4();
    let text = blocking(move || {
        let values = onepassword::read_references(op_bin, &template.references())?;
        let body = template.render(&values)?;
        Ok(format!("{}{NOTE}{body}", header_line(marker)))
    })
    .await?;

    // The lock archive's teardown takes. The state is read again under it,
    // since the workspace may have been archived during the prompt.
    let _lock = state
        .workspaces
        .repo_locks()
        .lock(&repo_id.to_string())
        .await;
    let (_, worktree) = ready_worktree(db, workspace_id, wr_id).await?;
    check_ignored(git, Path::new(&worktree), &path).await?;
    remove_recorded(db, wr_id, &worktree).await?;
    let expires_at = repo
        .env_ttl_minutes
        .map(|m| Utc::now() + chrono::Duration::minutes(m.into()));
    // The row goes in first: a server that dies in between leaves a row with
    // no file, never a file nothing will remove.
    let row = sqlx::query_as(
        "INSERT INTO workspace_env_files (workspace_repo_id, path, marker, expires_at)
         VALUES ($1, $2, $3, $4) RETURNING *",
    )
    .bind(wr_id)
    .bind(&path)
    .bind(marker)
    .bind(expires_at)
    .fetch_one(db)
    .await?;
    let written = blocking(move || write_new(Path::new(&worktree), &path, &text)).await;
    if let Err(e) = written {
        forget(db, wr_id).await?;
        return Err(e);
    }
    Ok(row)
}

async fn forget(db: &PgPool, wr_id: Uuid) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM workspace_env_files WHERE workspace_repo_id = $1")
        .bind(wr_id)
        .execute(db)
        .await?;
    Ok(())
}

/// Removes the env file Yarvis wrote for a workspace repo, if any. The caller
/// holds the repo's lock. A file that replaced it stays.
pub async fn remove_recorded(db: &PgPool, wr_id: Uuid, worktree: &str) -> WorkspaceResult<()> {
    let Some(row) = env_file_row(db, wr_id).await? else {
        return Ok(());
    };
    let dir = worktree.to_string();
    let removed = blocking(move || remove_marked(Path::new(&dir), &row.path, row.marker)).await?;
    if !removed {
        tracing::warn!(
            "[workspaces] the env file of workspace repo {wr_id} was replaced by another file, which stays"
        );
    }
    Ok(forget(db, wr_id).await?)
}

/// The user's request to remove a filled env file now.
pub async fn remove_env_file(
    state: &AppState,
    workspace_id: Uuid,
    wr_id: Uuid,
) -> WorkspaceResult<()> {
    let db = state.db.pool()?;
    let wr = get_workspace_repo(db, wr_id).await?;
    if wr.workspace_id != workspace_id {
        return Err(WorkspaceError::not_found("workspace repo not found"));
    }
    let _lock = state
        .workspaces
        .repo_locks()
        .lock(&wr.repo_id.to_string())
        .await;
    remove_recorded(db, wr_id, &wr.worktree_path).await
}

/// Removes every env file past its time limit. One that can't be removed
/// keeps its row, so the next run tries again.
async fn remove_expired(state: &AppState) -> Result<JobResult, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let expired: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT wr.id, wr.repo_id, wr.worktree_path
         FROM workspace_env_files f JOIN workspace_repos wr ON wr.id = f.workspace_repo_id
         WHERE f.expires_at <= now()",
    )
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    let mut failed = Vec::new();
    let total = expired.len();
    for (wr_id, repo_id, worktree) in expired {
        let _lock = state
            .workspaces
            .repo_locks()
            .lock(&repo_id.to_string())
            .await;
        // Read again under the lock: a refill during the wait has a new limit.
        let due = env_file_row(db, wr_id)
            .await
            .map_err(|e| e.to_string())?
            .is_some_and(|f| f.expires_at.is_some_and(|at| at.0 <= Utc::now()));
        if due && let Err(e) = remove_recorded(db, wr_id, &worktree).await {
            failed.push(format!("{worktree}: {e}"));
        }
    }
    if !failed.is_empty() {
        return Err(failed.join("; "));
    }
    Ok(JobResult {
        detail: (total > 0).then(|| format!("removed {total} expired env file(s)")),
        skipped: total == 0,
        ..JobResult::default()
    })
}

pub fn jobs() -> Vec<JobDefinition> {
    vec![JobDefinition {
        name: "env-file-expiry".into(),
        description: "Removes env files filled in from 1Password once their time limit passes."
            .into(),
        schedule: JobSchedule::Interval(Duration::from_secs(60)),
        run: std::sync::Arc::new(|ctx| Box::pin(async move { remove_expired(&ctx.state).await })),
        lease: None,
    }]
}
