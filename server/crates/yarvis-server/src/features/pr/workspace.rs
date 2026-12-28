//! Opening a workspace on a pull request someone else raised.
//!
//! The issue "Start work" flow cuts a fresh branch and hands the agent a
//! ticket. This is its counterpart for a PR that already exists: the workspace
//! checks out the PR's own head branch and starts nothing, so the session that
//! comes up when the workspace is opened is a blank prompt to ask questions at
//! or push edits from. Like "Start work", provisioning runs in the background;
//! the caller gets the workspace id and opens it.

use std::collections::HashMap;
use std::sync::Arc;

use serde::Serialize;
use uuid::Uuid;

use super::source::{PrCodeSource, PrSourceError};
use super::types::PrRef;
use crate::AppState;
use crate::features::workspaces::poller::seed_workspace_pr;
use crate::features::workspaces::service::{
    CreateWorkspaceInput, PrLocator, WorkspaceError, assert_safe_branch_name, create_workspace,
    find_repo_for_pr, find_workspace_for_pr, find_workspace_on_branch, start_kick_off,
};

/// Why a PR's workspace or hand-off didn't happen.
#[derive(Debug, thiserror::Error)]
pub enum PrWorkspaceError {
    /// Something the reviewer can act on: an unregistered repo, a fork, a
    /// workspace not ready. The routes answer 400.
    #[error("{0}")]
    Refused(String),
    /// A second request for a PR whose first is still being handled: 409.
    #[error("{0}")]
    InFlight(String),
    /// The provider, the database or the core failed: 502. The message is
    /// redacted, so it is safe to show.
    #[error("{0}")]
    Failed(String),
}

impl PrWorkspaceError {
    pub fn refused(message: impl Into<String>) -> Self {
        Self::Refused(message.into())
    }

    pub fn failed(e: impl std::fmt::Display) -> Self {
        Self::Failed(yarvis_llm::error::redact_secrets(&e.to_string()))
    }
}

impl From<sqlx::Error> for PrWorkspaceError {
    fn from(e: sqlx::Error) -> Self {
        Self::failed(e)
    }
}

impl From<PrSourceError> for PrWorkspaceError {
    fn from(e: PrSourceError) -> Self {
        Self::failed(e)
    }
}

impl From<WorkspaceError> for PrWorkspaceError {
    fn from(e: WorkspaceError) -> Self {
        Self::failed(e)
    }
}

/// The locator shape the workspace lookups use, from a PR ref.
pub fn locator_for_ref(pr: &PrRef) -> PrLocator {
    match pr {
        PrRef::Github {
            owner,
            repo,
            number,
        } => PrLocator::Github {
            owner: owner.clone(),
            repo: repo.clone(),
            number: *number,
        },
        PrRef::Azure {
            org,
            project,
            repo,
            pr_id,
        } => PrLocator::Azure {
            org: org.clone(),
            project: project.clone(),
            repo: repo.clone(),
            number: *pr_id,
        },
    }
}

