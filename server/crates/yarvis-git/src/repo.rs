//! Git operations for workspaces: a primary clone per repo, and worktrees cut
//! off the default branch.
//!
//! Worktrees are always cut from `origin/<default>` after a fetch. The
//! primary clone is never checked out or pulled, so other worktrees that use
//! it are never disturbed and the "branch already checked out" failure can't
//! happen. Merges and pushes likewise run in a worktree, never in the clone.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::runner::{
    GitError, GitRunOptions, GitRunResult, GitRunner, NETWORK_TIMEOUT, git, remote_ref,
};
use crate::symlink_scan::normalize;

/// A reachability check answers in seconds or not at all; an SSH prompt with
/// no terminal to answer it would otherwise hold the chat turn for minutes.
pub const REMOTE_CHECK_TIMEOUT: Duration = Duration::from_secs(30);

/// Deleting a worktree with a big `node_modules` can outlast the default
/// timeout, and a removal killed partway leaves a half-deleted worktree. It
/// runs in the background, so nothing waits on it.
pub const REMOVAL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

async fn probe(
    runner: &dyn GitRunner,
    args: &[&str],
    cwd: &Path,
) -> Result<GitRunResult, GitError> {
    runner
        .run(
            args.iter().map(|s| s.to_string()).collect(),
            GitRunOptions::in_dir(cwd),
        )
        .await
}

/// Clones the repo to `primary_clone_path` if it isn't there yet, and turns
/// off fetching tags on every call, so an older clone gets it too. A
/// workspace session's sandbox may not write tags, so a fetch inside it that
/// brought a new one would fail; nothing in Yarvis reads tags.
pub async fn ensure_primary_clone(
    runner: &dyn GitRunner,
    clone_url: &str,
    primary_clone_path: &Path,
) -> Result<(), GitError> {
    if !primary_clone_path.join(".git").exists() {
        if let Some(parent) = primary_clone_path.parent() {
            create_dir_all(parent)?;
        }
        let path = primary_clone_path.to_string_lossy();
        git(
            runner,
            &["clone", clone_url, &path],
            None,
            Some(NETWORK_TIMEOUT),
            None,
        )
        .await?;
    }
    git(
        runner,
        &["config", "remote.origin.tagOpt", "--no-tags"],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    Ok(())
}

/// Succeeds when the remote answers `ls-remote`, so a repo is registered only
/// once it is known to exist and be reachable. No `--exit-code` or ref
/// pattern: an empty repo has no HEAD yet and still counts as found. Fails
/// with git's stderr, which tells "not found" from "no access". The URL must
/// already have passed the clone-URL safety check.
pub async fn remote_exists(runner: &dyn GitRunner, clone_url: &str) -> Result<(), GitError> {
    git(
        runner,
        &["ls-remote", clone_url],
        None,
        Some(REMOTE_CHECK_TIMEOUT),
        None,
    )
    .await?;
    Ok(())
}

/// Asks the remote which branch its HEAD points at. The local `origin/HEAD`
/// isn't used: a session's sandbox can write the clone's remote-tracking
/// refs, and a fetch doesn't rewrite that one. `None` when the remote can't be
/// reached or doesn't say, so the caller can fall back (to "main", say).
pub async fn detect_default_branch(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
) -> Result<Option<String>, GitError> {
    let result = runner
        .run(
            ["ls-remote", "--symref", "origin", "HEAD"]
                .map(String::from)
                .to_vec(),
            GitRunOptions {
                cwd: Some(primary_clone_path.to_path_buf()),
                timeout: Some(REMOTE_CHECK_TIMEOUT),
                stdin: None,
            },
        )
        .await?;
    if result.exit_code != 0 {
        return Ok(None);
    }
    // e.g. "ref: refs/heads/main\tHEAD"
    Ok(result.stdout.lines().find_map(|line| {
        let branch = line
            .strip_prefix("ref: refs/heads/")?
            .strip_suffix("\tHEAD")?;
        (!branch.is_empty() && !branch.chars().any(char::is_whitespace)).then(|| branch.to_string())
    }))
}

/// Fetches every remote branch into the remote-tracking refs, pruning deleted
/// ones. No checkout, so worktrees are undisturbed.
pub async fn fetch_remote(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
) -> Result<(), GitError> {
    // Hooks off: a sync, pull or push fetches right before it writes, and the
    // fetch fires `reference-transaction` like any other ref update.
    let mut args = HOOKS_OFF.to_vec();
    args.extend(["fetch", "origin", "--prune"]);
    git(
        runner,
        &args,
        Some(primary_clone_path),
        Some(NETWORK_TIMEOUT),
        None,
    )
    .await?;
    Ok(())
}

/// How a branch has diverged from its remote and its base, for push and pull
/// hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchSync {
    /// Local commits not yet on the remote branch: changes to push.
    pub ahead: u64,
    /// Remote-branch commits missing locally: changes to pull. 0 until pushed.
    pub behind: u64,
    /// Commits the base branch has moved on by since this branch.
    pub base_behind: u64,
    /// Whether the branch has been pushed (a remote-tracking branch exists).
    pub has_remote: bool,
}

