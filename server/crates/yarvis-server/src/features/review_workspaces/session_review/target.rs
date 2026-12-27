//! Which commit a session wants reviewed, and what it is compared with.

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use yarvis_git::{canonical_path, has_tracked_changes, head_commit, nearest_base_ref, remote_ref};

use super::findings::{Branch, repo_key};
use super::{ReviewRequest, SessionReviewError, hash_of, story_hash};
use crate::AppState;
use crate::features::pr::types::{PrDetail, PrRef};
use crate::features::review_workspaces::checklist::DRAFT_KEY;
use crate::features::review_workspaces::service::{DraftCommit, ReviewWorkspaceError};
use crate::features::review_workspaces::verification::run::VerificationDeps;
use crate::features::workspaces::service::{
    WorkspaceDetail, WorkspaceRepoDetail, WorkspaceRepoPr, assert_safe_branch_name,
    find_ready_repo, get_workspace, ready_repo_folders, workspace_pr_ref,
};
use crate::features::workspaces::worktrees::{WorkspaceWorktree, list_workspace_worktrees};

/// How a review's base was picked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum BaseFrom {
    Caller,
    PullRequest,
    /// The branch this one is stacked on.
    StackLayerBelow,
    Workspace,
}

/// The commit to review: a branch's tip in one of the workspace's worktrees.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub workspace_id: Uuid,
    /// The repo, as a PR ref numbered 0.
    pub pr_ref: PrRef,
    pub branch: String,
    pub head_sha: String,
    pub base: String,
    pub base_from: BaseFrom,
    title: String,
    body: String,
    source_clone: PathBuf,
}

fn refused(message: impl Into<String>) -> SessionReviewError {
    SessionReviewError::Refused(message.into())
}

fn failed(e: impl std::fmt::Display) -> SessionReviewError {
    SessionReviewError::Failed(e.to_string())
}

/// What finds a branch's runs again, whatever they reviewed.
pub(super) fn draft_key(workspace_id: Uuid, pr_ref: &PrRef, branch: &str) -> String {
    format!("draft:{workspace_id}:{}:{branch}", repo_key(pr_ref))
}

impl Target {
    pub(super) fn draft_key(&self) -> String {
        draft_key(self.workspace_id, &self.pr_ref, &self.branch)
    }

    pub(super) fn story_hash(&self) -> String {
        story_hash(&self.title, &self.body)
    }

    /// What its runs carry in place of a PR's key. It names everything they
    /// review, so a run for an older commit or description is never joined.
    pub(super) fn ref_key(&self) -> String {
        let parts = [
            &self.draft_key(),
            &self.head_sha,
            &self.base,
            &self.story_hash(),
        ];
        format!("draft:{}", hash_of(&parts.map(String::as_str)))
    }

    pub(super) fn branch_key(&self) -> Branch {
        Branch {
            workspace_id: self.workspace_id,
            repo: repo_key(&self.pr_ref),
            branch: self.branch.clone(),
        }
    }

    pub(super) fn run_meta(&self) -> Map<String, Value> {
        let meta = json!({
            DRAFT_KEY: self.draft_key(),
            "storyHash": self.story_hash(),
            "baseRef": self.base,
        });
        match meta {
            Value::Object(meta) => meta,
            _ => unreachable!("an object literal"),
        }
    }

    pub(super) fn commit(&self) -> DraftCommit {
        DraftCommit {
            pr_ref: self.pr_ref.clone(),
            ref_key: self.ref_key(),
            title: self.title.clone(),
            head_ref: self.branch.clone(),
            base_ref: self.base.clone(),
            head_sha: self.head_sha.clone(),
            source_clone: self.source_clone.clone(),
        }
    }

    /// The draft as the PR it will be, for what the runs read of one.
    pub(super) fn as_pr_detail(&self) -> PrDetail {
        PrDetail {
            number: 0,
            title: self.title.clone(),
            body: self.body.clone(),
            state: "OPEN".into(),
            draft: true,
            author: String::new(),
            author_id: None,
            base_ref: self.base.clone(),
            head_ref: self.branch.clone(),
            from_fork: false,
            head_sha: self.head_sha.clone(),
            additions: 0,
            deletions: 0,
            mergeable: "UNKNOWN".into(),
            has_conflicts: false,
            merge_methods: Vec::new(),
            auto_merge_enabled: false,
            can_enable_auto_merge: false,
            can_disable_auto_merge: false,
            can_bypass_rules: false,
            checks: Vec::new(),
            checks_unavailable: None,
            review_threads: Vec::new(),
            review_threads_truncated: None,
            conversation: None,
            conversation_truncated: None,
            reviewers: Vec::new(),
            viewer_review: None,
        }
    }

    /// Why the commit couldn't be checked out, for the session where it can act on it.
    pub(super) fn checkout_error(&self, e: ReviewWorkspaceError) -> SessionReviewError {
        let message = e.to_string();
        if message.contains("couldn't find remote ref") {
            return refused(format!(
                "The base branch {} isn't on the remote. Push it first, or pass the branch the PR will target as `base`.",
                self.base
            ));
        }
        if message.contains("shares no history") {
            return refused(format!(
                "{} shares no history with {}. Pass the branch the PR will target as `base`.",
                self.branch, self.base
            ));
        }
        e.into()
    }
}

/// The repo and worktree the caller named: a repo's own, or one added beside it.
async fn find_worktree<'a>(
    state: &AppState,
    detail: &'a WorkspaceDetail,
    name: &str,
) -> Result<
    (
        &'a WorkspaceRepoDetail,
        WorkspaceWorktree,
        Vec<WorkspaceWorktree>,
    ),
    SessionReviewError,
