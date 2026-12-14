//! What the PR reviewer reads. The PR's head commit comes from GitHub, not
//! the clone, since a builder can push in ways that leave the clone's
//! remote-tracking ref behind. That commit is fetched into the build
//! workspace's clone. It is exported, read-only, into the review's context
//! folder, away from the builder's live checkout. Its diff is taken against
//! where it left a freshly fetched base.

use std::path::Path;
use std::time::Duration;

use yarvis_forge::types::pr::{PrHead, is_commit_sha};
use yarvis_git::runner::{GitRunner, git, remote_ref};

use super::floor::{LOCKFILES, app_flag};
use super::reviewer::{CHANGES_FILE, DIFF_FILE, EXPORT_DIR};
use crate::AppState;
use crate::features::factory::store::FactoryRun;
use crate::features::github::github_client;

/// About a sixth of the reviewer's context. Past it, the reviewer reads the
/// rest from the export and a person is asked to look.
pub const MAX_DIFF_BYTES: usize = 120_000;
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

/// What the review read: which commit, and the app's reason a person must
/// look, if any.
pub struct Snapshot {
    pub head_sha: String,
    pub diff_truncated: bool,
    pub app_flag: Option<String>,
}

/// The PR's head commit and base branch as GitHub has them now.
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

/// Settings git would otherwise read from a clone the builder's session can
/// write to: hooks (a fetch runs `reference-transaction`) and the fsmonitor.
const HARDENING: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
];

async fn run_git(
    runner: &dyn GitRunner,
    worktree: &Path,
    args: &[&str],
    timeout: Option<Duration>,
) -> Result<String, String> {
    let mut all: Vec<&str> = HARDENING.to_vec();
    all.extend_from_slice(args);
    git(runner, &all, Some(worktree), timeout, None)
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

/// Fetches the PR's head and base, writes the changed-file list, the diff
/// and an export of the head commit into `context`, and works out the app's
/// own reason a person must look.
pub async fn take(
    state: &AppState,
    worktree: &Path,
    pr_number: i32,
    head: &PrHead,
    context: &Path,
) -> Result<Snapshot, String> {
    if !is_commit_sha(&head.head_sha) {
        return Err("GitHub gave no usable head commit for the PR".into());
    }
    let sha = head.head_sha.as_str();
    let base_branch = checked_branch(&head.base_ref)?;
    let runner = state.workspaces.git();

    let pull = format!("refs/pull/{pr_number}/head");
    run_git(
        runner,
        worktree,
        &["fetch", "--no-tags", "origin", &pull],
        Some(FETCH_TIMEOUT),
    )
    .await
    .map_err(|e| format!("couldn't fetch the PR's head: {e}"))?;
    let base_spec = format!("+refs/heads/{base_branch}:{}", remote_ref(base_branch));
    run_git(
        runner,
        worktree,
        &["fetch", "--no-tags", "origin", &base_spec],
        Some(FETCH_TIMEOUT),
    )
    .await
    .map_err(|e| format!("couldn't fetch {base_branch}: {e}"))?;
    let commit = format!("{sha}^{{commit}}");
    let fetched = run_git(runner, worktree, &["rev-parse", "--verify", &commit], None)
        .await
        .map_err(|e| format!("the PR's head commit isn't in the clone: {e}"))?;
    if fetched.trim() != sha {
        return Err("the clone's copy of the PR's head isn't the commit GitHub named".into());
    }
    let base = run_git(
        runner,
        worktree,
        &["merge-base", &remote_ref(base_branch), sha],
        None,
    )
    .await
    .map_err(|e| format!("couldn't find where the PR left {base_branch}: {e}"))?
    .trim()
    .to_string();

    let diff_args = [
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=all",
        "-M",
    ];
    let mut names = diff_args.to_vec();
    names.extend(["--name-status", &base, sha]);
    let name_status = run_git(runner, worktree, &names, None)
        .await
        .map_err(|e| format!("couldn't list the PR's changed files: {e}"))?;
    std::fs::write(context.join(CHANGES_FILE), &name_status)
        .map_err(|e| format!("couldn't write the changed-file list: {e}"))?;

    let excludes: Vec<String> = LOCKFILES
        .iter()
        .map(|name| format!(":(exclude,glob)**/{name}"))
        .collect();
    let mut body = diff_args.to_vec();
    body.extend([base.as_str(), sha, "--", "."]);
    body.extend(excludes.iter().map(String::as_str));
    let mut text = run_git(runner, worktree, &body, None)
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

    export(runner, worktree, sha, context).await?;
    Ok(Snapshot {
        head_sha: sha.to_string(),
        diff_truncated,
        app_flag: app_flag(&name_status, diff_truncated),
    })
}

/// Writes the files of commit `sha` into `context/EXPORT_DIR`, with no git
/// data and no symlinks, so the reviewer reads exactly that commit and
/// nothing a link could point it at.
async fn export(
    runner: &dyn GitRunner,
    worktree: &Path,
    sha: &str,
    context: &Path,
) -> Result<(), String> {
    let archive = context.join("export.tar");
    let archive_path = archive.to_string_lossy().into_owned();
    run_git(
        runner,
        worktree,
        &["archive", "--format=tar", "-o", &archive_path, sha],
        None,
    )
    .await
    .map_err(|e| format!("couldn't export the PR's head: {e}"))?;
    let dir = context.join(EXPORT_DIR);
    std::fs::create_dir(&dir).map_err(|e| format!("couldn't make the export folder: {e}"))?;
    let out = tokio::process::Command::new("tar")
        .arg("-xf")
        .arg(&archive)
        .arg("-C")
        .arg(&dir)
        .output()
        .await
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
