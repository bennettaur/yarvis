//! What an agent run reads of a PR: its changed files with their patches,
//! and which of them are bulk to skim.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

use uuid::Uuid;
use yarvis_git::{GitError, git, split_nul_fields};

use super::reads::{ReadyPr, changed_files, ready_from, require_ready_pr};
use super::{ReviewDeps, ReviewResult, ReviewWorkspacePr};
use crate::AppState;
use crate::features::review_workspaces::cache::strings_size;
use crate::features::review_workspaces::git::{
    ChangedFileWithSizes, ReviewGit, changed_submodules_between, file_diff_capped,
    generated_by_attributes,
};
use crate::features::review_workspaces::patch_files::{
    BoxError, PatchSource, PatchText, bulk_kind,
};

/// How a changed file reads for an agent: bulk to skim, and whether the PR
/// marked it generated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BulkClass {
    pub skim: Option<String>,
    pub marked_by_pr: bool,
}

fn paths_hash(paths: &[String]) -> u64 {
    let mut hasher = DefaultHasher::new();
    paths.hash(&mut hasher);
    hasher.finish()
}

fn set_size(set: &BTreeSet<String>) -> usize {
    strings_size(set) + 64
}

/// [`bulk_kind`] for each of `paths`, with `.gitattributes` read at
/// `base_sha` (whose marks count) and `head_sha` (to say when the PR added a
/// mark). Cached by commit. When the attributes can't be read the paths alone
/// decide, which only ever makes fewer files bulk.
pub async fn classify_bulk(
    state: &AppState,
    runners: &ReviewGit,
    clone_path: &Path,
    base_sha: &str,
    head_sha: &str,
    paths: &[String],
) -> HashMap<String, BulkClass> {
    let cache = &state.review_workspaces.cache;
    let hash = paths_hash(paths);
    let marked = |sha: &str| {
        let key = format!("attrs:{}:{sha}:{hash}", clone_path.display());
        let sha = sha.to_string();
        async move {
            cache
                .get(
                    &key,
                    || generated_by_attributes(runners.local.as_ref(), clone_path, &sha, paths),
                    set_size,
                )
                .await
                .unwrap_or_else(|e| {
                    tracing::error!("[review-workspaces] could not read .gitattributes: {e}");
                    Arc::default()
                })
        }
    };
    // Which paths the merge-base already had; trees are local. When this
    // can't be read none count as existing, so path-only bulk is read in full.
    let existing = async {
        let key = format!("base-paths:{}:{base_sha}:{hash}", clone_path.display());
        cache
            .get(
                &key,
                || async {
                    if paths.is_empty() {
                        return Ok(BTreeSet::new());
                    }
                    let mut args = vec![
                        "--literal-pathspecs",
                        "ls-tree",
                        "-z",
                        "--name-only",
                        base_sha,
                        "--",
                    ];
                    args.extend(paths.iter().map(String::as_str));
                    let out =
                        git(runners.local.as_ref(), &args, Some(clone_path), None, None).await?;
                    Ok::<_, GitError>(
                        split_nul_fields(&out)
                            .into_iter()
                            .map(str::to_string)
                            .collect::<BTreeSet<String>>(),
                    )
                },
                set_size,
            )
            .await
            .unwrap_or_else(|e| {
                tracing::error!("[review-workspaces] could not list the merge-base's files: {e}");
                Arc::default()
            })
    };
    let (at_base, at_head, existed) = tokio::join!(marked(base_sha), marked(head_sha), existing);
    paths
        .iter()
        .map(|path| {
            let skim = bulk_kind(path, &at_base, existed.contains(path)).map(str::to_string);
            let marked_by_pr = skim.is_none() && at_head.contains(path);
            (path.clone(), BulkClass { skim, marked_by_pr })
        })
        .collect()
}

/// A diff can't be much bigger than both sides together, so only a file this
/// close to the cap has its diff read to see whether it goes over.
fn may_overflow(f: &ChangedFileWithSizes, max_patch_bytes: usize) -> bool {
    !f.binary && 2 * (f.old_size + f.new_size) as usize + 64 * 1024 > max_patch_bytes
}

/// The PR's changed files with their sizes, which of them have a diff over
/// `max_patch_bytes` (an agent run is given only the start of those), and how
/// each reads as bulk.
pub struct DiffFacts {
    pub files: Arc<Vec<ChangedFileWithSizes>>,
    pub truncated: Vec<String>,
    pub bulk: HashMap<String, BulkClass>,
}

/// Found without diffing every file: only one big enough to get there is
/// read, up to the cap, and the answer is cached by commit.
pub async fn review_diff_facts(
    state: &AppState,
    workspace_id: Uuid,
    pr_id: Uuid,
    deps: &dyn ReviewDeps,
    max_patch_bytes: usize,
) -> ReviewResult<DiffFacts> {
    let ready = require_ready_pr(state, workspace_id, pr_id, deps).await?;
    diff_facts_of(state, &ready, max_patch_bytes).await
}

