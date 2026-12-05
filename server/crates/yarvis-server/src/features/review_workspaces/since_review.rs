//! "What changed since I last reviewed": the git side of comparing a pull
//! request as it is now against the commit the reviewer last looked at.
//!
//! The question is about the PR's *own* change. A rebase onto a base that
//! moved, or a merge of the base into the head, changes every file the base
//! touched, and none of that is the author answering review comments. So the
//! comparison is between the two PR-only changes, `fromMergeBase..fromHead`
//! (the change as reviewed) and `toMergeBase..toHead` (the change now), and
//! never a plain `fromHead..toHead`, which would carry the upstream changes
//! along:
//!
//!  - Which files: a file is listed when the PR's change to it differs. Where
//!    the base side didn't move under the file, that is a blob comparison;
//!    where it did, the two `-U0` patches are compared with their line numbers
//!    taken out, so a hunk that only shifted because upstream lines were added
//!    above it reads as unchanged (the same idea as `git patch-id`).
//!  - What a file shows: the reviewed version of the file *carried onto
//!    today's base* (a three-way merge of the old PR change onto the new
//!    merge-base's file) against the file at today's head. Both sides then
//!    hold the same upstream lines and only the author's edits differ. When
//!    that merge conflicts (upstream rewrote the very lines the PR changed),
//!    the reviewed version is shown as it was and the view says upstream
//!    lines are included.
//!  - Which commits are new: commits the reviewed head didn't have, minus
//!    those a rebase merely re-created, matched by `git patch-id` against the
//!    old range's commits.
//!
//! Everything runs on the local runner except blob downloads, which go
//! through the network runner in batches the way the rest of the review
//! clone's reads do.
//!
//! Ported from `sidecar/src/reviewWorkspaces/sinceReview.ts`.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::Path;

use serde::Serialize;
use yarvis_git::{GitError, GitRunOptions, NETWORK_TIMEOUT, git};

use super::git::{
    ChangedFileWithSizes, FileAtSide, ReviewGit, ReviewGitError, assert_safe_repo_path,
    fetch_blobs, parse_tree_entries,
};
use crate::features::pr::types::is_commit_sha;
use crate::features::workspaces::files::MAX_FILE_BYTES;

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

/// Commits listed per pull request; a PR with more is cut off and says so.
pub const MAX_COMMITS: usize = 250;

/// Files whose interdiff line counts are computed; past this the list still names them.
pub const MAX_COUNTED_FILES: usize = 300;

/// Blobs a commit-equivalence check may download. Matching rebased commits
/// needs every intermediate version of every file; past this it isn't worth
/// the download and every rewritten commit simply counts as new.
const MAX_PATCH_ID_BLOBS: usize = 5000;

/// Commits either range may have for rebased commits to be matched: the match
/// reads every one's full patch (`git log -p`). Past this, every rewritten
/// commit counts as new and the answer says matching was skipped.
const MAX_PATCH_ID_COMMITS: usize = 500;

/// Commits the "which are new" sets read. Far past [`MAX_COMMITS`], so it
/// only bounds a pathological range (a head that shares no recent history).
const MAX_REV_LIST: usize = 10_000;

/// The tree of an empty repository, the parent a root commit is diffed against.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

const SAFE_DIFF_FLAGS: [&str; 3] = ["--no-ext-diff", "--no-textconv", "--no-color"];

/// The two PR-only changes being compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinceRange {
    pub from_head: String,
    pub from_merge_base: String,
    pub to_head: String,
    pub to_merge_base: String,
}

// ---------------------------------------------------------------------------
// Commits
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCommit {
    pub sha: String,
    pub subject: String,
    pub author: String,
    /// Author date, ISO 8601: what a rebase keeps, so the order the author wrote things in.
    pub date: String,
    pub parents: Vec<String>,
    /// The reviewed head didn't have this commit, nor one with the same change.
    pub is_new: bool,
    /// The reviewed commit this one re-creates (a rebase), when there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rebased_from: Option<String>,
}

const FIELD: char = '\x1f';
const RECORD: char = '\x1e';

/// Commits as `git log` lists them, before anything is flagged new.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedCommits {
    pub commits: Vec<ReviewCommit>,
    pub truncated: bool,
}

