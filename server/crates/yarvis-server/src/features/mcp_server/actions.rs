//! The workspace tools that reach a provider or git. They sit behind a
//! trait so the endpoint's tests can run them without either.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

use super::tools::{
    AddWorktreeArgs, GetFailedCiLogArgs, LinkPullRequestArgs, TrackCurrentBranchArgs,
};
use crate::AppState;
use crate::features::github::github_client;
use crate::features::pr::ci_logs::{FailedCiLogs, failed_ci_logs};
use crate::features::pr::types::PrRef;
use crate::features::questions::contract::ANSWER_WAIT;
use crate::features::workspaces::extra_worktree::{AddExtraWorktreeInput, AddExtraWorktreeResult};
use crate::features::workspaces::poller::{
    PrLinkError, github_repo_of, is_azure_repo, link_workspace_pr,
};
use crate::features::workspaces::service::{
    ExtraWorktreeError, TrackBranchError, TrackBranchResult, TrackRepo, add_extra_worktree,
    find_ready_repo, get_workspace, ready_repo_folders, track_current_branch,
};
use yarvis_forge::github::FailureReason;

/// How a workspace action failed.
#[derive(Debug)]
pub enum ActionError {
    /// The caller can fix it by asking differently; the message is for them.
    Refused(String),
    /// Anything else. The detail goes to the log, never to the caller.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkPullRequestResult {
    pub repo: String,
    pub number: i64,
    pub url: Option<String>,
    pub state: Option<String>,
}

#[async_trait]
pub trait WorkspaceActions: Send + Sync {
    async fn link_pull_request(
        &self,
        state: &AppState,
        workspace_id: Uuid,
        args: LinkPullRequestArgs,
    ) -> Result<LinkPullRequestResult, ActionError>;

    async fn add_worktree(
        &self,
        state: &AppState,
        workspace_id: Uuid,
        args: AddWorktreeArgs,
    ) -> Result<AddExtraWorktreeResult, ActionError>;

    async fn track_current_branch(
        &self,
        state: &AppState,
        workspace_id: Uuid,
        args: TrackCurrentBranchArgs,
    ) -> Result<TrackBranchResult, ActionError>;
    async fn failed_ci_log(
        &self,
        state: &AppState,
        workspace_id: Uuid,
        args: GetFailedCiLogArgs,
    ) -> Result<FailedCiLogs, ActionError>;
}

/// What the endpoint is built with.
#[derive(Clone)]
pub struct Backends {
    pub actions: Arc<dyn WorkspaceActions>,
    /// How often a long `ask_user` wait sends a progress notification. Claude
    /// Code drops an HTTP tool call that sends nothing for five minutes.
    pub progress_interval: Duration,
    /// How long `review_changes` waits for a client that sent no progress token.
    pub review_wait: Duration,
}

impl Backends {
    pub fn live() -> Self {
        Self {
            actions: Arc::new(LiveActions),
            progress_interval: Duration::from_secs(30),
            review_wait: ANSWER_WAIT,
        }
    }
}

struct LiveActions;

#[async_trait]
impl WorkspaceActions for LiveActions {
    async fn link_pull_request(
        &self,
        state: &AppState,
        workspace_id: Uuid,
        args: LinkPullRequestArgs,
    ) -> Result<LinkPullRequestResult, ActionError> {
        let failed = |e: &dyn std::fmt::Display| ActionError::Failed(e.to_string());
        let db = state.db.pool().map_err(|e| failed(&e))?;
        let detail = get_workspace(db, workspace_id)
            .await
            .map_err(|e| failed(&e))?
            .ok_or_else(|| ActionError::Refused("workspace not found".into()))?;
        let Some(workspace_repo) = find_ready_repo(&detail, &args.repo) else {
            return Err(ActionError::Refused(format!(
                "no ready repo \"{}\" in this workspace (repos: {})",
                args.repo,
                ready_repo_folders(&detail)
            )));
        };
        // Never a relink: bringing back a PR the user unlinked is theirs alone.
        let pr = link_workspace_pr(
            state,
            workspace_id,
            workspace_repo.row.id,
            args.number,
            false,
        )
        .await
        .map_err(|e| match e {
            PrLinkError::Refused(message) | PrLinkError::NotLinked(message) => {
                ActionError::Refused(message)
            }
            PrLinkError::Provider(message) => ActionError::Failed(message),
            PrLinkError::Db(e) => failed(&e),
        })?;
        let text = |key: &str| pr.get(key).and_then(Value::as_str).map(str::to_owned);
        Ok(LinkPullRequestResult {
            repo: workspace_repo.repo.name.clone(),
            number: args.number,
            url: text("prUrl"),
            state: text("prState"),
        })
    }

