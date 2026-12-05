//! The reads built on a PR's last review: what changed since (files and
//! commits), one file's interdiff, the PR's commits and one commit's own
//! diff. The git is in `since_review`; this resolves which commits to
//! compare, from the PR row and its marks, and caches the answers by sha.
//!
//! Ported from the read half of `sidecar/src/reviewWorkspaces/reviewMarks.ts`
//! and its routes in `routes.ts`.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Path, State as AxumState};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_git::git;

use super::cache::strings_size;
use super::git::{ChangeStatus, FileAtSide, assert_safe_repo_path, file_diff_between};
use super::patch_files::{BoxError, PatchSource, PatchText, size_text};
use super::review_marks::latest_mark;
use super::routes_support::{fail, from_query, pr_ids};
use super::service::{
    ChangedFile, ReadyPr, ReviewDeps, ReviewResult, ReviewWorkspaceError, cached_file_at,
    changed_files, classify_bulk, require_ready_pr, review_deps,
};
use super::since_review::{
    CarriedMode, ListedCommits, MAX_COMMITS, MAX_COUNTED_FILES, MatchLimits, ReviewCommit,
    SinceCommits, SinceEntry, SinceFile, SinceFileView, SinceRange, commits_since, ensure_commit,
    fast_forward, file_since, files_since, is_ancestor, list_commits, merge_base_of, over_cap,
    parent_of,
};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::QueryPairs;
use crate::features::pr::review_marks::{
    PrReviewMark, ReviewMarkResponse, find_review_mark, set_mark_merge_base,
};
use crate::features::pr::types::is_commit_sha;
use crate::features::workspaces::files::MAX_FILE_BYTES;

/// Commit messages read for an agent; past this, the rest are listed by subject only.
const MAX_COMMIT_MESSAGES: usize = 50;

/// The commits to compare: the reviewed head (`from`, else the last mark's)
/// and its merge-base, against the checkout's. `from` has to be a commit a
/// review of this PR was recorded at, so a request can't make the clone
/// fetch, or compare from, an arbitrary sha. The reviewed commit is fetched if
/// the clone lacks it, without the clone lock and without pinning it, which
/// the mark's recording and each refresh do. Its merge-base is the mark's
/// when it recorded one that is an ancestor of it; otherwise it is worked out
/// against today's base tip, which gives the same answer for a base that has
/// only moved forward since, and is stored on a mark that had none.
async fn resolve_range(
    state: &AppState,
    ready: &ReadyPr,
    deps: &dyn ReviewDeps,
    from: Option<&str>,
) -> ReviewResult<(SinceRange, PrReviewMark)> {
    let db = state.db.pool()?;
    let mark = match from {
        Some(from) => find_review_mark(db, &ready.pr.pr_ref, from).await?,
        None => latest_mark(state, &ready.pr.pr_ref, deps).await?,
    };
    let Some(mark) = mark else {
        return Err(match from {
            Some(_) => {
                ReviewWorkspaceError::bad_request("from must be a commit a review was recorded at")
            }
            None => {
                ReviewWorkspaceError::not_found("no review of this pull request is recorded yet")
            }
        });
    };
    let from_head = mark.head_sha.clone();
    if !ensure_commit(&ready.runners, &ready.clone_path, &from_head).await? {
        return Err(ReviewWorkspaceError::not_found(format!(
            "the reviewed commit {} can no longer be fetched",
            &from_head[..from_head.len().min(12)]
        )));
    }
    let mut from_merge_base = mark.merge_base_sha.clone();
    // A recorded merge-base came from a client; it counts only if it is one.
    if let Some(base) = &from_merge_base
        && !is_ancestor(&ready.runners, &ready.clone_path, base, &from_head).await?
    {
        from_merge_base = None;
    }
    let from_merge_base = match from_merge_base {
        Some(base) => base,
        None => {
            let base_tip = ready
                .pr
                .base_sha
                .as_deref()
                .unwrap_or(&ready.merge_base_sha);
            let Some(base) =
                merge_base_of(&ready.runners, &ready.clone_path, base_tip, &from_head).await?
            else {
                return Err(ReviewWorkspaceError::conflict(
                    "the reviewed commit shares no history with the base",
                ));
            };
            set_mark_merge_base(db, mark.id, &base).await?;
            base
        }
    };
    Ok((
        SinceRange {
            from_head,
            from_merge_base,
            to_head: ready.head_sha.clone(),
            to_merge_base: ready.merge_base_sha.clone(),
        },
        mark,
    ))
}

