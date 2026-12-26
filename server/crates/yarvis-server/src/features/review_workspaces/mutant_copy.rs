//! Scratch copies for mutation testing. Mutants are edits to the code, and the
//! review checkout is what the reviewer is reading, so mutants never touch it:
//! each run gets its own copy of the PR's worktree, dependencies and all, next
//! to it in the review workspace's folder:
//!
//!   .review/<workspace id>/<refDomKey>-mutants-<copy id>
//!
//! The copy id is the mutation run's own. A claim's proof makes two, and keeps
//! their ids on its row.
//!
//! On APFS the copy is a clonefile (`cp -c`), which shares blocks with the
//! original until either side writes, so even a large `node_modules` costs
//! almost nothing. Anywhere else it is a plain copy.
//!
//! The copy is made its own git repository with one commit of what it holds,
//! so the agent's `git diff` shows exactly its current mutant and
//! `git checkout --` reverts it. Copied as is, the worktree's `.git` file
//! would point the copy at the review checkout's own index and HEAD, so a
//! revert in the copy would act on the review checkout's git state.
//!
//! Copies are removed when their run ends, however it ends; the startup sweep
//! removes what a crashed server left.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use regex::Regex;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_git::exec::{RunOptions, RunResult, run, run_bytes};
use yarvis_git::{GitRunner, git};

use super::git::{ReviewGitOptions, review_git};
use super::service::{ReviewWorkspacePr, review_workspace_dir, review_workspaces_root};
use super::test_sandbox::kill_strays;
use crate::AppState;

static COPY_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(.+)-mutants-([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$")
        .expect("valid pattern")
});

/// Files at the top of the copy that would speak to the agent as instructions
/// or configuration rather than as code. The run reads no settings, but these
/// are what a PR would plant to try anyway, and no test needs them.
pub const AGENT_FILES: [&str; 4] = ["CLAUDE.md", "CLAUDE.local.md", "AGENTS.md", ".claude"];