/// The PR's number on GitHub, its id on Azure DevOps.
pub fn pr_number(pr: &PrRef) -> i64 {
    match pr {
        PrRef::Github { number, .. } => *number,
        PrRef::Azure { pr_id, .. } => *pr_id,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrWorkspaceResult {
    pub workspace_id: Uuid,
    /// Name of the workspace, so the caller can label what it opened.
    pub name: String,
    /// True when a workspace for this branch already existed and was reused.
    pub existing: bool,
}

/// Starts a new workspace's provisioning; replaced in tests so they don't run git.
pub type KickOff = Arc<dyn Fn(&AppState, Uuid) + Send + Sync>;

#[derive(Clone, Default)]
pub struct PrWorkspaceOptions {
    /// `None` is [`start_kick_off`].
    pub kick_off: Option<KickOff>,
    /// Work for the new workspace's first session, seeded as its brief so the
    /// agent starts on it once provisioning finishes. Only a workspace created
    /// by this call gets it: one that already existed is returned untouched,
    /// and the caller decides what to do with it.
    pub brief: Option<String>,
}

/// Workspace name for a PR, e.g. `PR #42 · Rename the API`. The title is
/// bounded so the name stays readable in the workspace list; the slug it
/// feeds has its own, shorter cap.
fn workspace_name(number: i64, title: &str) -> String {
    let trimmed: String = title.trim().chars().take(120).collect();
    if trimmed.is_empty() {
        format!("PR #{number}")
    } else {
        format!("PR #{number} · {trimmed}")
    }
}

/// Whether a slug has the shape [`workspace_name`] gives one. The name can be
/// changed later and the slug can't, so this still knows a renamed workspace.
pub(crate) fn is_pr_workspace_slug(slug: &str) -> bool {
    slug.strip_prefix("pr-").is_some_and(|rest| {
        let number = rest.split('-').next().unwrap_or_default();
        !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
    })
}

/// Creates (or finds) the workspace for a pull request and starts
/// provisioning it in the background.
///
/// Two lookups, because neither alone covers the PR view's second click: the
/// cached PR match is free but only exists once the PR is linked (by this
/// call, or by the poller for a workspace made some other way), and the
/// branch match is the fact the create path writes itself, so it holds from
/// the moment the row exists. Without the second, a click during provisioning
/// cuts a second worktree on a branch git has already checked out, which
/// fails and leaves a stranded workspace behind.
///
/// Refuses when the PR's repo isn't registered or its branch isn't in that
/// repo (a fork). No amount of retrying fixes either, so failing here beats a
/// workspace that provisions into a git error.
pub async fn start_workspace_for_pr(
    state: &AppState,
    source: &dyn PrCodeSource,
    options: PrWorkspaceOptions,
) -> Result<PrWorkspaceResult, PrWorkspaceError> {
    let db = state.db.pool().map_err(PrWorkspaceError::failed)?;
    let locator = locator_for_ref(source.pr_ref());
    let number = pr_number(source.pr_ref());

    if let Some(cached) = find_workspace_for_pr(db, &locator).await? {
        return Ok(PrWorkspaceResult {
            workspace_id: cached.id,
            name: cached.name,
            existing: true,
        });
    }

    let Some(repo) = find_repo_for_pr(db, &locator).await? else {
        return Err(PrWorkspaceError::refused(
            "this pull request's repository is not registered — add it under Settings → Repositories first",
        ));
    };

    let detail = source.detail().await?;
    if detail.from_fork {
        return Err(PrWorkspaceError::refused(
            "this pull request comes from a fork, so its branch is not in the repository",
        ));
    }
    if detail.head_ref.is_empty() {
        return Err(PrWorkspaceError::refused(
            "could not determine the pull request's branch",
        ));
    }
    // `create_workspace` checks this too, but as a plain error. Checking here
    // keeps a branch name git would refuse a 400 like the other refusals
    // rather than a 502 blaming the provider that reported it.
    assert_safe_branch_name(&detail.head_ref).map_err(PrWorkspaceError::Refused)?;

    // The PR is already known, so it is linked here rather than left for a
    // branch read to find.
    if let Some(on_branch) = find_workspace_on_branch(db, repo.id, &detail.head_ref).await? {
        seed_workspace_pr(db, on_branch.workspace_repo_id, number, &detail.head_ref).await?;
        return Ok(PrWorkspaceResult {
            workspace_id: on_branch.id,
            name: on_branch.name,
            existing: true,
        });
    }

    let workspace = create_workspace(
        state,
        CreateWorkspaceInput {
            name: workspace_name(number, &detail.title),
            repo_ids: vec![repo.id],
            existing_branches: HashMap::from([(repo.id, detail.head_ref.clone())]),
            brief: options.brief,
            ..CreateWorkspaceInput::default()
        },
    )
    .await?;
    // `create_workspace` doesn't return its repo rows; the branch lookup finds the one it wrote.
    if let Some(created) = find_workspace_on_branch(db, repo.id, &detail.head_ref).await? {
        seed_workspace_pr(db, created.workspace_repo_id, number, &detail.head_ref).await?;
    }

    // Without a brief there is no pending prompt: the workspace opens on a
    // session with nothing typed into it, and provisioning is all the kick-off
    // does. That also means `resume_kick_offs` won't re-drive this one after a
    // restart, since it selects on a pending prompt, so an interrupted
    // provision is left to the poller's orphan sweep and the workspace view's
    // retry button. With a brief, provisioning ends by launching the agent on
    // it, exactly as an issue's "Start work" does.
    match &options.kick_off {
        Some(kick_off) => kick_off(state, workspace.id),
        None => start_kick_off(state, workspace.id),
    }

    Ok(PrWorkspaceResult {
        workspace_id: workspace.id,
        name: workspace.name,
        existing: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_slug_of_a_workspace_it_named() {
        use crate::features::workspaces::service::slugify;
        for title in ["Rename the API", "", "2 fixes"] {
            assert!(is_pr_workspace_slug(&slugify(&workspace_name(42, title))));
        }
        for other in ["pr", "pr-", "pr-review-tidy", "pr-42a", "my-pr-42"] {
            assert!(!is_pr_workspace_slug(other), "{other}");
        }
    }

    #[test]
    fn names_a_workspace_for_a_pr_with_and_without_a_title() {
        assert_eq!(
            workspace_name(7, " Rename the API "),
            "PR #7 · Rename the API"
        );
        assert_eq!(workspace_name(7, "  "), "PR #7");
        assert_eq!(workspace_name(1, &"x".repeat(500)).chars().count(), 128);
    }
}