fn range_key(ready: &ReadyPr, r: &SinceRange) -> String {
    format!(
        "{}:{}..{}:{}..{}",
        ready.clone_path.display(),
        r.from_merge_base,
        r.from_head,
        r.to_merge_base,
        r.to_head
    )
}

async fn since_entries(
    state: &AppState,
    ready: &ReadyPr,
    range: &SinceRange,
) -> ReviewResult<Arc<Vec<SinceEntry>>> {
    let key = format!("since:{}", range_key(ready, range));
    state
        .review_workspaces
        .cache
        .get(
            &key,
            || {
                files_since(
                    &ready.runners,
                    &ready.clone_path,
                    range,
                    |from, to| async move {
                        changed_files(state, &ready.runners, &ready.clone_path, &from, &to).await
                    },
                )
            },
            |entries: &Vec<SinceEntry>| {
                strings_size(entries.iter().map(|e| e.path.as_str())) + entries.len() * 128
            },
        )
        .await
}

async fn since_view(
    state: &AppState,
    ready: &ReadyPr,
    range: &SinceRange,
    entry: &SinceEntry,
) -> ReviewResult<Arc<SinceFileView>> {
    let key = format!("since-file:{}:{}", range_key(ready, range), entry.path);
    state
        .review_workspaces
        .cache
        .get(
            &key,
            || {
                file_since(&ready.runners, range, entry, |sha, path| async move {
                    let file = cached_file_at(state, ready, &sha, &path, true).await?;
                    Ok::<_, ReviewWorkspaceError>(file.map(|f| f.as_ref().clone()))
                })
            },
            |view: &SinceFileView| {
                view.original.as_ref().map_or(0, |f| f.content.len())
                    + view.modified.as_ref().map_or(0, |f| f.content.len())
                    + view.patch.len()
                    + 128
            },
        )
        .await
}

async fn since_commits(
    state: &AppState,
    ready: &ReadyPr,
    range: &SinceRange,
) -> ReviewResult<Arc<SinceCommits>> {
    let key = format!("since-commits:{}", range_key(ready, range));
    state
        .review_workspaces
        .cache
        .get(
            &key,
            || async {
                Ok::<_, ReviewWorkspaceError>(
                    commits_since(
                        &ready.runners,
                        &ready.clone_path,
                        range,
                        MatchLimits::default(),
                    )
                    .await?,
                )
            },
            |c: &SinceCommits| (c.commits.len() + c.removed.len()) * 256,
        )
        .await
}