/// Counts how far this branch is ahead of and behind its remote and its base,
/// from the remote-tracking refs (call [`fetch_remote`] first for fresh
/// counts). Before the branch is pushed there is no `origin/<branch>`, so
/// `ahead` falls back to the commits it carries over its base and `behind` is
/// 0.
pub async fn branch_sync(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    branch: &str,
    base_branch: &str,
) -> Result<BranchSync, GitError> {
    let remote_branch = remote_ref(branch);
    let base = remote_ref(base_branch);
    let count = |range: String| async move {
        let out = git(
            runner,
            &["rev-list", "--count", &range],
            Some(worktree_path),
            None,
            None,
        )
        .await?;
        Ok::<u64, GitError>(out.trim().parse().unwrap_or(0))
    };

    let has_remote = probe(
        runner,
        &["rev-parse", "--verify", "--quiet", &remote_branch],
        worktree_path,
    )
    .await?
    .exit_code
        == 0;
    let base_behind = count(format!("HEAD..{base}")).await?;
    if has_remote {
        return Ok(BranchSync {
            ahead: count(format!("{remote_branch}..HEAD")).await?,
            behind: count(format!("HEAD..{remote_branch}")).await?,
            base_behind,
            has_remote: true,
        });
    }
    Ok(BranchSync {
        ahead: count(format!("{base}..HEAD")).await?,
        behind: 0,
        base_behind,
        has_remote: false,
    })
}

/// What stands in the way of merging into a worktree, if anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeStatus {
    /// Tracked files with staged or unstaged changes, conflicts included.
    /// Untracked files are left out: git refuses a merge over one only when it
    /// would be overwritten, which shows up as a failed merge instead.
    pub dirty_files: Vec<String>,
    /// The branch checked out, or `None` on a detached HEAD. That is what a
    /// merge lands on, which is not always the branch the workspace row names,
    /// since the user can move the checkout.
    pub branch: Option<String>,
    /// The sequencer operation already under way ("merge", "rebase",
    /// "cherry-pick", "revert"). Merging part-way through one of these is how
    /// in-flight work gets lost.
    pub in_progress: Option<String>,
}

/// An interrupted sequencer operation leaves its own head ref behind; a
/// rebase leaves a state directory instead, since it has no single such ref.
const SEQUENCER_REFS: [(&str, &str); 4] = [
    ("MERGE_HEAD", "merge"),
    ("CHERRY_PICK_HEAD", "cherry-pick"),
    ("REVERT_HEAD", "revert"),
    ("REBASE_HEAD", "rebase"),
];

/// The worktree state a merge cares about, read before merging so a sync can
/// say why it left a branch alone.
pub async fn worktree_status(
    runner: &dyn GitRunner,
    worktree_path: &Path,
) -> Result<WorktreeStatus, GitError> {
    // `-z` turns off the quoting `--porcelain` applies to names with spaces or
    // non-ASCII characters. It also reverses the rename fields: entries are
    // "XY <path>\0", and a rename or copy adds "<original>\0" after the new path.
    // Hooks and the LFS filter are off: status rewrites the index when it
    // refreshes it, which fires `post-index-change`, and runs the clean filter
    // on files whose stat data changed.
    let mut args = HOOKS_OFF.to_vec();
    args.extend(LFS_FILTER_OFF);
    args.extend([
        "status",
        "--porcelain",
        "-z",
        "--untracked-files=no",
        "--ignore-submodules=all",
    ]);
    let porcelain = git(runner, &args, Some(worktree_path), None, None).await?;
    let fields: Vec<&str> = porcelain.split('\0').filter(|f| !f.is_empty()).collect();
    let mut dirty_files = Vec::new();
    let mut i = 0;
    while i < fields.len() {
        let entry = fields[i];
        dirty_files.push(entry.get(3..).unwrap_or_default().to_string());
        // Skip the original path a rename or copy carries as its own field.
        if entry.starts_with('R') || entry.starts_with('C') {
            i += 1;
        }
        i += 1;
    }

    let head = probe(
        runner,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        worktree_path,
    )
    .await?;
    let branch = (head.exit_code == 0)
        .then(|| head.stdout.trim().to_string())
        .filter(|b| !b.is_empty());

    let mut in_progress = None;
    for (sequencer_ref, name) in SEQUENCER_REFS {
        let result = probe(
            runner,
            &["rev-parse", "--verify", "--quiet", sequencer_ref],
            worktree_path,
        )
        .await?;
        if result.exit_code == 0 {
            in_progress = Some(name.to_string());
            break;
        }
    }
    // An interactive rebase stopped between commits has no REBASE_HEAD, only
    // its state directory. `--git-path` answers relative to the worktree, so
    // it is resolved there before looking.
    if in_progress.is_none() {
        let rebase_dir = probe(
            runner,
            &["rev-parse", "--git-path", "rebase-merge"],
            worktree_path,
        )
        .await?;
        let path = rebase_dir.stdout.trim();
        if rebase_dir.exit_code == 0 && !path.is_empty() && worktree_path.join(path).exists() {
            in_progress = Some("rebase".into());
        }
    }

    Ok(WorktreeStatus {
        dirty_files,
        branch,
        in_progress,
    })
}