/// [`review_diff_facts`] for a PR already read.
pub async fn diff_facts_of(
    state: &AppState,
    ready: &ReadyPr,
    max_patch_bytes: usize,
) -> ReviewResult<DiffFacts> {
    let files = changed_files(
        state,
        &ready.runners,
        &ready.clone_path,
        &ready.merge_base_sha,
        &ready.head_sha,
    )
    .await?;
    let mut truncated = Vec::new();
    for file in files.iter().filter(|f| may_overflow(f, max_patch_bytes)) {
        let key = format!(
            "diff-complete:{}:{}..{}:{max_patch_bytes}:{}",
            ready.clone_path.display(),
            ready.merge_base_sha,
            ready.head_sha,
            file.path
        );
        let complete = state
            .review_workspaces
            .cache
            .get(
                &key,
                || async {
                    Ok::<_, crate::features::review_workspaces::git::ReviewGitError>(
                        file_diff_capped(
                            ready.runners.search.as_ref(),
                            &ready.clone_path,
                            &ready.merge_base_sha,
                            &ready.head_sha,
                            &file.path,
                            file.old_path.as_deref(),
                            max_patch_bytes + 1,
                        )
                        .await?
                        .complete,
                    )
                },
                |_: &bool| 64,
            )
            .await?;
        if !*complete {
            truncated.push(file.path.clone());
        }
    }
    let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    let bulk = classify_bulk(
        state,
        &ready.runners,
        &ready.clone_path,
        &ready.merge_base_sha,
        &ready.head_sha,
        &paths,
    )
    .await;
    Ok(DiffFacts {
        files,
        truncated,
        bulk,
    })
}

/// The paths of the submodules the PR changes, which
/// [`review_patch_sources`] leaves out.
pub async fn review_changed_submodules(
    state: &AppState,
    pr: ReviewWorkspacePr,
    deps: &dyn ReviewDeps,
) -> ReviewResult<Vec<String>> {
    let ready = ready_from(state, pr, deps).await?;
    Ok(changed_submodules_between(
        ready.runners.local.as_ref(),
        &ready.clone_path,
        &ready.merge_base_sha,
        &ready.head_sha,
    )
    .await?)
}

/// The commits a patch read answered from, and every changed file.
pub struct PatchSources {
    pub head_sha: String,
    pub merge_base_sha: String,
    pub sources: Vec<PatchSource>,
}

/// Every changed file, in path order, for a reader that wants the whole PR at
/// once (an agent run), each with its patch read only when it is written out.
/// A binary file has no patch, and any other file's patch is read up to
/// `max_patch_bytes` plus one byte, so a patch past it reads as incomplete.
///
/// Takes the PR row rather than reading it, so a caller that also uses the
/// row's head and worktree gets patches from that same head.
pub async fn review_patch_sources(
    state: &AppState,
    pr: ReviewWorkspacePr,
    deps: &dyn ReviewDeps,
    max_patch_bytes: usize,
) -> ReviewResult<PatchSources> {
    let ready = ready_from(state, pr, deps).await?;
    let files = changed_files(
        state,
        &ready.runners,
        &ready.clone_path,
        &ready.merge_base_sha,
        &ready.head_sha,
    )
    .await?;
    let paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
    let bulk = classify_bulk(
        state,
        &ready.runners,
        &ready.clone_path,
        &ready.merge_base_sha,
        &ready.head_sha,
        &paths,
    )
    .await;
    let mut sorted: Vec<&ChangedFileWithSizes> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let sources = sorted
        .into_iter()
        .map(|f| {
            let class = bulk.get(&f.path).cloned().unwrap_or_default();
            let search = ready.runners.search.clone();
            let clone_path = ready.clone_path.clone();
            let from = ready.merge_base_sha.clone();
            let to = ready.head_sha.clone();
            let path = f.path.clone();
            let old_path = f.old_path.clone();
            PatchSource {
                path: f.path.clone(),
                old_path: f.old_path.clone(),
                status: f.status.as_str().to_string(),
                additions: f.additions,
                deletions: f.deletions,
                binary: f.binary,
                unavailable: None,
                skim: class.skim,
                marked_by_pr: class.marked_by_pr,
                read: Arc::new(move || {
                    let search = search.clone();
                    let clone_path = clone_path.clone();
                    let (from, to) = (from.clone(), to.clone());
                    let (path, old_path) = (path.clone(), old_path.clone());
                    Box::pin(async move {
                        let capped = file_diff_capped(
                            search.as_ref(),
                            &clone_path,
                            &from,
                            &to,
                            &path,
                            old_path.as_deref(),
                            max_patch_bytes + 1,
                        )
                        .await
                        .map_err(|e| -> BoxError { Box::new(e) })?;
                        Ok(PatchText {
                            patch: capped.patch,
                            complete: capped.complete,
                            additions: None,
                            deletions: None,
                        })
                    })
                }),
            }
        })
        .collect();
    Ok(PatchSources {
        head_sha: ready.head_sha,
        merge_base_sha: ready.merge_base_sha,
        sources,
    })
}
