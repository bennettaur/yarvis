//! "What changed since I last reviewed": the git side of comparing a pull
//! request as it is now against the commit the reviewer last looked at.
//! Ported from `sidecar/src/reviewWorkspaces/sinceReview.ts`.

use std::path::Path;

use yarvis_git::{GitError, GitRunOptions, NETWORK_TIMEOUT, git};

use super::git::ReviewGit;
use crate::features::pr::types::is_commit_sha;

/// Where a reviewed commit is kept alive in the review clone.
const REVIEWED_REF_PREFIX: &str = "refs/yarvis/reviewed";

pub fn ref_for_reviewed(pr_key: &str, sha: &str) -> String {
    format!("{REVIEWED_REF_PREFIX}/{pr_key}/{sha}")
}

async fn has_commit(runners: &ReviewGit, clone_path: &Path, sha: &str) -> Result<bool, GitError> {
    let res = runners
        .local
        .run(
            vec!["cat-file".into(), "-e".into(), format!("{sha}^{{commit}}")],
            GitRunOptions::in_dir(clone_path),
        )
        .await?;
    Ok(res.exit_code == 0)
}

/// Makes sure `sha` is in the review clone, fetching it by id when it isn't (a
/// review made on the provider's site, of a commit a force-push has since
/// dropped). False when the remote doesn't have it either. Writes no ref, so
/// it needs no clone lock: a read can call it without queueing behind a
/// refresh.
pub async fn ensure_commit(
    runners: &ReviewGit,
    clone_path: &Path,
    sha: &str,
) -> Result<bool, GitError> {
    if !is_commit_sha(sha) {
        return Ok(false);
    }
    if has_commit(runners, clone_path, sha).await? {
        return Ok(true);
    }
    let fetched = runners
        .network
        .run(
            [
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--recurse-submodules=no",
                "origin",
                sha,
            ]
            .map(String::from)
            .to_vec(),
            GitRunOptions {
                cwd: Some(clone_path.to_path_buf()),
                timeout: Some(NETWORK_TIMEOUT),
                stdin: None,
            },
        )
        .await?;
    Ok(fetched.exit_code == 0 && has_commit(runners, clone_path, sha).await?)
}

/// Holds `sha`, already in the clone (see [`ensure_commit`]), with a ref of
/// its own so neither the next refresh nor `git gc` can lose it. False when
/// the clone doesn't have it. The caller holds the clone lock: this writes a
/// ref.
pub async fn pin_reviewed_commit(
    runners: &ReviewGit,
    clone_path: &Path,
    pr_key: &str,
    sha: &str,
) -> Result<bool, GitError> {
    if !is_commit_sha(sha) || !has_commit(runners, clone_path, sha).await? {
        return Ok(false);
    }
    let reviewed = ref_for_reviewed(pr_key, sha);
    git(
        runners.local.as_ref(),
        &["update-ref", &reviewed, sha],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    Ok(true)
}

/// Drops every reviewed-commit ref one PR holds. The caller holds the clone lock.
pub async fn unpin_reviewed_commits(
    runners: &ReviewGit,
    clone_path: &Path,
    pr_key: &str,
) -> Result<(), GitError> {
    let prefix = format!("{REVIEWED_REF_PREFIX}/{pr_key}/");
    let refs = git(
        runners.local.as_ref(),
        &["for-each-ref", "--format=%(refname)", &prefix],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    let deletes: String = refs
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| format!("delete {line}\n"))
        .collect();
    if !deletes.is_empty() {
        git(
            runners.local.as_ref(),
            &["update-ref", "--stdin"],
            Some(clone_path),
            None,
            Some(deletes),
        )
        .await?;
    }
    Ok(())
}

pub async fn merge_base_of(
    runners: &ReviewGit,
    clone_path: &Path,
    a: &str,
    b: &str,
) -> Result<Option<String>, GitError> {
    let res = runners
        .local
        .run(
            vec!["merge-base".into(), a.into(), b.into()],
            GitRunOptions::in_dir(clone_path),
        )
        .await?;
    let sha = res.stdout.trim();
    Ok((res.exit_code == 0 && !sha.is_empty()).then(|| sha.to_string()))
}

pub async fn is_ancestor(
    runners: &ReviewGit,
    clone_path: &Path,
    ancestor: &str,
    of: &str,
) -> Result<bool, GitError> {
    let res = runners
        .local
        .run(
            vec![
                "merge-base".into(),
                "--is-ancestor".into(),
                ancestor.into(),
                of.into(),
            ],
            GitRunOptions::in_dir(clone_path),
        )
        .await?;
    Ok(res.exit_code == 0)
}
