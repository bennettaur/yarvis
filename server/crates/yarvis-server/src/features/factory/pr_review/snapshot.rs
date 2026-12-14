//! What the PR reviewer reads. The PR's head and base commits come from
//! GitHub, not the clone, since a builder can push in ways that leave the
//! clone's remote-tracking ref behind. Both are fetched into the repo's
//! primary clone and read from its git data alone, never through the
//! builder's worktree, whose `.git` file its session can point at a git
//! folder of its own (with config that runs commands). The head commit is
//! exported, read-only, into the review's context folder. Its diff is taken
//! against where it left the base.

use std::path::Path;
use std::time::Duration;

use tokio::process::Command;
use yarvis_forge::types::pr::{PrHead, is_commit_sha};
use yarvis_git::runner::{GitRunner, git, remote_ref};

use super::floor::{LOCKFILES, app_flag, binary_paths, changed_files_text, parse_raw};
use super::reviewer::{CHANGES_FILE, DIFF_FILE, EXPORT_DIR};
use crate::AppState;
use crate::features::factory::store::FactoryRun;
use crate::features::github::github_client;
use crate::features::workspaces::integrity::{check_before_write, describe_findings};

/// About a sixth of the reviewer's context. Past it, the reviewer reads the
/// rest from the export and a person is asked to look.
pub const MAX_DIFF_BYTES: usize = 120_000;
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
/// For the archive and for unpacking it, each.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(120);
/// A head commit bigger than this isn't exported: the review fails rather
/// than read part of it.
const MAX_EXPORT_BYTES: u64 = 512 * 1024 * 1024;

/// Where the build's repo lives: the primary clone the snapshot reads, the
/// builder's worktree the integrity check looks at, and the key of the lock
/// fetches into that clone take.
pub struct Checkout<'a> {
    pub clone: &'a Path,
    pub worktree: &'a Path,
    pub repo_lock: String,
}

/// What the review read: which commit, and the app's reason a person must
/// look, if any.
pub struct Snapshot {
    pub head_sha: String,
    pub diff_truncated: bool,
    pub app_flag: Option<String>,
}

/// The PR's head and base commits as GitHub has them now.
pub async fn forge_head(
    state: &AppState,
    run: &FactoryRun,
    pr_number: i32,
) -> Result<PrHead, String> {
    let github = github_client(state)
        .await?
        .ok_or("GitHub token not configured")?;
    github
        .pr_head(&run.repo_owner, &run.repo_name, i64::from(pr_number))
        .await
        .map_err(|e| format!("couldn't read PR #{pr_number} from GitHub: {e}"))
}

/// Settings that would make git run a program or read attributes from
/// outside the commits it is given. The attribute source is git's empty
/// tree, standing in for every `.gitattributes`, so nothing the PR commits
/// can hide a diff, drop or rewrite a file in the export, or name a filter
/// for git to run. The clone's own config isn't the builder's to write, so
/// these are a second line. The ssh command and credential helpers are left
/// alone: they come from the user's global config, and the fetch needs them.
const HARDENING: [&str; 8] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.attributesFile=/dev/null",
    "--bare",
    "--attr-source=4b825dc642cb6eb9a060e54bf8d69288fbee4904",
];

/// Runs git on the clone's git data with no work tree. `--git-dir` names it
/// outright, and the clone is the working directory so the runner's symlink
/// scan covers it.
async fn run_git(
    runner: &dyn GitRunner,
    clone: &Path,
    args: &[&str],
    timeout: Option<Duration>,
) -> Result<String, String> {
    let git_dir = format!("--git-dir={}", clone.join(".git").display());
    let mut all: Vec<&str> = vec![&git_dir];
    all.extend_from_slice(&HARDENING);
    all.extend_from_slice(args);
    git(runner, &all, Some(clone), timeout, None)
        .await
        .map_err(|e| e.to_string())
}