/// `merge_base..head`, newest first, at most `max` (one more is read to tell
/// whether there were more). Every commit comes back with `is_new` false.
pub async fn list_commits(
    runners: &ReviewGit,
    clone_path: &Path,
    merge_base: &str,
    head: &str,
    max: usize,
) -> Result<ListedCommits, GitError> {
    let count = format!("--max-count={}", max + 1);
    let format = format!("--format=%H{FIELD}%P{FIELD}%an{FIELD}%aI{FIELD}%s{RECORD}");
    let range = format!("{merge_base}..{head}");
    let out = git(
        runners.local.as_ref(),
        &["log", &count, &format, &range, "--"],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    let mut commits: Vec<ReviewCommit> = out
        .split(RECORD)
        .map(|r| r.strip_prefix('\n').unwrap_or(r))
        .filter(|r| !r.is_empty())
        .map(|record| {
            let mut fields = record.split(FIELD);
            let mut next = || fields.next().unwrap_or_default().to_string();
            let (sha, parents, author, date, subject) = (next(), next(), next(), next(), next());
            ReviewCommit {
                sha,
                parents: parents
                    .split(' ')
                    .filter(|p| !p.is_empty())
                    .map(String::from)
                    .collect(),
                author,
                date,
                subject,
                is_new: false,
                rebased_from: None,
            }
        })
        .collect();
    let truncated = commits.len() > max;
    commits.truncate(max);
    Ok(ListedCommits { commits, truncated })
}

/// The commits in `head` that `exclude` doesn't reach, at most [`MAX_REV_LIST`].
async fn rev_list(
    runners: &ReviewGit,
    clone_path: &Path,
    head: &str,
    exclude: &[&str],
) -> Result<HashSet<String>, GitError> {
    let count = format!("--max-count={MAX_REV_LIST}");
    let excluded: Vec<String> = exclude.iter().map(|sha| format!("^{sha}")).collect();
    let mut args = vec!["rev-list", count.as_str(), head];
    args.extend(excluded.iter().map(String::as_str));
    args.push("--");
    let out = git(runners.local.as_ref(), &args, Some(clone_path), None, None).await?;
    Ok(out
        .lines()
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

/// How many commits `from..to` has, counting no further than `cap + 1`.
async fn count_commits(
    runners: &ReviewGit,
    clone_path: &Path,
    from: &str,
    to: &str,
    cap: usize,
) -> Result<usize, GitError> {
    let count = format!("--max-count={}", cap + 1);
    let range = format!("{from}..{to}");
    let out = git(
        runners.local.as_ref(),
        &["rev-list", "--count", &count, &range, "--"],
        Some(clone_path),
        None,
        None,
    )
    .await?;
    Ok(out.trim().parse().unwrap_or(0))
}

const GITLINK_MODE: &str = "160000";

fn is_null_oid(oid: &str) -> bool {
    !oid.is_empty() && oid.bytes().all(|b| b == b'0')
}

/// Downloads every blob the commits of `ranges` diff (both sides of each of
/// their changes, so the first commit's parent's versions too) in one batch,
/// unless more than `max_blobs` are missing. `log --raw --no-renames` names
/// them from the trees alone, without reading a blob.
async fn prefetch_ranges(
    runners: &ReviewGit,
    clone_path: &Path,
    ranges: &[(&str, &str)],
    max_blobs: usize,
) -> Result<bool, GitError> {
    let mut wanted: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let count = format!("--max-count={MAX_PATCH_ID_COMMITS}");
    for (from, to) in ranges {
        let range = format!("{from}..{to}");
        let out = git(
            runners.local.as_ref(),
            &[
                "log",
                "--raw",
                "--no-abbrev",
                "--no-renames",
                "--no-merges",
                "--format=",
                &count,
                &range,
                "--",
            ],
            Some(clone_path),
            None,
            None,
        )
        .await?;
        for line in out.lines() {
            // `:<old mode> <new mode> <old oid> <new oid> <status>\t<path>`
            let Some(meta) = line.strip_prefix(':') else {
                continue;
            };
            let parts: Vec<&str> = meta.split(' ').collect();
            let (Some(old_mode), Some(new_mode), Some(old_oid), Some(new_oid)) =
                (parts.first(), parts.get(1), parts.get(2), parts.get(3))
            else {
                continue;
            };
            for (mode, oid) in [(old_mode, old_oid), (new_mode, new_oid)] {
                if *mode != GITLINK_MODE
                    && !oid.is_empty()
                    && !is_null_oid(oid)
                    && seen.insert(oid.to_string())
                {
                    wanted.push(oid.to_string());
                }
            }
        }
    }
    if wanted.is_empty() {
        return Ok(true);
    }
    let checked = git(
        runners.local.as_ref(),
        &["cat-file", "--batch-check=%(objectname)"],
        Some(clone_path),
        None,
        Some(format!("{}\n", wanted.join("\n"))),
    )
    .await?;
    let missing: Vec<String> = checked
        .lines()
        .filter_map(|line| line.strip_suffix(" missing"))
        .map(String::from)
        .collect();
    if missing.len() > max_blobs {
        return Ok(false);
    }
    fetch_blobs(runners, clone_path, &missing).await?;
    Ok(true)
}

/// `git patch-id --stable` of each non-merge commit in `from..to`: commit sha → patch id.
async fn patch_ids(
    runners: &ReviewGit,
    clone_path: &Path,
    from: &str,
    to: &str,
) -> Result<HashMap<String, String>, GitError> {
    let range = format!("{from}..{to}");
    let mut args = vec!["log", "-p", "--no-merges"];
    args.extend(SAFE_DIFF_FLAGS);
    args.extend(["--format=commit %H", &range, "--"]);
    let log = git(runners.local.as_ref(), &args, Some(clone_path), None, None).await?;
    let mut ids = HashMap::new();
    if log.trim().is_empty() {
        return Ok(ids);
    }
    let out = git(
        runners.local.as_ref(),
        &["patch-id", "--stable"],
        Some(clone_path),
        None,
        Some(log),
    )
    .await?;
    for line in out.lines() {
        let mut parts = line.split(' ');
        if let (Some(patch_id), Some(commit)) = (parts.next(), parts.next())
            && !patch_id.is_empty()
            && !commit.is_empty()
        {
            ids.insert(commit.to_string(), patch_id.to_string());
        }
    }
    Ok(ids)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SinceCommits {
    pub commits: Vec<ReviewCommit>,
    pub removed: Vec<ReviewCommit>,
    pub truncated: bool,
    /// Rebased commits weren't matched to the reviewed ones (too many to compare), so each reads as new.
    pub rebase_match_skipped: bool,
}

/// Caps on matching rebased commits; tests lower them.
#[derive(Debug, Clone, Copy)]
pub struct MatchLimits {
    pub max_commits: usize,
    pub max_blobs: usize,
}

impl Default for MatchLimits {
    fn default() -> Self {
        Self {
            max_commits: MAX_PATCH_ID_COMMITS,
            max_blobs: MAX_PATCH_ID_BLOBS,
        }
    }
}

/// The reviewed commits by patch id, and today's commits' patch ids, or
/// `None` when either range is too big to match.
type PatchMatch = (HashMap<String, String>, HashMap<String, String>);

async fn match_rebased(
    runners: &ReviewGit,
    clone_path: &Path,
    range: &SinceRange,
    gone: &HashSet<String>,
    limits: MatchLimits,
) -> Result<Option<PatchMatch>, GitError> {
    let ranges = [
        (range.from_merge_base.as_str(), range.from_head.as_str()),
        (range.to_merge_base.as_str(), range.to_head.as_str()),
    ];
    let (before, now) = tokio::join!(
        count_commits(
            runners,
            clone_path,
            ranges[0].0,
            ranges[0].1,
            limits.max_commits
        ),
        count_commits(
            runners,
            clone_path,
            ranges[1].0,
            ranges[1].1,
            limits.max_commits
        ),
    );
    let small = before? <= limits.max_commits && now? <= limits.max_commits;
    if !small || !prefetch_ranges(runners, clone_path, &ranges, limits.max_blobs).await? {
        return Ok(None);
    }
    let old = patch_ids(
        runners,
        clone_path,
        &range.from_merge_base,
        &range.from_head,
    )
    .await?;
    let old_by_patch_id = old
        .into_iter()
        .filter(|(sha, _)| gone.contains(sha))
        .map(|(sha, id)| (id, sha))
        .collect();
    let new_patch_ids =
        patch_ids(runners, clone_path, &range.to_merge_base, &range.to_head).await?;
    Ok(Some((old_by_patch_id, new_patch_ids)))
}

/// The PR's commits now, each flagged with whether it is new since `from`,
/// plus the reviewed commits that no longer have a counterpart (dropped or
/// rewritten by a force-push). A commit re-created by a rebase is matched to
/// the reviewed one with the same patch id and isn't new, unless either range
/// is too big to match (`rebase_match_skipped`), when it reads as new.
pub async fn commits_since(
    runners: &ReviewGit,
    clone_path: &Path,
    range: &SinceRange,
    limits: MatchLimits,
) -> Result<SinceCommits, GitError> {
    let ListedCommits { commits, truncated } = list_commits(
        runners,
        clone_path,
        &range.to_merge_base,
        &range.to_head,
        MAX_COMMITS,
    )
    .await?;
    let unseen = rev_list(
        runners,
        clone_path,
        &range.to_head,
        &[&range.from_head, &range.to_merge_base],
    )
    .await?;
    let gone = rev_list(
        runners,
        clone_path,
        &range.from_head,
        &[&range.to_head, &range.from_merge_base],
    )
    .await?;

    // Only a rewrite can re-create a commit, so the patch ids are only worth
    // computing when reviewed commits have gone missing from the head.
    let mut old_by_patch_id = HashMap::new();
    let mut new_patch_ids = HashMap::new();
    let mut rebase_match_skipped = false;
    if !gone.is_empty() && !unseen.is_empty() {
        match match_rebased(runners, clone_path, range, &gone, limits).await {
            Ok(Some((old, new))) => {
                old_by_patch_id = old;
                new_patch_ids = new;
            }
            Ok(None) => rebase_match_skipped = true,
            Err(e) => {
                // Equivalence is a refinement: without it a rebased commit just reads as new.
                tracing::warn!("[review-workspaces] could not match rebased commits: {e}");
                rebase_match_skipped = true;
            }
        }
    }

    let mut matched: HashSet<String> = HashSet::new();
    let flagged = commits
        .into_iter()
        .map(|mut commit| {
            if !unseen.contains(&commit.sha) {
                return commit;
            }
            let rebased_from = new_patch_ids
                .get(&commit.sha)
                .and_then(|id| old_by_patch_id.get(id))
                .cloned();
            match rebased_from {
                Some(from) => {
                    matched.insert(from.clone());
                    commit.rebased_from = Some(from);
                }
                None => commit.is_new = true,
            }
            commit
        })
        .collect();

    let removed = if gone.is_empty() {
        Vec::new()
    } else {
        list_commits(
            runners,
            clone_path,
            &range.from_merge_base,
            &range.from_head,
            MAX_COMMITS,
        )
        .await?
        .commits
        .into_iter()
        .filter(|c| gone.contains(&c.sha) && !matched.contains(&c.sha))
        .collect()
    };
    Ok(SinceCommits {
        commits: flagged,
        removed,
        truncated,
        rebase_match_skipped,
    })
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

/// How a file's part in the PR changed since the review:
///  - `added`: the PR changes a file now that it didn't touch then;
///  - `modified`: the PR changed it then and changes it differently now;
///  - `reverted`: the PR changed it then and leaves it alone now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SinceStatus {
    Added,
    Modified,
    Reverted,
}

impl SinceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Reverted => "reverted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SinceFile {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: SinceStatus,
    /// Lines the author added and removed since the review, PR-only.
    pub additions: u64,
    pub deletions: u64,
    /// Either version is binary or over the size cap, so no counts or content.
    pub binary: bool,
    pub too_large: bool,
}

/// Blob ids at `sha` for `paths`, from the tree alone: no blob is needed.
async fn oids_at(
    runners: &ReviewGit,
    clone_path: &Path,
    sha: &str,
    paths: &[&str],
) -> Result<HashMap<String, String>, GitError> {
    if paths.is_empty() {
        return Ok(HashMap::new());
    }
    let mut args = vec![
        "--literal-pathspecs",
        "ls-tree",
        "-z",
        "--full-tree",
        sha,
        "--",
    ];
    args.extend(paths.iter().copied());
    let out = git(runners.local.as_ref(), &args, Some(clone_path), None, None).await?;
    Ok(parse_tree_entries(&out)
        .into_iter()
        .map(|e| (e.path, e.object))
        .collect())
}

/// A unified diff's lines, each saying whether it is inside a hunk: from an
/// `@@` line until the next file's `diff --git`. Only outside one are `---`
/// and `+++` file headers; inside, they are a removed `-- comment` or an added
/// `++i`.
fn diff_lines(patch: &str) -> impl Iterator<Item = (&str, bool)> {
    let mut in_hunk = false;
    patch.split('\n').map(move |line| {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
        }
        (line, in_hunk)
    })
}

/// A patch's change with its positions taken out: the removed and added lines
/// of each hunk, in order, and the lines that say a file is binary or changed
/// mode. Two of these are equal when the same edit was made, wherever it
/// landed.
pub fn change_signature(patch: &str) -> String {
    let mut kept: Vec<&str> = Vec::new();
    for (line, in_hunk) in diff_lines(patch) {
        if line.starts_with("@@") {
            kept.push("@@");
        } else if in_hunk {
            if line.starts_with('+') || line.starts_with('-') {
                kept.push(line);
            }
        } else if [
            "Binary files",
            "new file mode",
            "deleted file mode",
            "old mode",
            "new mode",
        ]
        .iter()
        .any(|p| line.starts_with(p))
        {
            kept.push(line);
        }
    }
    kept.join("\n")
}

async fn zero_context_patch(
    runners: &ReviewGit,
    clone_path: &Path,
    from: &str,
    to: &str,
    path: &str,
    old_path: Option<&str>,
) -> Result<String, GitError> {
    let range = format!("{from}..{to}");
    let mut args = vec!["--literal-pathspecs", "diff"];
    args.extend(SAFE_DIFF_FLAGS);
    args.extend(["-U0", "-M", &range, "--"]);
    match old_path {
        Some(old) if old != path => args.extend([old, path]),
        _ => args.push(path),
    }
    git(runners.local.as_ref(), &args, Some(clone_path), None, None).await
}

/// Where a listed file is read from at each of the four commits. They differ
/// only around renames: a file the PR renamed sits under its old name at the
/// merge-bases, and a rename the PR has since dropped leaves today's head with
/// the old name too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SincePaths {
    pub reviewed_base: String,
    pub reviewed_head: String,
    pub current_base: String,
    pub current_head: String,
}

/// A file [`files_since`] lists, before its line counts are known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinceEntry {
    pub path: String,
    pub old_path: Option<String>,
    pub status: SinceStatus,
    pub paths: SincePaths,
    /// Blob sizes on every side, for the size cap.
    pub sizes: Vec<u64>,
    pub binary: bool,
}

