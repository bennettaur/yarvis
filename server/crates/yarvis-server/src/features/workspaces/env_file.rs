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
use std::path::{Path, PathBuf};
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
use crate::features::jobs::scheduler::{JobDefinition, JobLane, JobResult};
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

/// Whether a diff holds a filled file's first line. Backs up
/// [`is_filled_env_file`] for a path git reads differently than Yarvis does.
pub fn patch_shows_filled_file(patch: &str) -> bool {
    patch
        .lines()
        .filter_map(|line| line.get(1..)?.strip_prefix(HEADER))
        .any(|marker| Uuid::parse_str(marker.trim_end()).is_ok())
}

/// What became of a file Yarvis recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    Gone,
    /// The file there doesn't start with Yarvis's line, so it is left alone.
    /// It may still hold the secrets.
    Changed,
}

/// Deletes the file at `path` when it carries `marker`. An error means the
/// file may still be there.
fn remove_marked(worktree: &Path, path: &str, marker: Uuid) -> Result<Recorded, String> {
    let full = match resolve_new_in_worktree(worktree, path) {
        Ok(full) => full,
        Err(e) => {
            return match std::fs::symlink_metadata(worktree.join(path)) {
                Err(io) if matches!(io.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                    Ok(Recorded::Gone)
                }
                _ => Err(format!("could not remove {path}: {}", e.message)),
            };
        }
    };
    match read_head(&full).map_err(|e| format!("could not check {path}: {e}"))? {
        None => Ok(Recorded::Gone),
        Some(head) if head == header_line(marker).as_bytes() => std::fs::remove_file(&full)
            .map(|()| Recorded::Gone)
            .map_err(|e| format!("could not remove {path}: {e}")),
        Some(_) => Ok(Recorded::Changed),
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

/// The registered repo's id and the worktree path of a workspace repo, refused
/// unless the workspace is open and its checkout is on this machine.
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

/// Refuses to go on when a file Yarvis didn't write is at `path`.
async fn check_free(
    worktree: &str,
    path: &str,
    previous: Option<WorkspaceEnvFile>,
) -> WorkspaceResult<()> {
    let (worktree, path) = (PathBuf::from(worktree), path.to_string());
    blocking(move || {
        let full = resolve_new_in_worktree(&worktree, &path).map_err(|e| e.message)?;
        let head = read_head(&full).map_err(|e| format!("could not check {path}: {e}"))?;
        let ours = previous
            .filter(|p| p.path == path)
            .map(|p| header_line(p.marker).into_bytes());
        if head.is_none() || head == ours {
            Ok(())
        } else {
            Err(not_ours(&path))
        }
    })
    .await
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
    check_free(&worktree, &path, env_file_row(db, wr_id).await?).await?;

    let op_bin = state.workspaces.op_bin();
    let marker = Uuid::new_v4();
    let text = blocking(move || {
        let references = template.references();
        let values = if references.is_empty() {
            Vec::new()
        } else {
            onepassword::read_references(op_bin, &references)?
        };
        let body = template.render(&values)?;
        Ok(format!("{}{NOTE}{body}", header_line(marker)))
    })
    .await?;

    // Archive's teardown takes this lock too. The state is read again under
    // it, since the workspace may have been archived during the prompt.
    let _lock = state
        .workspaces
        .repo_locks()
        .lock(&repo_id.to_string())
        .await;
    let _row_lock = lock_env_file(db, wr_id).await?;
    let (_, worktree) = ready_worktree(db, workspace_id, wr_id).await?;
    check_ignored(git, Path::new(&worktree), &path).await?;
    if let Some(old) = env_file_row(db, wr_id).await?
        && remove_file_and_row(db, &old, &worktree).await? == Recorded::Changed
    {
        return Err(WorkspaceError::invalid(changed(&old.path)));
    }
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
        delete_row(db, &row).await?;
        return Err(e);
    }
    Ok(row)
}

/// Held while a repo's file and row change together, since another instance on
/// this database has repo locks of its own. Released when it is dropped.
async fn lock_env_file(
    db: &PgPool,
    wr_id: Uuid,
) -> sqlx::Result<sqlx::Transaction<'static, sqlx::Postgres>> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(format!("env-file:{wr_id}"))
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

async fn delete_row(db: &PgPool, row: &WorkspaceEnvFile) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM workspace_env_files WHERE marker = $1")
        .bind(row.marker)
        .execute(db)
        .await?;
    Ok(())
}

/// Removes a recorded file, and its row once the file is gone. The caller
/// holds [`lock_env_file`].
async fn remove_file_and_row(
    db: &PgPool,
    row: &WorkspaceEnvFile,
    worktree: &str,
) -> WorkspaceResult<Recorded> {
    let (dir, path, marker) = (PathBuf::from(worktree), row.path.clone(), row.marker);
    let outcome = blocking(move || remove_marked(&dir, &path, marker)).await?;
    if outcome == Recorded::Gone {
        delete_row(db, row).await?;
    }
    Ok(outcome)
}

fn changed(path: &str) -> String {
    format!(
        "{path} was changed since Yarvis filled it in, so Yarvis left it there. Delete it yourself if it still holds secrets"
    )
}

/// Removes the env file Yarvis wrote for a workspace repo that is being torn
/// down, if any. The caller holds the repo's lock.
pub async fn remove_env_file_for_archive(
    db: &PgPool,
    wr_id: Uuid,
    worktree: &str,
) -> WorkspaceResult<()> {
    let _row_lock = lock_env_file(db, wr_id).await?;
    if let Some(row) = env_file_row(db, wr_id).await?
        && remove_file_and_row(db, &row, worktree).await? == Recorded::Changed
    {
        return Err(WorkspaceError::invalid(changed(&row.path)));
    }
    Ok(())
}

/// The user's request to remove a filled env file now. A changed file is left
/// and reported once: its row goes, so the user can fill again after dealing
/// with it.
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
    let _row_lock = lock_env_file(db, wr_id).await?;
    let Some(row) = env_file_row(db, wr_id).await? else {
        return Ok(());
    };
    if remove_file_and_row(db, &row, &wr.worktree_path).await? == Recorded::Changed {
        delete_row(db, &row).await?;
        return Err(WorkspaceError::invalid(changed(&row.path)));
    }
    Ok(())
}

/// Removes every env file past its time limit. One that can't be removed, or
/// was changed, keeps its row: the workspace goes on showing it, and the next
/// run tries again.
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
    let mut removed = 0;
    for (wr_id, repo_id, worktree) in expired {
        let _lock = state
            .workspaces
            .repo_locks()
            .lock(&repo_id.to_string())
            .await;
        let _row_lock = lock_env_file(db, wr_id).await.map_err(|e| e.to_string())?;
        // Read again under the lock: a refill during the wait has a new limit.
        let due = env_file_row(db, wr_id)
            .await
            .map_err(|e| e.to_string())?
            .filter(|f| f.expires_at.is_some_and(|at| at.0 <= Utc::now()));
        let Some(row) = due else { continue };
        match remove_file_and_row(db, &row, &worktree).await {
            Ok(Recorded::Gone) => removed += 1,
            Ok(Recorded::Changed) => failed.push(format!("{worktree}: {}", changed(&row.path))),
            Err(e) => failed.push(format!("{worktree}: {e}")),
        }
    }
    if !failed.is_empty() {
        return Err(failed.join("; "));
    }
    Ok(JobResult {
        detail: (removed > 0).then(|| format!("removed {removed} expired env file(s)")),
        skipped: removed == 0,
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
        lane: JobLane::Independent,
    }]
}