/// Turns the repo's hooks off for one command. A worktree is shared with an
/// agent session that can write a hook manager's config (`lefthook.yml`,
/// `.husky/`), and the server's git runs outside that session's sandbox, so a
/// hook here would run whatever the session put there with the user's full
/// access.
const HOOKS_OFF: [&str; 2] = ["-c", "core.hooksPath=/dev/null"];

/// Turns the LFS filter off for one command that checks files out, or reads
/// them the way `status` and `diff` do. A `.gitattributes` in the worktree
/// picks the filters, untracked ones included, and git-lfs would fetch from
/// whatever host a `.lfsconfig` there names, past the session's network
/// allowlist. Blank commands turn it off (a blank `process` keeps git from
/// falling back to `clean` too); `required=false` keeps the checkout from
/// failing without it.
const LFS_FILTER_OFF: [&str; 6] = [
    "-c",
    "filter.lfs.process=",
    "-c",
    "filter.lfs.smudge=",
    "-c",
    "filter.lfs.required=false",
];

/// The outcome of merging a base branch into a worktree's branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    UpToDate,
    Merged,
    /// The merge stopped on conflicts and was left in place.
    Conflict {
        files: Vec<String>,
    },
}

/// Merges `origin/<base_branch>` into whatever the worktree has checked out,
/// with the repo's hooks and the LFS filter off. Fetch the base first or this
/// merges a stale ref.
///
/// A conflicted merge is left in the worktree rather than aborted: an agent
/// session started there needs the conflict markers to resolve them, and a
/// caller that wanted the branch untouched can check [`worktree_status`]
/// first. A merge that fails for any other reason is an error, since only
/// conflicts have a defined half-done state.
pub async fn merge_base_into_worktree(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    base_branch: &str,
) -> Result<MergeOutcome, GitError> {
    let base = remote_ref(base_branch);
    let mut args = HOOKS_OFF.to_vec();
    args.extend(LFS_FILTER_OFF);
    args.extend(["merge", "--no-edit", &base]);
    let result = probe(runner, &args, worktree_path).await?;
    if result.exit_code == 0 {
        // The hardened runner pins LC_ALL=C, so this message isn't translated.
        return Ok(
            if result.stdout.to_lowercase().contains("already up to date") {
                MergeOutcome::UpToDate
            } else {
                MergeOutcome::Merged
            },
        );
    }

    // Like status, this can refresh the index, which fires `post-index-change`.
    let mut args = HOOKS_OFF.to_vec();
    args.extend(LFS_FILTER_OFF);
    args.extend([
        "diff",
        "--name-only",
        "--diff-filter=U",
        "--ignore-submodules=all",
    ]);
    let conflicted = git(runner, &args, Some(worktree_path), None, None).await?;
    let files: Vec<String> = conflicted
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    if !files.is_empty() {
        return Ok(MergeOutcome::Conflict { files });
    }
    Err(GitError::Refused(format!(
        "git merge origin/{base_branch} failed ({}): {}",
        result.exit_code,
        result.stderr.trim()
    )))
}

/// Pushes the branch to origin and sets it as upstream, with the repo's hooks
/// off. That includes git-lfs's `pre-push`, so a repo that stores files in
/// LFS would push pointers with no objects behind them: check
/// [`tracks_lfs_files`] first.
pub async fn push_branch(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    branch: &str,
) -> Result<(), GitError> {
    let mut args = HOOKS_OFF.to_vec();
    args.extend(["push", "--set-upstream", "origin", branch]);
    git(
        runner,
        &args,
        Some(worktree_path),
        Some(NETWORK_TIMEOUT),
        None,
    )
    .await?;
    Ok(())
}

/// What fast-forwarding a worktree to its remote branch did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FastForward {
    /// The checkout already has every commit the remote branch has.
    UpToDate,
    FastForwarded,
    /// The checkout and the remote branch each have commits the other lacks,
    /// so only a merge or a rebase could bring them together. Nothing was
    /// changed.
    Diverged,
}