fn base_of(file: &ChangedFileWithSizes) -> &str {
    file.old_path.as_deref().unwrap_or(&file.path)
}

fn sizes_of(files: &[&ChangedFileWithSizes]) -> Vec<u64> {
    files
        .iter()
        .flat_map(|f| [f.old_size, f.new_size])
        .collect()
}

/// Pairs each file changed now with the same file as reviewed: by path, or
/// across a rename one side has and the other doesn't (the PR renamed it
/// since, or dropped its rename), so the move doesn't read as one file
/// reverted and another newly changed.
fn pair_files<'a>(
    before: &'a [ChangedFileWithSizes],
    now: &'a [ChangedFileWithSizes],
) -> Vec<(&'a ChangedFileWithSizes, &'a ChangedFileWithSizes)> {
    let before_by_path: HashMap<&str, &ChangedFileWithSizes> =
        before.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut pairs = Vec::new();
    let mut paired_before: HashSet<&str> = HashSet::new();
    let mut paired_now: HashSet<&str> = HashSet::new();
    let mut pair = |was: Option<&'a ChangedFileWithSizes>,
                    is: &'a ChangedFileWithSizes,
                    paired_before: &mut HashSet<&'a str>,
                    paired_now: &mut HashSet<&'a str>| {
        let Some(was) = was else { return };
        if paired_before.contains(was.path.as_str()) || paired_now.contains(is.path.as_str()) {
            return;
        }
        pairs.push((was, is));
        paired_before.insert(&was.path);
        paired_now.insert(&is.path);
    };
    for is in now {
        pair(
            before_by_path.get(is.path.as_str()).copied(),
            is,
            &mut paired_before,
            &mut paired_now,
        );
    }
    let unpaired_before: Vec<&ChangedFileWithSizes> = before
        .iter()
        .filter(|was| !paired_before.contains(was.path.as_str()))
        .collect();
    for is in now {
        if paired_now.contains(is.path.as_str()) {
            continue;
        }
        let was = unpaired_before.iter().copied().find(|was| {
            is.old_path.as_deref() == Some(was.path.as_str())
                || (was.old_path.is_some() && was.old_path.as_deref() == Some(is.path.as_str()))
        });
        pair(was, is, &mut paired_before, &mut paired_now);
    }
    pairs
}