/// A branch name safe to hand git as a refspec: no option, no refspec syntax.
fn checked_branch(branch: &str) -> Result<&str, String> {
    let bad = branch.is_empty()
        || branch.starts_with('-')
        || branch.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, ':' | '^' | '~' | '?' | '*' | '[')
        });
    if bad {
        return Err("the PR's base branch has a name git can't be given".into());
    }
    Ok(branch)
}

/// Checks the clone has `sha` as a commit.
async fn has_commit(runner: &dyn GitRunner, clone: &Path, sha: &str) -> Result<bool, String> {
    let commit = format!("{sha}^{{commit}}");
    let found = run_git(runner, clone, &["rev-parse", "--verify", &commit], None).await?;
    Ok(found.trim() == sha)
}

/// Fetches the PR's head and base into the clone, writes the changed-file
/// list, the diff and an export of the head commit into `context`, and works
/// out the app's own reason a person must look. Refused while the clone or
/// the worktree shows signs of tampering.
pub async fn take(
    state: &AppState,
    checkout: &Checkout<'_>,
    pr_number: i32,
    head: &PrHead,
    context: &Path,
) -> Result<Snapshot, String> {
    if !is_commit_sha(&head.head_sha) || !is_commit_sha(&head.base_sha) {
        return Err("GitHub gave no usable head or base commit for the PR".into());
    }
    let sha = head.head_sha.as_str();
    let base_sha = head.base_sha.as_str();
    let base_branch = checked_branch(&head.base_ref)?;
    let runner = state.workspaces.git();
    let clone = checkout.clone;

    let findings = check_before_write(runner, clone, checkout.worktree).await;
    if !findings.is_empty() {
        return Err(format!(
            "the build's checkout shows signs of tampering: {}",
            describe_findings(&findings)
        ));
    }

    {
        let _lock = state
            .workspaces
            .repo_locks()
            .lock(&checkout.repo_lock)
            .await;
        let pull = format!("refs/pull/{pr_number}/head");
        run_git(
            runner,
            clone,
            &["fetch", "--no-tags", "origin", &pull],
            Some(FETCH_TIMEOUT),
        )
        .await
        .map_err(|e| format!("couldn't fetch the PR's head: {e}"))?;
        let base_spec = format!("+refs/heads/{base_branch}:{}", remote_ref(base_branch));
        run_git(
            runner,
            clone,
            &["fetch", "--no-tags", "origin", &base_spec],
            Some(FETCH_TIMEOUT),
        )
        .await
        .map_err(|e| format!("couldn't fetch {base_branch}: {e}"))?;
    }
    if !has_commit(runner, clone, sha)
        .await
        .map_err(|e| format!("the PR's head commit isn't in the clone: {e}"))?
    {
        return Err("the clone's copy of the PR's head isn't the commit GitHub named".into());
    }
    if !has_commit(runner, clone, base_sha)
        .await
        .map_err(|e| format!("the base commit GitHub named isn't in the clone: {e}"))?
    {
        return Err("the clone's copy of the base isn't the commit GitHub named".into());
    }
    let base = run_git(runner, clone, &["merge-base", base_sha, sha], None)
        .await
        .map_err(|e| format!("couldn't find where the PR left {base_branch}: {e}"))?
        .trim()
        .to_string();

    // Commit to commit, with no work tree, so submodules are only entries:
    // listing them is how a bump is seen.
    let raw = run_git(
        runner,
        clone,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "-M",
            "--raw",
            "-z",
            &base,
            sha,
        ],
        None,
    )
    .await
    .map_err(|e| format!("couldn't list the PR's changed files: {e}"))?;
    let changes = parse_raw(&raw);
    std::fs::write(context.join(CHANGES_FILE), changed_files_text(&changes))
        .map_err(|e| format!("couldn't write the changed-file list: {e}"))?;
    let numstat = run_git(
        runner,
        clone,
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "-M",
            "--numstat",
            "-z",
            &base,
            sha,
        ],
        None,
    )
    .await
    .map_err(|e| format!("couldn't count the PR's changes: {e}"))?;
    let binary = binary_paths(&numstat);

    let excludes: Vec<String> = LOCKFILES
        .iter()
        .map(|name| format!(":(exclude,glob,icase)**/{name}"))
        .collect();
    let mut body = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=all",
        "-M",
        &base,
        sha,
        "--",
        ".",
    ];
    body.extend(excludes.iter().map(String::as_str));
    let mut text = run_git(runner, clone, &body, None)
        .await
        .map_err(|e| format!("couldn't read the PR's diff: {e}"))?;
    let diff_truncated = text.len() > MAX_DIFF_BYTES;
    if diff_truncated {
        let mut cut = MAX_DIFF_BYTES;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    std::fs::write(context.join(DIFF_FILE), &text)
        .map_err(|e| format!("couldn't write the PR's diff: {e}"))?;

    export(runner, clone, sha, context).await?;
    Ok(Snapshot {
        head_sha: sha.to_string(),
        diff_truncated,
        app_flag: app_flag(&changes, &binary, diff_truncated),
    })
}