/// Copying a large tree without clonefile, or committing it, can take a while.
const COPY_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// A copy with no run row yet may be one another instance is still making;
/// past this age it is a leftover.
const ORPHAN_AGE: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyMethod {
    Clonefile,
    Copy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutantCopy {
    pub path: PathBuf,
    pub method: CopyMethod,
}

/// Runs `cp` with the given argv.
pub type CpRunner =
    Arc<dyn Fn(Vec<String>) -> BoxFuture<'static, Result<RunResult, String>> + Send + Sync>;

/// What a copy is made with; tests swap in a failing `cp` or git.
#[derive(Clone, Default)]
pub struct MutantCopyDeps {
    pub cp: Option<CpRunner>,
    pub git: Option<Arc<dyn GitRunner>>,
    /// Whether clonefile is tried; `None` is "on macOS".
    pub clonefile: Option<bool>,
}

/// The two things a copy needs to know about its PR.
#[derive(Debug, Clone)]
pub struct CopiedPr {
    pub workspace_id: Uuid,
    pub worktree_path: PathBuf,
}

impl From<&ReviewWorkspacePr> for CopiedPr {
    fn from(pr: &ReviewWorkspacePr) -> Self {
        Self {
            workspace_id: pr.workspace_id,
            worktree_path: PathBuf::from(&pr.worktree_path),
        }
    }
}

fn default_cp() -> CpRunner {
    Arc::new(|args| {
        Box::pin(async move {
            run(
                &args,
                RunOptions {
                    timeout: Some(COPY_TIMEOUT),
                    ..RunOptions::default()
                },
            )
            .await
            .map_err(|e| e.to_string())
        })
    })
}

pub fn mutant_copy_path(root: &Path, pr: &CopiedPr, copy_id: Uuid) -> PathBuf {
    let name = pr
        .worktree_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    review_workspace_dir(root, pr.workspace_id).join(format!("{name}-mutants-{copy_id}"))
}

/// `path` made absolute with `.` and `..` folded, without touching the disk.
fn lexical(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Refuses unless `path` is a mutant copy's path directly in its workspace's
/// folder. Checked before anything is copied to or deleted from it.
fn assert_copy_path(root: &Path, workspace_id: Uuid, path: &Path) -> Result<(), String> {
    let resolved = lexical(path);
    if resolved.parent() != Some(lexical(&review_workspace_dir(root, workspace_id)).as_path()) {
        return Err(format!(
            "{} is not in its review workspace's folder",
            path.display()
        ));
    }
    let name = resolved.file_name().and_then(OsStr::to_str).unwrap_or("");
    if !COPY_NAME.is_match(name) {
        return Err(format!("{} is not a mutant copy", path.display()));
    }
    Ok(())
}

/// The same check as `service::assert_worktree_in_workspace`, on a [`CopiedPr`].
fn assert_worktree_in_workspace(root: &Path, pr: &CopiedPr) -> Result<(), String> {
    let worktree = lexical(&pr.worktree_path);
    if worktree.parent() != Some(lexical(&review_workspace_dir(root, pr.workspace_id)).as_path()) {
        return Err(format!(
            "{} is not in this review workspace's folder; left in place",
            pr.worktree_path.display()
        ));
    }
    Ok(())
}

/// Whether `path` exists as a directory and not as a symlink to one.
fn is_real_directory(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Removes `path` whatever it is, unlinking a symlink rather than following it.
pub fn remove_any(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
    }
}

/// Removes every symlink in the copy that leads out of it. A link into the
/// review checkout (an absolute one a setup script wrote, say) would hand the
/// agent's edits and the tests' writes straight to the code the reviewer is
/// reading. Links that stay inside, like `node_modules/.bin`, are kept. A
/// dangling link is judged by where it points.
async fn remove_outward_links(path: &Path) -> Result<Vec<String>, String> {
    let args: Vec<String> = vec![
        "find".into(),
        path.to_string_lossy().into_owned(),
        "-type".into(),
        "l".into(),
        "-print0".into(),
    ];
    let found = run_bytes(
        &args,
        RunOptions {
            timeout: Some(COPY_TIMEOUT),
            ..RunOptions::default()
        },
    )
    .await
    .map_err(|e| format!("could not list symlinks: {e}"))?;
    if found.exit_code != 0 {
        return Err(format!("could not list symlinks: {}", found.stderr.trim()));
    }
    let root = std::fs::canonicalize(path).map_err(|e| e.to_string())?;
    let mut removed = Vec::new();
    for raw in found.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let link = PathBuf::from(OsStr::from_bytes(raw));
        let target = match std::fs::canonicalize(&link) {
            Ok(target) => target,
            Err(_) => {
                let parent = link
                    .parent()
                    .and_then(|p| std::fs::canonicalize(p).ok())
                    .unwrap_or_default();
                let points_to = std::fs::read_link(&link).unwrap_or_default();
                lexical(&parent.join(points_to))
            }
        };
        if target.starts_with(&root) {
            continue;
        }
        std::fs::remove_file(&link).map_err(|e| e.to_string())?;
        removed.push(
            link.strip_prefix(path)
                .unwrap_or(&link)
                .to_string_lossy()
                .into_owned(),
        );
    }
    Ok(removed)
}

/// Copies the PR's worktree, including whatever its setup installed, and
/// turns the copy into a standalone repository. Refuses, and removes the
/// copy, unless both the worktree and the copy are still at `head_sha` once it
/// is made, so a copy can't be of some other commit than the one consent was
/// given for.
pub async fn create_mutant_copy(
    root: &Path,
    pr: &CopiedPr,
    copy_id: Uuid,
    head_sha: &str,
    deps: &MutantCopyDeps,
) -> Result<MutantCopy, String> {
    let cp = deps.cp.clone().unwrap_or_else(default_cp);
    let git_runner: Arc<dyn GitRunner> = deps
        .git
        .clone()
        .unwrap_or_else(|| review_git(&ReviewGitOptions::default()).local);
    let clonefile = deps.clonefile.unwrap_or(cfg!(target_os = "macos"));

    assert_worktree_in_workspace(root, pr)?;
    let source = lexical(&pr.worktree_path);
    if !is_real_directory(&source) {
        return Err(format!("no checkout at {}", pr.worktree_path.display()));
    }
    let path = mutant_copy_path(root, pr, copy_id);
    assert_copy_path(root, pr.workspace_id, &path)?;
    if std::fs::symlink_metadata(&path).is_ok() {
        return Err(format!("{} already exists", path.display()));
    }

    let result = fill_copy(&*cp, &*git_runner, clonefile, &source, &path, head_sha).await;
    match result {
        Ok(method) => Ok(MutantCopy { path, method }),
        Err(e) => {
            let _ = remove_mutant_copy(root, pr.workspace_id, &path).await;
            Err(e)
        }
    }
}

async fn fill_copy(
    cp: &(dyn Fn(Vec<String>) -> BoxFuture<'static, Result<RunResult, String>> + Send + Sync),
    git_runner: &dyn GitRunner,
    clonefile: bool,
    source: &Path,
    path: &Path,
    head_sha: &str,
) -> Result<CopyMethod, String> {
    // `-R` copies symlinks as symlinks rather than following them, on both BSD
    // and GNU cp. A failed attempt is removed before anything else is tried,
    // or the next `cp` would copy into it as a subfolder.
    let copy_with = |flags: &'static [&'static str]| async move {
        let mut args: Vec<String> = vec!["cp".into()];
        args.extend(flags.iter().map(|f| f.to_string()));
        args.push(source.to_string_lossy().into_owned());
        args.push(path.to_string_lossy().into_owned());
        let result = cp(args).await;
        let failure = match result {
            Ok(r) if r.exit_code == 0 => return Ok(()),
            Ok(r) => r.stderr.trim().to_string(),
            Err(e) => e,
        };
        let _ = remove_any(path);
        Err(format!("cp {} failed: {failure}", flags.join(" ")))
    };

    let method = if clonefile {
        match copy_with(&["-c", "-R"]).await {
            Ok(()) => CopyMethod::Clonefile,
            Err(e) => {
                tracing::info!(
                    "[mutation-testing] clonefile copy failed, falling back to a full copy: {e}"
                );
                copy_with(&["-R"]).await?;
                CopyMethod::Copy
            }
        }
    } else {
        tracing::info!("[mutation-testing] no clonefile on this platform; making a full copy");
        copy_with(&["-R"]).await?;
        CopyMethod::Copy
    };

    let head_of = |dir: &Path| {
        let dir = dir.to_path_buf();
        async move {
            git(git_runner, &["rev-parse", "HEAD"], Some(&dir), None, None)
                .await
                .map(|s| s.trim().to_string())
                .map_err(|e| e.to_string())
        }
    };
    // Read through the copied `.git` file, which still names the review
    // worktree's git dir, before it is replaced.
    let copy_head = head_of(path).await?;
    let source_head = head_of(source).await?;
    if copy_head != head_sha || source_head != head_sha {
        return Err("the checkout moved while it was being copied".into());
    }

    let unlinked = remove_outward_links(path).await?;
    if !unlinked.is_empty() {
        tracing::info!(
            "[mutation-testing] removed {} symlinks leading out of the copy: {}",
            unlinked.len(),
            unlinked
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    for name in std::iter::once(".git").chain(AGENT_FILES) {
        remove_any(&path.join(name)).map_err(|e| format!("could not remove {name}: {e}"))?;
    }
    let git_in = |args: Vec<&'static str>, timeout: Option<Duration>| async move {
        git(git_runner, &args, Some(path), timeout, None)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    git_in(vec!["init", "-q"], None).await?;
    git_in(vec!["add", "-A"], Some(COPY_TIMEOUT)).await?;
    git_in(
        vec![
            "-c",
            "user.name=Yarvis",
            "-c",
            "user.email=yarvis@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--no-verify",
            "--allow-empty",
            "-m",
            "Pull request as checked out for review",
        ],
        Some(COPY_TIMEOUT),
    )
    .await?;
    Ok(method)
}

/// Deletes a mutant copy. Refuses anything but a mutant copy's own path, and a
/// symlink in its place is unlinked rather than followed.
pub async fn remove_mutant_copy(
    root: &Path,
    workspace_id: Uuid,
    path: &Path,
) -> Result<(), String> {
    assert_copy_path(root, workspace_id, path)?;
    remove_locked(path).await.map_err(|e| e.to_string())
}

const UNLOCK_ROUNDS: usize = 3;

/// Removes a folder a PR's commands wrote in. They can leave read-only folders
/// behind (Go's module cache, for one, is written read-only), lock files with
/// an access list or flag them immutable, and none of those can be deleted
/// until that is undone.
pub async fn remove_locked(path: &Path) -> std::io::Result<()> {
    let first = match remove_any(path) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    let path_arg = path.to_string_lossy().into_owned();
    // None of these follows a link out of the folder.
    #[cfg(target_os = "macos")]
    let unlock: [&[&str]; 4] = [
        &["chflags", "-R", "-P", "nouchg,nouappnd", &path_arg],
        &[
            "find",
            "-P",
            &path_arg,
            "-type",
            "l",
            "-exec",
            "chflags",
            "-h",
            "nouchg,nouappnd",
            "{}",
            "+",
        ],
        &["chmod", "-R", "-P", "-N", &path_arg],
        &["chmod", "-R", "-P", "u+rwX", &path_arg],
    ];
    #[cfg(not(target_os = "macos"))]
    let unlock: [&[&str]; 1] = [&["chmod", "-R", "u+rwX", &path_arg]];
    // An unreadable folder hides what is locked inside it, so one round can
    // uncover more to unlock.
    for _ in 0..UNLOCK_ROUNDS {
        for command in unlock {
            let argv: Vec<String> = command.iter().map(|arg| arg.to_string()).collect();
            let _ = run(&argv, RunOptions::default()).await;
        }
        if remove_any(path).is_ok() {
            return Ok(());
        }
    }
    Err(first)
}

/// Removes the mutant copies no run is using any more: their run finished, or
/// no run was ever recorded for them and they are old enough that nobody is
/// still making one. Runs after interrupted runs are marked failed, so this
/// instance's own crashed runs count as finished; another instance's live
/// runs are still `running` and keep their copies. `in_use` names copies this
/// process is making right now.
pub async fn sweep_mutant_copies(
    db: &PgPool,
    root: &Path,
    in_use: &HashSet<Uuid>,
    now: SystemTime,
) -> Result<usize, String> {
    let Ok(workspaces) = std::fs::read_dir(review_workspaces_root(root)) else {
        return Ok(0);
    };
    let mut candidates: Vec<(Uuid, PathBuf, Uuid)> = Vec::new();
    for entry in workspaces.flatten() {
        let Some(workspace_id) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let dir = review_workspace_dir(root, workspace_id);
        if !is_real_directory(&dir) {
            continue;
        }
        let Ok(names) = std::fs::read_dir(&dir) else {
            continue;
        };
        for name in names.flatten() {
            let file_name = name.file_name();
            let Some(caps) = file_name.to_str().and_then(|n| COPY_NAME.captures(n)) else {
                continue;
            };
            if let Ok(copy_id) = caps[2].parse::<Uuid>() {
                candidates.push((workspace_id, dir.join(&file_name), copy_id));
            }
        }
    }
    if candidates.is_empty() {
        return Ok(0);
    }

    let ids: Vec<Uuid> = candidates.iter().map(|c| c.2).collect();
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, status FROM mutation_runs WHERE id = ANY($1) \
             UNION ALL SELECT unnest(copy_ids), status FROM claim_proofs WHERE copy_ids && $1",
    )
    .bind(&ids)
    .fetch_all(db)
    .await
    .map_err(|e| e.to_string())?;
    let status_by_copy: HashMap<Uuid, String> = rows.into_iter().collect();

    let mut removed = 0;
    for (workspace_id, path, copy_id) in candidates {
        if in_use.contains(&copy_id) {
            continue;
        }
        match status_by_copy.get(&copy_id).map(String::as_str) {
            Some("running") => continue,
            Some(_) => {}
            None => {
                let modified = std::fs::symlink_metadata(&path).and_then(|m| m.modified());
                let Ok(modified) = modified else {
                    continue;
                };
                if now.duration_since(modified).unwrap_or_default() < ORPHAN_AGE {
                    continue;
                }
            }
        }
        // A crashed pass's tests, or something they started, may still be at
        // work in the copy.
        kill_strays(std::slice::from_ref(&path), &HashSet::new()).await;
        match remove_mutant_copy(root, workspace_id, &path).await {
            Ok(()) => removed += 1,
            Err(e) => tracing::error!(
                "[mutation-testing] could not remove {}: {e}",
                path.display()
            ),
        }
    }
    Ok(removed)
}

/// Removes mutant copies no run is using. Returns how many.
pub async fn sweep(state: &AppState) -> Result<usize, String> {
    let in_use = state.review_workspaces.mutation.copies_in_use();
    let db = state.db.pool().map_err(|e| e.to_string())?;
    sweep_mutant_copies(db, state.workspaces.root(), &in_use, SystemTime::now()).await
}

#[cfg(test)]
#[path = "mutant_copy_tests.rs"]
mod tests;