/// The files whose PR-only change differs between the two ranges, with no
/// line counts yet. `changed` lists a range's changed files (cached by the
/// caller), and listing the reviewed range is also what downloads its blobs.
pub async fn files_since<F, Fut, E>(
    runners: &ReviewGit,
    clone_path: &Path,
    range: &SinceRange,
    changed: F,
) -> Result<Vec<SinceEntry>, E>
where
    F: Fn(String, String) -> Fut,
    Fut: Future<Output = Result<std::sync::Arc<Vec<ChangedFileWithSizes>>, E>>,
    E: From<GitError>,
{
    let (before, now) = tokio::join!(
        changed(range.from_merge_base.clone(), range.from_head.clone()),
        changed(range.to_merge_base.clone(), range.to_head.clone()),
    );
    let (before, now) = (before?, now?);
    let pairs = pair_files(&before, &now);
    let paired_before: HashSet<&str> = pairs.iter().map(|(was, _)| was.path.as_str()).collect();
    let paired_now: HashSet<&str> = pairs.iter().map(|(_, is)| is.path.as_str()).collect();

    let same_base = range.from_merge_base == range.to_merge_base;
    let was_heads: Vec<&str> = pairs.iter().map(|(was, _)| was.path.as_str()).collect();
    let is_heads: Vec<&str> = pairs.iter().map(|(_, is)| is.path.as_str()).collect();
    let was_bases = if same_base {
        Vec::new()
    } else {
        unique(pairs.iter().map(|(was, _)| base_of(was)).collect())
    };
    let is_bases = if same_base {
        Vec::new()
    } else {
        unique(pairs.iter().map(|(_, is)| base_of(is)).collect())
    };
    let (from_head_oids, to_head_oids, from_base_oids, to_base_oids) = tokio::join!(
        oids_at(runners, clone_path, &range.from_head, &was_heads),
        oids_at(runners, clone_path, &range.to_head, &is_heads),
        oids_at(runners, clone_path, &range.from_merge_base, &was_bases),
        oids_at(runners, clone_path, &range.to_merge_base, &is_bases),
    );
    let (from_head_oids, to_head_oids, from_base_oids, to_base_oids) = (
        from_head_oids?,
        to_head_oids?,
        from_base_oids?,
        to_base_oids?,
    );

    let mut out = Vec::new();
    for (was, is) in &pairs {
        let moved = was.path != is.path || was.old_path != is.old_path;
        let head_same = from_head_oids.get(&was.path) == to_head_oids.get(&is.path);
        let base_same =
            same_base || from_base_oids.get(base_of(was)) == to_base_oids.get(base_of(is));
        let differs = if moved {
            true
        } else if base_same {
            !head_same
        } else {
            let (a, b) = tokio::join!(
                zero_context_patch(
                    runners,
                    clone_path,
                    &range.from_merge_base,
                    &range.from_head,
                    &was.path,
                    was.old_path.as_deref(),
                ),
                zero_context_patch(
                    runners,
                    clone_path,
                    &range.to_merge_base,
                    &range.to_head,
                    &is.path,
                    is.old_path.as_deref(),
                ),
            );
            change_signature(&a?) != change_signature(&b?)
        };
        if !differs {
            continue;
        }
        out.push(SinceEntry {
            path: is.path.clone(),
            old_path: is.old_path.clone(),
            status: SinceStatus::Modified,
            paths: SincePaths {
                reviewed_base: base_of(was).to_string(),
                reviewed_head: was.path.clone(),
                current_base: base_of(is).to_string(),
                current_head: is.path.clone(),
            },
            sizes: sizes_of(&[was, is]),
            binary: was.binary || is.binary,
        });
    }
    for file in now.iter() {
        if paired_now.contains(file.path.as_str()) {
            continue;
        }
        // Untouched by the PR when reviewed: under whatever name the base had for it.
        let before = base_of(file).to_string();
        out.push(SinceEntry {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            status: SinceStatus::Added,
            paths: SincePaths {
                reviewed_base: before.clone(),
                reviewed_head: before.clone(),
                current_base: before,
                current_head: file.path.clone(),
            },
            sizes: sizes_of(&[file]),
            binary: file.binary,
        });
    }
    for file in before.iter() {
        if paired_before.contains(file.path.as_str()) {
            continue;
        }
        // Left alone now: today's head has it under the base's name.
        let base = base_of(file).to_string();
        out.push(SinceEntry {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            status: SinceStatus::Reverted,
            paths: SincePaths {
                reviewed_base: base.clone(),
                reviewed_head: file.path.clone(),
                current_base: base.clone(),
                current_head: base,
            },
            sizes: sizes_of(&[file]),
            binary: file.binary,
        });
    }
    out.sort_by(|a, b| locale_compare(&a.path, &b.path));
    Ok(out)
}