> {
    let db = state.db.pool().map_err(ReviewWorkspaceError::from)?;
    let wanted = name.trim().to_lowercase();
    let listed = list_workspace_worktrees(db, detail.workspace.id, state.workspaces.git()).await?;
    let named = find_ready_repo(detail, name).map(|r| r.row.id);
    for repo in listed {
        let found = repo.worktrees.iter().find(|w| match named {
            Some(id) => id == repo.workspace_repo_id && w.primary,
            None => w
                .path
                .file_name()
                .is_some_and(|f| f.to_string_lossy().to_lowercase() == wanted),
        });
        let row = detail
            .repos
            .iter()
            .find(|r| r.row.id == repo.workspace_repo_id);
        if let (Some(found), Some(row)) = (found.cloned(), row) {
            return Ok((row, found, repo.worktrees));
        }
    }
    Err(refused(format!(
        "no ready repo or worktree \"{}\" in this workspace (repos: {})",
        name.trim(),
        ready_repo_folders(detail)
    )))
}

fn is_open(pr: &WorkspaceRepoPr) -> bool {
    !matches!(
        pr.pr_state.as_deref().map(str::to_lowercase).as_deref(),
        Some("merged" | "closed")
    )
}

/// The base to review against: the caller's, the linked PR's, the stack layer
/// below, or the workspace's base branch.
async fn pick_base(
    state: &AppState,
    asked: Option<&str>,
    repo: &WorkspaceRepoDetail,
    (branch, path): (&str, &Path),
    others: &[WorkspaceWorktree],
    deps: &dyn VerificationDeps,
) -> Result<(String, BaseFrom), SessionReviewError> {
    if let Some(base) = asked.map(str::trim).filter(|b| !b.is_empty()) {
        let base = base.strip_prefix("origin/").unwrap_or(base);
        assert_safe_branch_name(base).map_err(refused)?;
        return Ok((base.into(), BaseFrom::Caller));
    }
    let open = || repo.prs.iter().filter(|p| is_open(p));
    let linked = open().find(|p| p.head_branch.as_deref() == Some(branch));
    if let Some(linked) = linked
        && let Some(pr_ref) = workspace_pr_ref(&repo.repo, i64::from(linked.pr_number))
    {
        let detail = deps.load_detail(&pr_ref).await.map_err(|e| {
            tracing::error!("[session-review] could not read the linked PR: {e}");
            refused(format!(
                "Couldn't read which branch #{} targets. Pass it as `base`.",
                linked.pr_number
            ))
        })?;
        assert_safe_branch_name(&detail.base_ref).map_err(refused)?;
        return Ok((detail.base_ref, BaseFrom::PullRequest));
    }
    let base = &repo.row.base_branch;
    let mut candidates: Vec<String> = others
        .iter()
        .filter_map(|w| w.branch.as_deref())
        .chain(open().filter_map(|p| p.head_branch.as_deref()))
        .filter(|b| *b != branch && b != base)
        .map(|b| format!("refs/heads/{b}"))
        .collect();
    candidates.sort();
    candidates.dedup();
    let nearest = nearest_base_ref(state.workspaces.git(), path, &remote_ref(base), &candidates)
        .await
        .map_err(failed)?;
    Ok(match nearest.strip_prefix("refs/heads/") {
        Some(below) => (below.into(), BaseFrom::StackLayerBelow),
        None => (base.clone(), BaseFrom::Workspace),
    })
}

/// Reads which commit the request is about. Only what is committed is
/// reviewed, so changes to tracked files are refused rather than ignored.
pub(super) async fn resolve(
    state: &AppState,
    workspace_id: Uuid,
    request: ReviewRequest,
    deps: &dyn VerificationDeps,
) -> Result<Target, SessionReviewError> {
    let db = state.db.pool().map_err(ReviewWorkspaceError::from)?;
    let detail = get_workspace(db, workspace_id)
        .await?
        .ok_or_else(|| refused("this session's workspace no longer exists"))?;
    if detail.workspace.code_in_container {
        return Err(refused(
            "this workspace's code is in a container, which review_changes can't read",
        ));
    }
    let (repo, worktree, all) = find_worktree(state, &detail, &request.repo).await?;
    let pr_ref = workspace_pr_ref(&repo.repo, 0)
        .ok_or_else(|| refused("this repo has no GitHub or Azure remote to review against"))?;
    let branch = worktree.branch.clone().ok_or_else(|| {
        refused("That worktree is on no branch. Check out the branch to review, then call again.")
    })?;
    let git = state.workspaces.git();
    if has_tracked_changes(git, &worktree.path)
        .await
        .map_err(failed)?
    {
        return Err(refused(
            "There are uncommitted changes to tracked files, and only commits are reviewed. Commit them (or restore the files), then call again.",
        ));
    }
    let head_sha = head_commit(git, &worktree.path)
        .await
        .map_err(failed)?
        .ok_or_else(|| refused(format!("{branch} has no commits yet")))?;
    let others: Vec<WorkspaceWorktree> = all
        .into_iter()
        .filter(|w| canonical_path(&w.path) != canonical_path(&worktree.path))
        .collect();
    let (base, base_from) = pick_base(
        state,
        request.base.as_deref(),
        repo,
        (&branch, &worktree.path),
        &others,
        deps,
    )
    .await?;
    if base == branch {
        return Err(refused(format!(
            "{branch} is the base branch itself. Commit the change on a branch of its own, then call again."
        )));
    }
    Ok(Target {
        workspace_id,
        pr_ref,
        branch,
        head_sha,
        base,
        base_from,
        title: request.title.trim().into(),
        body: request.body,
        source_clone: PathBuf::from(&repo.repo.primary_clone_path),
    })
}