fn unreadable(entry: &SinceEntry) -> bool {
    entry.binary || over_cap(&entry.sizes)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SinceReview {
    pub from_head_sha: String,
    pub to_head_sha: String,
    pub from_merge_base: String,
    pub to_merge_base: String,
    /// History was rewritten: the reviewed head isn't in today's head (a rebase or force-push).
    pub rebased: bool,
    /// The merge-base moved: a rebase onto, or a merge of, a newer base.
    pub base_moved: bool,
    /// The mark this compares from: the last review's, or the one `from` named.
    pub mark: ReviewMarkResponse,
    pub files: Vec<SinceFile>,
    /// More files changed than were counted; the rest list with zero counts.
    pub files_truncated: bool,
    /// Today's commits, each flagged with whether it is new since the review.
    pub commits: Vec<ReviewCommit>,
    /// Reviewed commits with no counterpart in today's head: dropped or rewritten.
    pub removed_commits: Vec<ReviewCommit>,
    pub commits_truncated: bool,
    /// Too many commits to match rebased ones to what was reviewed: each
    /// rewritten commit reads as new.
    pub rebase_match_skipped: bool,
}

/// What changed in the PR's own change since the last review (or since
/// `from`): the files whose change differs, with interdiff line counts, and
/// the commits. Upstream changes brought in by a rebase or merge are left
/// out; see `since_review` for how.
pub async fn review_since_review(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
    from: Option<&str>,
) -> ReviewResult<SinceReview> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    let (range, mark) = resolve_range(state, &ready, deps, from).await?;
    let entries = since_entries(state, &ready, &range).await?;
    let mut files = Vec::with_capacity(entries.len());
    let mut counted = 0;
    // Serial on purpose, like the patch reads: each view is a few local git calls.
    for entry in entries.iter() {
        let skip = unreadable(entry);
        let view = if !skip && counted < MAX_COUNTED_FILES {
            counted += 1;
            Some(since_view(state, &ready, &range, entry).await?)
        } else {
            None
        };
        files.push(SinceFile {
            path: entry.path.clone(),
            old_path: entry.old_path.clone(),
            status: entry.status,
            additions: view.as_ref().map_or(0, |v| v.additions),
            deletions: view.as_ref().map_or(0, |v| v.deletions),
            binary: entry.binary,
            too_large: !entry.binary && over_cap(&entry.sizes),
        });
    }
    let commits = since_commits(state, &ready, &range).await?;
    let readable = entries.iter().filter(|e| !unreadable(e)).count();
    Ok(SinceReview {
        rebased: !fast_forward(&ready.runners, &ready.clone_path, &range).await?,
        base_moved: range.from_merge_base != range.to_merge_base,
        mark: ReviewMarkResponse::from(&mark),
        files,
        files_truncated: readable > counted,
        commits: commits.commits.clone(),
        removed_commits: commits.removed.clone(),
        commits_truncated: commits.truncated,
        rebase_match_skipped: commits.rebase_match_skipped,
        from_head_sha: range.from_head,
        to_head_sha: range.to_head,
        from_merge_base: range.from_merge_base,
        to_merge_base: range.to_merge_base,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SinceFileRead {
    pub from_head_sha: String,
    pub to_head_sha: String,
    #[serde(flatten)]
    pub view: SinceFileView,
    pub too_large: bool,
}

/// One file's interdiff since the last review (or `from`); 404 unless the
/// file is listed there.
pub async fn review_since_review_file(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    path: &str,
    deps: &dyn ReviewDeps,
    from: Option<&str>,
) -> ReviewResult<SinceFileRead> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    let (range, _) = resolve_range(state, &ready, deps, from).await?;
    let entries = since_entries(state, &ready, &range).await?;
    let Some(entry) = entries.iter().find(|e| e.path == path) else {
        return Err(ReviewWorkspaceError::not_found(format!(
            "{path} hasn't changed since the review"
        )));
    };
    if unreadable(entry) {
        // Nothing is carried for a file that can't be read: past a base move
        // it is the reviewed file as it was, upstream lines and all.
        let mode = if range.from_merge_base == range.to_merge_base {
            CarriedMode::Direct
        } else {
            CarriedMode::UpstreamIncluded
        };
        return Ok(SinceFileRead {
            from_head_sha: range.from_head,
            to_head_sha: range.to_head,
            view: SinceFileView {
                path: entry.path.clone(),
                old_path: entry.old_path.clone(),
                status: entry.status,
                mode,
                original: None,
                modified: None,
                patch: String::new(),
                additions: 0,
                deletions: 0,
            },
            too_large: !entry.binary,
        });
    }
    let view = since_view(state, &ready, &range, entry).await?;
    Ok(SinceFileRead {
        from_head_sha: range.from_head,
        to_head_sha: range.to_head,
        view: view.as_ref().clone(),
        too_large: false,
    })
}

async fn pr_commits(state: &AppState, ready: &ReadyPr) -> ReviewResult<Arc<ListedCommits>> {
    let key = format!(
        "commits:{}:{}..{}",
        ready.clone_path.display(),
        ready.merge_base_sha,
        ready.head_sha
    );
    state
        .review_workspaces
        .cache
        .get(
            &key,
            || async {
                Ok::<_, ReviewWorkspaceError>(
                    list_commits(
                        &ready.runners,
                        &ready.clone_path,
                        &ready.merge_base_sha,
                        &ready.head_sha,
                        MAX_COMMITS,
                    )
                    .await?,
                )
            },
            |c: &ListedCommits| c.commits.len() * 256,
        )
        .await
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrCommits {
    pub head_sha: String,
    pub merge_base_sha: String,
    /// The reviewed head `is_new` is measured from; `None` when nothing is recorded.
    pub from_head_sha: Option<String>,
    pub commits: Vec<ReviewCommit>,
    pub truncated: bool,
}

/// The PR's commits, `merge-base..head`, newest first. With a last review (or
/// `from`), each says whether it is new since; without one, none is.
pub async fn review_commits(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
    from: Option<&str>,
) -> ReviewResult<PrCommits> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    let range = match resolve_range(state, &ready, deps, from).await {
        Ok((range, _)) => Some(range),
        // No mark, or a reviewed commit that's gone, still leaves a list worth showing.
        Err(e) if e.status().is_some() && from.is_none() => None,
        Err(e) => return Err(e),
    };
    let Some(range) = range else {
        let listed = pr_commits(state, &ready).await?;
        return Ok(PrCommits {
            head_sha: ready.head_sha,
            merge_base_sha: ready.merge_base_sha,
            from_head_sha: None,
            commits: listed.commits.clone(),
            truncated: listed.truncated,
        });
    };
    let since = since_commits(state, &ready, &range).await?;
    Ok(PrCommits {
        head_sha: ready.head_sha,
        merge_base_sha: ready.merge_base_sha,
        from_head_sha: Some(range.from_head),
        commits: since.commits.clone(),
        truncated: since.truncated,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitFiles {
    pub sha: String,
    pub parent_sha: String,
    pub files: Vec<ChangedFile>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitFileDiff {
    pub sha: String,
    pub parent_sha: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub status: ChangeStatus,
    /// The file at the commit's first parent; `None` when the commit added it.
    pub original: Option<FileAtSide>,
    /// The file at the commit; `None` when the commit deleted it.
    pub modified: Option<FileAtSide>,
    pub patch: String,
    pub too_large: bool,
}

/// One commit's files, or with a path that file's two sides.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum CommitDiff {
    Files(CommitFiles),
    File(CommitFileDiff),
}

/// One of the PR's commits, diffed against its first parent: its files, or
/// with `path` that file's two versions and patch. Only a commit in the PR's
/// own `merge-base..head` is read, so a sha from the request can't name
/// anything else in the clone.
pub async fn review_commit_diff(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    sha: &str,
    path: Option<&str>,
    deps: &dyn ReviewDeps,
) -> ReviewResult<CommitDiff> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    let listed = pr_commits(state, &ready).await?;
    let Some(commit) = listed.commits.iter().find(|c| c.sha == sha) else {
        return Err(ReviewWorkspaceError::not_found(
            "that commit isn't part of this pull request",
        ));
    };
    let parent_sha = parent_of(commit);
    let files = changed_files(state, &ready.runners, &ready.clone_path, &parent_sha, sha).await?;
    let Some(path) = path else {
        return Ok(CommitDiff::Files(CommitFiles {
            sha: sha.to_string(),
            parent_sha,
            files: files.iter().map(ChangedFile::from).collect(),
        }));
    };
    let Some(file) = files.iter().find(|f| f.path == path) else {
        return Err(ReviewWorkspaceError::not_found(format!(
            "{path} isn't changed by that commit"
        )));
    };
    let mut diff = CommitFileDiff {
        sha: sha.to_string(),
        parent_sha: parent_sha.clone(),
        path: path.to_string(),
        old_path: file.old_path.clone(),
        status: file.status,
        original: None,
        modified: None,
        patch: String::new(),
        too_large: false,
    };
    if file.binary || file.old_size > MAX_FILE_BYTES || file.new_size > MAX_FILE_BYTES {
        diff.too_large = !file.binary;
        return Ok(CommitDiff::File(diff));
    }
    let old_path = file.old_path.as_deref().unwrap_or(path);
    let original = async {
        if file.status == ChangeStatus::Added {
            return Ok(None);
        }
        cached_file_at(state, &ready, &parent_sha, old_path, true).await
    };
    let modified = async {
        if file.status == ChangeStatus::Deleted {
            return Ok(None);
        }
        cached_file_at(state, &ready, sha, path, true).await
    };
    let patch_key = format!(
        "diff:{}:{parent_sha}..{sha}:{path}",
        ready.clone_path.display()
    );
    let patch = state.review_workspaces.cache.get(
        &patch_key,
        || async {
            Ok::<_, ReviewWorkspaceError>(
                file_diff_between(
                    ready.runners.local.as_ref(),
                    &ready.clone_path,
                    &parent_sha,
                    sha,
                    path,
                    file.old_path.as_deref(),
                )
                .await?,
            )
        },
        |p: &String| p.len() + 64,
    );
    let (original, modified, patch) = tokio::join!(original, modified, patch);
    diff.original = original?.map(|f| f.as_ref().clone());
    diff.modified = modified?.map(|f| f.as_ref().clone());
    diff.patch = patch?.as_ref().clone();
    Ok(CommitDiff::File(diff))
}

/// What [`review_since_sources`] needs of a since-review answer, so both
/// describe the same four commits.
pub struct SinceSourcesInput<'a> {
    pub from_head_sha: &'a str,
    pub from_merge_base: &'a str,
    pub to_head_sha: &'a str,
    pub to_merge_base: &'a str,
    pub commits: &'a [ReviewCommit],
    pub removed_commits: &'a [ReviewCommit],
}

impl<'a> From<&'a SinceReview> for SinceSourcesInput<'a> {
    fn from(since: &'a SinceReview) -> Self {
        Self {
            from_head_sha: &since.from_head_sha,
            from_merge_base: &since.from_merge_base,
            to_head_sha: &since.to_head_sha,
            to_merge_base: &since.to_merge_base,
            commits: &since.commits,
            removed_commits: &since.removed_commits,
        }
    }
}

pub struct SinceSources {
    pub sources: Vec<PatchSource>,
    /// Full commit messages of the new and removed commits, by sha.
    pub messages: HashMap<String, String>,
}

/// Each listed file, with its interdiff read when it is written out, and the
/// full message of each new and removed commit, for an agent reading what
/// changed since a review. 409 when the checkout has moved since `since` was
/// read. Nothing is left out: a binary file has no interdiff, nor does one
/// with a version too large to read whole, and the source says which.
pub async fn review_since_sources(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
    since: SinceSourcesInput<'_>,
) -> ReviewResult<SinceSources> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    if ready.head_sha != since.to_head_sha {
        return Err(ReviewWorkspaceError::conflict(
            "the checkout moved while reading what changed",
        ));
    }
    let range = SinceRange {
        from_head: since.from_head_sha.to_string(),
        from_merge_base: since.from_merge_base.to_string(),
        to_head: since.to_head_sha.to_string(),
        to_merge_base: since.to_merge_base.to_string(),
    };
    let entries = since_entries(state, &ready, &range).await?;
    let paths: Vec<String> = entries.iter().map(|e| e.path.clone()).collect();
    let bulk = classify_bulk(
        state,
        &ready.runners,
        &ready.clone_path,
        &range.to_merge_base,
        &range.to_head,
        &paths,
    )
    .await;
    let sources = entries
        .iter()
        .map(|entry| {
            let class = bulk.get(&entry.path).cloned().unwrap_or_default();
            let unavailable = (!entry.binary && over_cap(&entry.sizes)).then(|| {
                format!(
                    "a version is over {}, too large to compare",
                    size_text(MAX_FILE_BYTES as usize)
                )
            });
            let (state, ready, range, entry_for_read) =
                (state.clone(), ready.clone(), range.clone(), entry.clone());
            PatchSource {
                path: entry.path.clone(),
                old_path: entry.old_path.clone(),
                status: entry.status.as_str().to_string(),
                additions: 0,
                deletions: 0,
                binary: entry.binary,
                unavailable,
                skim: class.skim,
                marked_by_pr: class.marked_by_pr,
                read: Arc::new(move || {
                    let (state, ready, range, entry) = (
                        state.clone(),
                        ready.clone(),
                        range.clone(),
                        entry_for_read.clone(),
                    );
                    Box::pin(async move {
                        let view = since_view(&state, &ready, &range, &entry)
                            .await
                            .map_err(|e| -> BoxError { e.to_string().into() })?;
                        Ok(PatchText {
                            patch: view.patch.clone(),
                            complete: true,
                            additions: Some(view.additions),
                            deletions: Some(view.deletions),
                        })
                    })
                }),
            }
        })
        .collect();

    let shas: Vec<&str> = since
        .commits
        .iter()
        .filter(|c| c.is_new)
        .chain(since.removed_commits)
        .map(|c| c.sha.as_str())
        .filter(|sha| is_commit_sha(sha))
        .take(MAX_COMMIT_MESSAGES)
        .collect();
    let mut messages = HashMap::new();
    if !shas.is_empty() {
        let mut args = vec!["log", "--no-walk=unsorted", "--format=%H%x1f%B%x1e"];
        args.extend(shas.iter().copied());
        args.push("--");
        let out = git(
            ready.runners.local.as_ref(),
            &args,
            Some(&ready.clone_path),
            None,
            None,
        )
        .await?;
        for record in out.split('\x1e') {
            let record = record.strip_prefix('\n').unwrap_or(record);
            if let Some((sha, body)) = record.split_once('\x1f')
                && !sha.is_empty()
            {
                messages.insert(sha.to_string(), body.trim().to_string());
            }
        }
    }
    Ok(SinceSources { sources, messages })
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// The since-review and commit routes, merged into `review_workspaces::routes::router`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/{id}/prs/{pr_id}/since-review", get(since_review_route))
        .route("/{id}/prs/{pr_id}/since-review/file", get(since_file_route))
        .route("/{id}/prs/{pr_id}/commits", get(commits_route))
        .route(
            "/{id}/prs/{pr_id}/commits/{sha}/diff",
            get(commit_diff_route),
        )
}

/// What the PR's own change did since the last review, or since `?from=<sha>`.
async fn since_review_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let from = from_query(&query)?;
    let deps = review_deps(&state);
    let read = review_since_review(&state, id, pr_id, deps.as_ref(), from.as_deref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(read)))
}

async fn since_file_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let from = from_query(&query)?;
    let path = query.get("path").unwrap_or_default();
    assert_safe_repo_path(path).map_err(|e| ApiError::bad_request(e.to_string()))?;
    let deps = review_deps(&state);
    let read = review_since_review_file(&state, id, pr_id, path, deps.as_ref(), from.as_deref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(read)))
}

async fn commits_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let from = from_query(&query)?;
    let deps = review_deps(&state);
    let read = review_commits(&state, id, pr_id, deps.as_ref(), from.as_deref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(read)))
}

/// One commit's own diff: its files, or with `?path=` that file's two sides.
async fn commit_diff_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id, sha)): Path<(String, String, String)>,
    query: QueryPairs,
) -> ApiResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    if !is_commit_sha(&sha) {
        return Err(ApiError::bad_request("not a commit sha"));
    }
    let path = query.get("path");
    if let Some(path) = path {
        assert_safe_repo_path(path).map_err(|e| ApiError::bad_request(e.to_string()))?;
    }
    let deps = review_deps(&state);
    let read = review_commit_diff(&state, id, pr_id, &sha, path, deps.as_ref())
        .await
        .map_err(fail)?;
    Ok(Json(json!(read)))
}