fn unique(paths: Vec<&str>) -> Vec<&str> {
    let mut seen = HashSet::new();
    paths.into_iter().filter(|p| seen.insert(*p)).collect()
}

/// Close to JavaScript's `localeCompare` for paths: case folded first, then
/// the raw order to break ties.
fn locale_compare(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

/// How the reviewed version on the left of a since-review view was arrived at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum CarriedMode {
    /// The base didn't move: the reviewed file exactly as it was.
    Direct,
    /// The reviewed change, three-way merged onto today's merge-base.
    Carried,
    /// Upstream rewrote what the PR changed, so the reviewed file is shown as
    /// it was, upstream lines and all.
    UpstreamIncluded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SinceFileView {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: SinceStatus,
    pub mode: CarriedMode,
    /// The reviewed version, carried onto today's base; `None` when there was no file.
    pub original: Option<FileAtSide>,
    /// The file at today's head; `None` when the PR deletes it.
    pub modified: Option<FileAtSide>,
    /// Unified diff of `original` → `modified`; empty when they match or can't be diffed.
    pub patch: String,
    pub additions: u64,
    pub deletions: u64,
}

fn same_text(a: Option<&FileAtSide>, b: Option<&FileAtSide>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a.content == b.content && !a.binary && !b.binary,
        (a, b) => a.is_none() && b.is_none(),
    }
}