/// Fast-forwards whatever the worktree has checked out to
/// `origin/<branch>`, never merging, with the repo's hooks and the LFS filter
/// off. Fetch first or this moves to a stale ref.
///
/// Git refuses a fast-forward that would overwrite uncommitted changes, which
/// comes back as an error rather than a half-done state.
pub async fn fast_forward_worktree(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    branch: &str,
) -> Result<FastForward, GitError> {
    let target = remote_ref(branch);
    // `--is-ancestor` answers 0 for yes and 1 for no; anything else is git
    // failing to answer, which mustn't read as either.
    let is_ancestor = |a: &str, b: &str| {
        let (a, b) = (a.to_string(), b.to_string());
        async move {
            let result = probe(
                runner,
                &["merge-base", "--is-ancestor", &a, &b],
                worktree_path,
            )
            .await?;
            match result.exit_code {
                0 => Ok(true),
                1 => Ok(false),
                code => Err(GitError::Failed {
                    args: format!("merge-base --is-ancestor {a} {b}"),
                    code,
                    stderr: result.stderr.trim().to_string(),
                }),
            }
        }
    };
    if is_ancestor(&target, "HEAD").await? {
        return Ok(FastForward::UpToDate);
    }
    if !is_ancestor("HEAD", &target).await? {
        return Ok(FastForward::Diverged);
    }
    let mut args = HOOKS_OFF.to_vec();
    args.extend(LFS_FILTER_OFF);
    args.extend(["merge", "--ff-only", &target]);
    git(runner, &args, Some(worktree_path), None, None).await?;
    Ok(FastForward::FastForwarded)
}

/// Whether a `.gitattributes` file anywhere in any of `revisions` sends
/// files through Git LFS. Yarvis runs git with hooks off, and LFS needs its
/// hooks to upload and its filter to download, so a pull or push for such a
/// repo would publish or check out pointer files in place of the content.
pub async fn tracks_lfs_files(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    revisions: &[&str],
) -> Result<bool, GitError> {
    let mut args = vec!["grep", "--quiet", "--fixed-strings", "filter=lfs"];
    args.extend(revisions);
    args.extend(["--", ":(glob)**/.gitattributes"]);
    let result = probe(runner, &args, worktree_path).await?;
    match result.exit_code {
        0 => Ok(true),
        1 => Ok(false),
        code => Err(GitError::Failed {
            args: args.join(" "),
            code,
            stderr: result.stderr.trim().to_string(),
        }),
    }
}

/// Fetches the latest default branch into its remote-tracking ref. No
/// checkout.
pub async fn update_default_branch(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    default_branch: &str,
) -> Result<(), GitError> {
    git(
        runner,
        &["fetch", "origin", default_branch, "--prune"],
        Some(primary_clone_path),
        Some(NETWORK_TIMEOUT),
        None,
    )
    .await?;
    Ok(())
}

/// Fetches one branch into its `origin/<branch>` remote-tracking ref. No
/// checkout.
pub async fn fetch_branch(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    branch: &str,
) -> Result<(), GitError> {
    git(
        runner,
        &["fetch", "origin", branch],
        Some(primary_clone_path),
        Some(NETWORK_TIMEOUT),
        None,
    )
    .await?;
    Ok(())
}

/// The repo's remote branch names (from `origin/*`, minus `origin/HEAD`), for
/// offering an existing branch to check out. Call [`fetch_remote`] first.
pub async fn list_remote_branches(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
) -> Result<Vec<String>, GitError> {
    let out = git(
        runner,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/remotes/origin",
        ],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    Ok(out
        .split('\n')
        .map(str::trim)
        .filter(|r| !r.is_empty() && *r != "origin/HEAD")
        .map(|r| r.strip_prefix("origin/").unwrap_or(r).to_string())
        .collect())
}

/// True if a local branch exists in the primary clone.
pub async fn branch_exists(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    branch: &str,
) -> Result<bool, GitError> {
    let full = format!("refs/heads/{branch}");
    let result = probe(
        runner,
        &["show-ref", "--verify", "--quiet", &full],
        primary_clone_path,
    )
    .await?;
    Ok(result.exit_code == 0)
}

/// A worktree already registered at the path a workspace repo wants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingWorktree {
    /// The branch checked out, or `None` on a detached HEAD.
    pub branch: Option<String>,
}

/// Resolves symlinks so two spellings of one directory compare equal: the
/// workspaces root can sit behind one (`/var` on macOS) and git reports what
/// it resolved. Falls back to the path itself when nothing is on disk yet.
pub fn canonical_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| absolute(path))
}

fn absolute(path: &Path) -> PathBuf {
    normalize(&std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()))
}

/// One worktree registered with a clone, as `git worktree list` reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    pub path: PathBuf,
    /// The branch checked out, or `None` on a detached HEAD.
    pub branch: Option<String>,
}