    async fn add_worktree(
        &self,
        state: &AppState,
        workspace_id: Uuid,
        args: AddWorktreeArgs,
    ) -> Result<AddExtraWorktreeResult, ActionError> {
        let input = AddExtraWorktreeInput {
            repo: args.repo,
            branch: args.branch,
            base: args.base,
        };
        add_extra_worktree(state, workspace_id, input)
            .await
            .map_err(|e| match e {
                ExtraWorktreeError::Refused(refusal) => ActionError::Refused(refusal.0),
                ExtraWorktreeError::Failed(e) => ActionError::Failed(e.to_string()),
            })
    }

    async fn track_current_branch(
        &self,
        state: &AppState,
        workspace_id: Uuid,
        args: TrackCurrentBranchArgs,
    ) -> Result<TrackBranchResult, ActionError> {
        track_current_branch(state, workspace_id, TrackRepo::Named(&args.repo))
            .await
            .map_err(|e| match e {
                TrackBranchError::Refused(message) => ActionError::Refused(message),
                TrackBranchError::Failed(e) => ActionError::Failed(e.to_string()),
            })
    }

    /// Only a PR of one of the workspace's own repos, read with the user's
    /// GitHub token, so the tool reaches no repo the workspace doesn't have.
    async fn failed_ci_log(
        &self,
        state: &AppState,
        workspace_id: Uuid,
        args: GetFailedCiLogArgs,
    ) -> Result<FailedCiLogs, ActionError> {
        let failed = |e: &dyn std::fmt::Display| ActionError::Failed(e.to_string());
        let db = state.db.pool().map_err(|e| failed(&e))?;
        let detail = get_workspace(db, workspace_id)
            .await
            .map_err(|e| failed(&e))?
            .ok_or_else(|| ActionError::Refused("workspace not found".into()))?;
        let Some(workspace_repo) = find_ready_repo(&detail, &args.repo) else {
            return Err(ActionError::Refused(format!(
                "no ready repo \"{}\" in this workspace (repos: {})",
                args.repo,
                ready_repo_folders(&detail)
            )));
        };
        if is_azure_repo(&workspace_repo.repo) {
            return Err(ActionError::Refused(
                "CI logs can only be read from GitHub; this repo is on Azure DevOps".into(),
            ));
        }
        let client = github_client(state)
            .await
            .map_err(|e| failed(&e))?
            .ok_or_else(|| ActionError::Refused("no GitHub token is set in Yarvis".into()))?;
        let (owner, repo) = github_repo_of(&workspace_repo.repo);
        let pr = client
            .pr_detail(&owner, &repo, args.number)
            .await
            .map_err(|e| match e.reason() {
                Some(FailureReason::NotFound) => ActionError::Refused(format!(
                    "{} has no pull request #{}",
                    workspace_repo.repo.name, args.number
                )),
                _ => failed(&e),
            })?;
        let pr_ref = PrRef::Github {
            owner,
            repo,
            number: args.number,
        };
        failed_ci_logs(&client, &pr_ref, &pr.checks, args.check_run_id)
            .await
            .map_err(ActionError::Refused)
    }
}