fn unreadable(f: Option<&FileAtSide>) -> bool {
    f.is_some_and(|f| f.binary || f.too_large)
}

fn scratch_dir() -> Result<tempfile::TempDir, ReviewGitError> {
    Ok(tempfile::Builder::new().prefix("yarvis-since-").tempdir()?)
}

/// The reviewed file moved onto today's merge-base: the old PR change applied
/// to the new base's version with `git merge-file`, so upstream edits
/// elsewhere in the file show up on both sides and cancel out.
async fn carry_onto(
    runners: &ReviewGit,
    base: Option<FileAtSide>,
    reviewed: Option<FileAtSide>,
    current: Option<FileAtSide>,
) -> Result<(Option<FileAtSide>, CarriedMode), ReviewGitError> {
    // The old change didn't touch the file: it reads as today's base does.
    if same_text(base.as_ref(), reviewed.as_ref()) {
        return Ok((current, CarriedMode::Carried));
    }
    // Upstream didn't touch it, or made the same edit: the reviewed file stands.
    if same_text(base.as_ref(), current.as_ref()) || same_text(reviewed.as_ref(), current.as_ref())
    {
        return Ok((reviewed, CarriedMode::Carried));
    }
    let (Some(base), Some(reviewed_file), Some(current)) = (&base, &reviewed, &current) else {
        return Ok((reviewed, CarriedMode::UpstreamIncluded));
    };
    if [base, reviewed_file, current]
        .iter()
        .any(|f| f.binary || f.too_large)
    {
        return Ok((reviewed, CarriedMode::UpstreamIncluded));
    }
    let dir = scratch_dir()?;
    let files = [
        (dir.path().join("current"), &current.content),
        (dir.path().join("base"), &base.content),
        (dir.path().join("other"), &reviewed_file.content),
    ];
    for (path, content) in &files {
        tokio::fs::write(path, content).await?;
    }
    let mut args = vec!["merge-file".to_string(), "-p".into(), "--".into()];
    args.extend(files.iter().map(|(p, _)| p.to_string_lossy().into_owned()));
    let res = runners
        .local
        .run(args, GitRunOptions::in_dir(dir.path()))
        .await?;
    // Exit 0 is a clean merge; a positive code counts conflicts.
    if res.exit_code != 0 {
        return Ok((reviewed, CarriedMode::UpstreamIncluded));
    }
    let size = res.stdout.len() as u64;
    Ok((
        Some(FileAtSide {
            content: res.stdout,
            binary: false,
            too_large: false,
            size,
        }),
        CarriedMode::Carried,
    ))
}