/// Every worktree registered with the clone, the clone's own checkout
/// included. A bare entry has no files to show, so it is left out.
pub async fn list_worktrees(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
) -> Result<Vec<WorktreeEntry>, GitError> {
    // `-z` NUL-terminates every field and closes a record with a second NUL,
    // so a path containing a newline can't be misread as a record boundary.
    // Fields are matched by prefix rather than position, since a record can
    // carry `bare`, `locked` or `prunable` lines as well.
    let out = git(
        runner,
        &["worktree", "list", "--porcelain", "-z"],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    let mut entries = Vec::new();
    let mut path: Option<&str> = None;
    let mut branch_ref: Option<&str> = None;
    let mut bare = false;
    for field in out.split('\0') {
        if field.is_empty() {
            if let Some(p) = path.filter(|p| !p.is_empty() && !bare) {
                entries.push(WorktreeEntry {
                    path: PathBuf::from(p),
                    branch: branch_ref
                        .map(|r| r.strip_prefix("refs/heads/").unwrap_or(r).to_string()),
                });
            }
            path = None;
            branch_ref = None;
            bare = false;
        } else if let Some(p) = field.strip_prefix("worktree ") {
            path = Some(p);
        } else if let Some(r) = field.strip_prefix("branch ") {
            branch_ref = Some(r);
        } else if field == "bare" {
            bare = true;
        }
    }
    Ok(entries)
}

/// The worktree already registered at `worktree_path`, or `None` when the
/// path is free. Provisioning is retried after failures that come once the
/// worktree is cut (a setup script exiting non-zero is the everyday one), so
/// it has to tell "already done" from "not done yet". Prunes first, so a
/// folder deleted out of band reads as free.
///
/// Anything else occupying the path is an error: `worktree add` would refuse
/// it anyway, and naming it tells the user what to clear.
pub async fn existing_worktree(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    worktree_path: &Path,
) -> Result<Option<ExistingWorktree>, GitError> {
    if let Some(found) = registered_worktree(runner, primary_clone_path, worktree_path).await? {
        return Ok(Some(ExistingWorktree {
            branch: found.branch,
        }));
    }
    if worktree_path.exists() && is_occupied(worktree_path)? {
        return Err(GitError::Refused(format!(
            "{} already exists and is not a worktree of {} — remove it to provision again",
            worktree_path.display(),
            primary_clone_path.display()
        )));
    }
    Ok(None)
}

/// Creates a worktree at `worktree_path` on a new branch cut from
/// `origin/<base_branch>`. Prunes first so a path freed by an out-of-band
/// delete can be reused.
pub async fn create_worktree(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    worktree_path: &Path,
    new_branch: &str,
    base_branch: &str,
) -> Result<(), GitError> {
    git(
        runner,
        &["worktree", "prune"],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    if let Some(parent) = worktree_path.parent() {
        create_dir_all(parent)?;
    }
    let path = worktree_path.to_string_lossy();
    let base = remote_ref(base_branch);
    git(
        runner,
        &["worktree", "add", "-b", new_branch, &path, &base],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    Ok(())
}

/// Creates a worktree at `worktree_path` on an existing branch: the local
/// branch if there is one (left by an earlier workspace), or a new local
/// branch tracking `origin/<branch>` (pushed by someone else). Fetch
/// `origin/<branch>` first. A new branch's start point is named in full
/// rather than left to git's guess from the bare name, which searches every
/// remote and falls back to any ref of that name.
pub async fn add_existing_branch_worktree(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    worktree_path: &Path,
    branch: &str,
) -> Result<(), GitError> {
    git(
        runner,
        &["worktree", "prune"],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    if let Some(parent) = worktree_path.parent() {
        create_dir_all(parent)?;
    }
    let local_ref = format!("refs/heads/{branch}");
    let local = probe(
        runner,
        &["rev-parse", "--verify", "--quiet", &local_ref],
        primary_clone_path,
    )
    .await?;
    let path = worktree_path.to_string_lossy();
    let remote = remote_ref(branch);
    let args: Vec<&str> = if local.exit_code == 0 {
        vec!["worktree", "add", &path, branch]
    } else {
        vec!["worktree", "add", "--track", "-b", branch, &path, &remote]
    };
    git(runner, &args, Some(primary_clone_path), None, None).await?;
    Ok(())
}

/// The clone's local branch names, packed ones included.
pub async fn list_local_branches(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
) -> Result<Vec<String>, GitError> {
    let out = git(
        runner,
        &["for-each-ref", "--format=%(refname:lstrip=2)", "refs/heads"],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    Ok(out
        .split('\n')
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

/// Where [`add_worktree_without_hooks`] starts its branch.
#[derive(Debug, Clone, Copy)]
pub struct NewWorktreeBranch<'a> {
    pub branch: &'a str,
    /// A remote branch name; the start point is `origin/<start_point>`.
    pub start_point: &'a str,
    pub track: bool,
}

/// Creates a worktree at `worktree_path` on a new local branch, started from
/// `origin/<start_point>`. The repo's hooks and the LFS filter are off: the
/// checkout can be a branch an agent pushed, and a post-checkout hook driven
/// by its files would run outside the agent's sandbox.
pub async fn add_worktree_without_hooks(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    worktree_path: &Path,
    new: NewWorktreeBranch<'_>,
) -> Result<(), GitError> {
    git(
        runner,
        &["worktree", "prune"],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    let path = worktree_path.to_string_lossy();
    let start = remote_ref(new.start_point);
    let mut args = vec![
        "-c",
        "core.hooksPath=/dev/null",
        // A branch's .gitattributes picks the filters, and git-lfs would fetch
        // from a host the branch's .lfsconfig names, past the sandbox's network
        // allowlist. Blank commands turn the filter off; `required=false` keeps
        // the checkout from failing without it.
        "-c",
        "filter.lfs.process=",
        "-c",
        "filter.lfs.smudge=",
        "-c",
        "filter.lfs.required=false",
        "worktree",
        "add",
    ];
    if new.track {
        args.push("--track");
    }
    args.extend(["-b", new.branch, &path, &start]);
    git(runner, &args, Some(primary_clone_path), None, None).await?;
    Ok(())
}

/// Bounds for [`remove_worktree`].
#[derive(Debug, Clone, Copy)]
pub struct RemoveWorktree<'a> {
    /// Discards uncommitted work, and deletes leftover files.
    pub force: bool,
    /// The only folder a leftover may be deleted from.
    pub workspace_root: &'a Path,
}

/// Removes a worktree and prunes its metadata.
///
/// A worktree git no longer has registered is not an error, so an archive can
/// finish after the folder was deleted out of band or an earlier attempt got
/// partway. Files still at that path belong to no worktree: they are deleted
/// only with `force`, and without it the removal fails naming the folder.
///
/// `workspace_root` bounds that delete. The path is built from the repo's
/// display name, which isn't validated, so a name like `..` must not reach
/// the delete.
pub async fn remove_worktree(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    worktree_path: &Path,
    opts: RemoveWorktree<'_>,
) -> Result<(), GitError> {
    let path = worktree_path.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if opts.force {
        args.push("--force");
    }
    args.push(&path);
    if let Err(e) = git(
        runner,
        &args,
        Some(primary_clone_path),
        Some(REMOVAL_TIMEOUT),
        None,
    )
    .await
    {
        // If git can't even say whether it's registered, its first answer is
        // the one worth showing.
        return match registered_worktree(runner, primary_clone_path, worktree_path).await {
            Ok(None) => remove_leftover(worktree_path, opts).await,
            Ok(Some(_)) | Err(_) => Err(e),
        };
    }
    git(
        runner,
        &["worktree", "prune"],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    Ok(())
}

/// The tip commit of a local branch whose work has landed, so it is safe to
/// delete, or `None` when it hasn't. Landed means its PR merged (a squash
/// merge leaves the branch's commits off the base), or `origin/<base>` as last
/// fetched already contains its tip. A merged PR counts only while the remote
/// branch, if it is still there, holds every local commit, so work added
/// after the merge isn't deleted with the branch. Pass the tip to
/// [`delete_branch`] so a commit made after this check keeps the branch.
pub async fn landed_tip(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    branch: &str,
    base_branch: &str,
    pr_merged: bool,
) -> Result<Option<String>, GitError> {
    let local_ref = format!("refs/heads/{branch}");
    let resolved = probe(
        runner,
        &["show-ref", "--verify", "--hash", &local_ref],
        primary_clone_path,
    )
    .await?;
    if resolved.exit_code != 0 {
        return Ok(None);
    }
    // A branch that points at another branch is never landed: deleting it
    // must not reach the branch it points to.
    let symref = probe(
        runner,
        &["symbolic-ref", "-q", &local_ref],
        primary_clone_path,
    )
    .await?;
    if symref.exit_code == 0 {
        return Ok(None);
    }
    let tip = resolved.stdout.trim().to_string();
    let contains = |target: String| {
        let tip = tip.clone();
        async move {
            let result = probe(
                runner,
                &["merge-base", "--is-ancestor", &tip, &target],
                primary_clone_path,
            )
            .await?;
            Ok::<bool, GitError>(result.exit_code == 0)
        }
    };
    if contains(remote_ref(base_branch)).await? {
        return Ok(Some(tip));
    }
    if !pr_merged {
        return Ok(None);
    }
    let remote_branch = remote_ref(branch);
    let remote = probe(
        runner,
        &["show-ref", "--verify", "--quiet", &remote_branch],
        primary_clone_path,
    )
    .await?;
    let kept = remote.exit_code != 0 || contains(remote_branch).await?;
    Ok(kept.then_some(tip))
}

fn is_commit_id(text: &str) -> bool {
    (text.len() == 40 || text.len() == 64)
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// How many commits deleting a branch at `tip` would lose: ones no
/// remote-tracking ref has (any remote counts, a fork's included), and that
/// aren't behind `merged_head`, the head commit a merged PR took. `tip` is a
/// commit or a full ref name.
pub async fn unpushed_commit_count(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    tip: &str,
    merged_head: Option<&str>,
) -> Result<u64, GitError> {
    let mut args = vec!["rev-list", "--count", tip, "--not", "--remotes"];
    if let Some(head) = merged_head {
        if !is_commit_id(head) {
            return Err(GitError::Refused(format!("not a commit id: {head}")));
        }
        args.push(head);
    }
    let out = git(runner, &args, Some(primary_clone_path), None, None).await?;
    // An error rather than 0, which would let the branch be deleted.
    out.trim()
        .parse()
        .map_err(|_| GitError::Refused(format!("git rev-list gave no count: {}", out.trim())))
}

/// The messages of the branch's own commits, newest first and at most `max`.
pub async fn commit_messages(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    base_ref: &str,
    max: usize,
) -> Result<String, GitError> {
    let range = format!("{base_ref}..HEAD");
    let max = format!("--max-count={max}");
    // A repo's config can turn signature checks on, which runs a program it names.
    git(
        runner,
        &[
            "log",
            "--no-show-signature",
            "--no-merges",
            "--format=- %s%n%b",
            &max,
            &range,
            "--",
        ],
        Some(worktree_path),
        None,
        None,
    )
    .await
}

/// Whether a worktree has changes `git worktree remove` would refuse to drop,
/// untracked files included.
pub async fn has_uncommitted_changes(
    runner: &dyn GitRunner,
    worktree_path: &Path,
) -> Result<bool, GitError> {
    let out = git(
        runner,
        &["status", "--porcelain", "--ignore-submodules=all"],
        Some(worktree_path),
        None,
        None,
    )
    .await?;
    Ok(!out.trim().is_empty())
}

/// Whether a worktree's tracked files differ from its last commit, staged or
/// not. Untracked files don't count: no commit has them, so nothing read from
/// one is out of date because of them. Hooks and the LFS filter are off for the
/// reason [`worktree_status`] gives.
pub async fn has_tracked_changes(
    runner: &dyn GitRunner,
    worktree_path: &Path,
) -> Result<bool, GitError> {
    let mut args = HOOKS_OFF.to_vec();
    args.extend(LFS_FILTER_OFF);
    args.extend([
        "status",
        "--porcelain",
        "--untracked-files=no",
        "--ignore-submodules=all",
    ]);
    let out = git(runner, &args, Some(worktree_path), None, None).await?;
    Ok(!out.trim().is_empty())
}

/// Deletes a local branch, refusing while a worktree has it checked out. With
/// `expected_tip`, git deletes it only if it still points there, so a commit
/// made since the caller checked the branch is never lost.
pub async fn delete_branch(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    branch: &str,
    expected_tip: Option<&str>,
) -> Result<(), GitError> {
    let Some(expected_tip) = expected_tip else {
        git(
            runner,
            &["branch", "-D", "--", branch],
            Some(primary_clone_path),
            None,
            None,
        )
        .await?;
        return Ok(());
    };
    // `update-ref` skips the two things `branch -D` does beyond the ref, so
    // both are done here: the checked-out refusal and dropping the config.
    let worktrees = list_worktrees(runner, primary_clone_path).await?;
    if worktrees
        .iter()
        .any(|w| w.branch.as_deref() == Some(branch))
    {
        return Err(GitError::Refused(format!(
            "branch {branch} is checked out in a worktree"
        )));
    }
    let local_ref = format!("refs/heads/{branch}");
    // --no-deref so a branch that is a symbolic ref deletes only itself.
    git(
        runner,
        &["update-ref", "--no-deref", "-d", &local_ref, expected_tip],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    // Not checked: it fails when the branch has no config.
    let section = format!("branch.{branch}");
    probe(
        runner,
        &["config", "--remove-section", &section],
        primary_clone_path,
    )
    .await?;
    Ok(())
}

async fn remove_leftover(worktree_path: &Path, opts: RemoveWorktree<'_>) -> Result<(), GitError> {
    if !worktree_path.exists() {
        return Ok(());
    }
    let resolved = absolute(worktree_path);
    let parent = resolved.parent().unwrap_or(&resolved);
    if canonical_path(parent) != canonical_path(opts.workspace_root) {
        return Err(GitError::Refused(format!(
            "{} is no longer a git worktree, and is outside its workspace folder, so it was left in place",
            worktree_path.display()
        )));
    }
    if is_occupied(worktree_path)? && !opts.force {
        return Err(GitError::Refused(format!(
            "{} is no longer a git worktree but something is still there — force remove to delete it",
            worktree_path.display()
        )));
    }
    // On the blocking pool: the leftover is often a `node_modules` tree.
    tokio::task::spawn_blocking(move || {
        let meta = std::fs::symlink_metadata(&resolved)?;
        if meta.is_dir() {
            std::fs::remove_dir_all(&resolved)
        } else {
            std::fs::remove_file(&resolved)
        }
    })
    .await
    .map_err(|e| GitError::Refused(format!("removing the leftover folder failed: {e}")))?
    .map_err(|e| GitError::Refused(format!("removing {} failed: {e}", worktree_path.display())))
}

/// The worktree registered at `worktree_path`, if any. Prunes first, so a
/// folder deleted out of band no longer counts. Compares canonical paths,
/// since git reports the path with symlinks resolved (`/private/var` for
/// `/var` on macOS). The parent is resolved separately because the folder may
/// be gone while git still holds it, as a locked worktree does through a
/// prune.
async fn registered_worktree(
    runner: &dyn GitRunner,
    primary_clone_path: &Path,
    worktree_path: &Path,
) -> Result<Option<WorktreeEntry>, GitError> {
    git(
        runner,
        &["worktree", "prune"],
        Some(primary_clone_path),
        None,
        None,
    )
    .await?;
    let canonical = |path: &Path| {
        if path.exists() {
            canonical_path(path)
        } else {
            match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => canonical_path(parent).join(name),
                _ => absolute(path),
            }
        }
    };
    let target = canonical(worktree_path);
    Ok(list_worktrees(runner, primary_clone_path)
        .await?
        .into_iter()
        .find(|entry| canonical(&entry.path) == target))
}

/// A non-empty folder, or anything that isn't a folder.
fn is_occupied(path: &Path) -> Result<bool, GitError> {
    let io =
        |e: std::io::Error| GitError::Refused(format!("reading {} failed: {e}", path.display()));
    if !std::fs::metadata(path).map_err(io)?.is_dir() {
        return Ok(true);
    }
    Ok(std::fs::read_dir(path).map_err(io)?.next().is_some())
}

fn create_dir_all(path: &Path) -> Result<(), GitError> {
    std::fs::create_dir_all(path)
        .map_err(|e| GitError::Refused(format!("creating {} failed: {e}", path.display())))
}

/// Which ref a worktree's branch is stacked on: the candidate with the fewest
/// commits between it and `HEAD`, or `base_ref` when no candidate is closer.
///
/// This lets a stacked branch's "files changed" view show only its own layer,
/// the way its pull request does. It reads local git only, because the views
/// that ask poll every few seconds. `ref..HEAD` counts the commits since the
/// fork point, so a count of 0 means the candidate already contains `HEAD`
/// (this branch itself, or one stacked on top of it) and it is skipped. On a
/// tie the base wins, so two unrelated branches cut from the same commit
/// don't read as stacked on each other.
pub async fn nearest_base_ref(
    runner: &dyn GitRunner,
    worktree_path: &Path,
    base_ref: &str,
    candidate_refs: &[String],
) -> Result<String, GitError> {
    if candidate_refs.is_empty() {
        return Ok(base_ref.to_string());
    }
    let commits_ahead = |r: String| async move {
        let range = format!("{r}..HEAD");
        let count = probe(runner, &["rev-list", "--count", &range], worktree_path).await?;
        Ok::<Option<u64>, GitError>(if count.exit_code == 0 {
            count.stdout.trim().parse().ok()
        } else {
            None
        })
    };
    let all: Vec<String> = std::iter::once(base_ref.to_string())
        .chain(candidate_refs.iter().cloned())
        .collect();
    let distances = futures_util::future::try_join_all(all.into_iter().map(commits_ahead)).await?;
    let mut nearest = base_ref.to_string();
    let mut nearest_distance = distances[0].unwrap_or(u64::MAX);
    for (candidate, distance) in candidate_refs.iter().zip(&distances[1..]) {
        match distance {
            Some(d) if *d != 0 && *d < nearest_distance => {
                nearest = candidate.clone();
                nearest_distance = *d;
            }
            _ => {}
        }
    }
    Ok(nearest)
}

/// The worktree's HEAD commit, or `None` on a branch with no commits yet.
/// Recorded with a review comment so a note written before later work landed
/// can be told apart from one written against the code as it stands.
pub async fn head_commit(
    runner: &dyn GitRunner,
    worktree_path: &Path,
) -> Result<Option<String>, GitError> {
    let result = probe(runner, &["rev-parse", "HEAD"], worktree_path).await?;
    if result.exit_code != 0 {
        return Ok(None);
    }
    let head = result.stdout.trim();
    Ok((!head.is_empty()).then(|| head.to_string()))
}

/// Every tracked file in the worktree (`git ls-files`). Without `-z`, git
/// quotes and escapes a name such as `ünï.md`.
pub async fn list_files(
    runner: &dyn GitRunner,
    worktree_path: &Path,
) -> Result<Vec<String>, GitError> {
    let out = git(runner, &["ls-files", "-z"], Some(worktree_path), None, None).await?;
    Ok(out
        .split('\0')
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

/// Files in the worktree git doesn't track, ignored ones such as `.env`
/// included. A folder ignored as a whole (`node_modules`) is left out, since
/// listing one could take tens of thousands of entries.
pub async fn list_untracked_files(
    runner: &dyn GitRunner,
    worktree_path: &Path,
) -> Result<Vec<String>, GitError> {
    const UNTRACKED: &[&str] = &["ls-files", "-z", "--others", "--exclude-standard"];
    // `--directory` names a wholly ignored folder instead of walking it.
    const IGNORED: &[&str] = &[
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
    ];
    let mut files = Vec::new();
    for args in [UNTRACKED, IGNORED] {
        let out = git(runner, args, Some(worktree_path), None, None).await?;
        files.extend(
            out.split('\0')
                .filter(|path| !path.is_empty() && !path.ends_with('/'))
                .map(String::from),
        );
    }
    Ok(files)
}