/// Writes the files of commit `sha` into `context/EXPORT_DIR`, with no git
/// data and no symlinks, so the reviewer reads exactly that commit and
/// nothing a link could point it at. `--worktree-attributes` makes the
/// archive take attributes from the empty-tree source too; without it,
/// archive reads the commit's own `.gitattributes`, filters included.
async fn export(
    runner: &dyn GitRunner,
    clone: &Path,
    sha: &str,
    context: &Path,
) -> Result<(), String> {
    let archive = context.join("export.tar");
    let archive_path = archive.to_string_lossy().into_owned();
    run_git(
        runner,
        clone,
        &[
            "archive",
            "--worktree-attributes",
            "--format=tar",
            "-o",
            &archive_path,
            sha,
        ],
        Some(EXPORT_TIMEOUT),
    )
    .await
    .map_err(|e| format!("couldn't export the PR's head: {e}"))?;
    let size = std::fs::metadata(&archive)
        .map_err(|e| format!("couldn't read the export: {e}"))?
        .len();
    if size > MAX_EXPORT_BYTES {
        return Err(format!(
            "the PR's head is too big to export ({} MB, past {} MB)",
            size / 1024 / 1024,
            MAX_EXPORT_BYTES / 1024 / 1024
        ));
    }
    let dir = context.join(EXPORT_DIR);
    std::fs::create_dir(&dir).map_err(|e| format!("couldn't make the export folder: {e}"))?;
    let unpack = Command::new("tar")
        .args(["-x", "--no-same-owner", "--no-same-permissions", "-f"])
        .arg(&archive)
        .arg("-C")
        .arg(&dir)
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(EXPORT_TIMEOUT, unpack)
        .await
        .map_err(|_| "unpacking the PR's head timed out".to_string())?
        .map_err(|e| format!("couldn't unpack the PR's head: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "couldn't unpack the PR's head: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    std::fs::remove_file(&archive).map_err(|e| format!("couldn't clear the archive: {e}"))?;
    remove_symlinks(&dir).map_err(|e| format!("couldn't clear links from the export: {e}"))
}

fn remove_symlinks(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            std::fs::remove_file(&path)?;
        } else if meta.is_dir() {
            remove_symlinks(&path)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_base_branch_git_could_misread_is_refused() {
        assert!(checked_branch("main").is_ok());
        assert!(checked_branch("release/1.2").is_ok());
        for bad in ["", "-x", "a:b", "a b", "a^", "a*"] {
            assert!(checked_branch(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn links_are_removed_from_an_export() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "a").unwrap();
        std::os::unix::fs::symlink("/etc/hosts", dir.path().join("src/hosts")).unwrap();
        std::os::unix::fs::symlink("/etc", dir.path().join("etc")).unwrap();
        remove_symlinks(dir.path()).unwrap();
        assert!(dir.path().join("src/a.rs").exists());
        assert!(std::fs::symlink_metadata(dir.path().join("src/hosts")).is_err());
        assert!(std::fs::symlink_metadata(dir.path().join("etc")).is_err());
    }
}