/// Counts the `+` and `-` lines of a unified diff, leaving out its headers.
pub fn count_changes(patch: &str) -> (u64, u64) {
    let (mut additions, mut deletions) = (0, 0);
    for (line, in_hunk) in diff_lines(patch) {
        if !in_hunk {
            continue;
        }
        if line.starts_with('+') {
            additions += 1;
        } else if line.starts_with('-') {
            deletions += 1;
        }
    }
    (additions, deletions)
}

/// A unified diff of two texts, labelled with `path`: `git diff --no-index`
/// on scratch files, with its own headers swapped for ones naming the file.
pub async fn diff_texts(
    runners: &ReviewGit,
    path: &str,
    before: Option<&str>,
    after: Option<&str>,
) -> Result<String, ReviewGitError> {
    if before == after {
        return Ok(String::new());
    }
    let dir = scratch_dir()?;
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    if let Some(before) = before {
        tokio::fs::write(&a, before).await?;
    }
    if let Some(after) = after {
        tokio::fs::write(&b, after).await?;
    }
    let side = |text: Option<&str>, file: &Path| match text {
        None => "/dev/null".to_string(),
        Some(_) => file.to_string_lossy().into_owned(),
    };
    let mut args: Vec<String> = vec!["diff".into(), "--no-index".into()];
    args.extend(SAFE_DIFF_FLAGS.map(String::from));
    args.extend(["--".into(), side(before, &a), side(after, &b)]);
    let res = runners
        .local
        .run(args, GitRunOptions::in_dir(dir.path()))
        .await?;
    // `--no-index` exits 1 when the files differ.
    if res.exit_code != 0 && res.exit_code != 1 {
        return Err(ReviewGitError::Other(format!(
            "git diff --no-index failed ({}): {}",
            res.exit_code,
            res.stderr.trim()
        )));
    }
    let Some(hunks) = res.stdout.find("\n@@") else {
        return Ok(String::new());
    };
    let old = if before.is_none() {
        "/dev/null".to_string()
    } else {
        format!("a/{path}")
    };
    let new = if after.is_none() {
        "/dev/null".to_string()
    } else {
        format!("b/{path}")
    };
    Ok(format!("--- {old}\n+++ {new}{}", &res.stdout[hunks..]))
}

/// One file's since-review view: the reviewed version, carried onto today's
/// base, against today's head. `read` reads a file at a commit (fetching a
/// missing blob); `entry` is the file's row from [`files_since`].
pub async fn file_since<R, Fut, E>(
    runners: &ReviewGit,
    range: &SinceRange,
    entry: &SinceEntry,
    read: R,
) -> Result<SinceFileView, E>
where
    R: Fn(String, String) -> Fut,
    Fut: Future<Output = Result<Option<FileAtSide>, E>>,
    E: From<ReviewGitError>,
{
    assert_safe_repo_path(&entry.path).map_err(|e| E::from(e.into()))?;
    let p = &entry.paths;
    let (base, reviewed, current, modified) = tokio::join!(
        read(range.from_merge_base.clone(), p.reviewed_base.clone()),
        read(range.from_head.clone(), p.reviewed_head.clone()),
        read(range.to_merge_base.clone(), p.current_base.clone()),
        read(range.to_head.clone(), p.current_head.clone()),
    );
    let (base, reviewed, current, modified) = (base?, reviewed?, current?, modified?);
    let (original, mode) = if range.from_merge_base == range.to_merge_base {
        (reviewed, CarriedMode::Direct)
    } else {
        carry_onto(runners, base, reviewed, current).await?
    };
    let diffable = !unreadable(original.as_ref()) && !unreadable(modified.as_ref());
    let patch = if diffable {
        diff_texts(
            runners,
            &entry.path,
            original.as_ref().map(|f| f.content.as_str()),
            modified.as_ref().map(|f| f.content.as_str()),
        )
        .await?
    } else {
        String::new()
    };
    let (additions, deletions) = count_changes(&patch);
    Ok(SinceFileView {
        path: entry.path.clone(),
        old_path: entry.old_path.clone(),
        status: entry.status,
        mode,
        original,
        modified,
        patch,
        additions,
        deletions,
    })
}

/// Whether a file's sizes on any side rule out reading it whole.
pub fn over_cap(sizes: &[u64]) -> bool {
    sizes.iter().any(|s| *s > MAX_FILE_BYTES)
}

/// Whether `from_head..to_head` is a plain fast-forward (no history rewritten).
pub async fn fast_forward(
    runners: &ReviewGit,
    clone_path: &Path,
    range: &SinceRange,
) -> Result<bool, GitError> {
    is_ancestor(runners, clone_path, &range.from_head, &range.to_head).await
}

// ---------------------------------------------------------------------------
// One commit's own diff
// ---------------------------------------------------------------------------

/// The commit a commit is diffed against: its first parent, or the empty tree for a root.
pub fn parent_of(commit: &ReviewCommit) -> String {
    commit
        .parents
        .first()
        .cloned()
        .unwrap_or_else(|| EMPTY_TREE.to_string())
}

#[cfg(test)]
#[path = "since_review_tests.rs"]
mod tests;
