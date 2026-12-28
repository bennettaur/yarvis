//! Where a ticket's PR lives. A repo is in GitHub or Azure DevOps, by its
//! clone URL, and everything the factory reads or says about a PR that differs
//! between the two is here.

use yarvis_forge::azure::{AzureDevOpsClient, AzureRef};
use yarvis_forge::types::pr::{PrHead, PrRef};

use super::store::FactoryRun;
use crate::AppState;
use crate::features::azure::azure_client;
use crate::features::github::github_client;
use crate::features::work_streams::types::{PrProvider, WorkStreamLinkRef};
use crate::features::workspaces::service::{Repo, RepoRemote, parse_repo_remote};

/// Whether a clone URL is an Azure DevOps repo's.
pub(super) fn is_azure(clone_url: &str) -> bool {
    matches!(parse_repo_remote(clone_url), Some(RepoRemote::Azure { .. }))
}

/// The provider the ticket's repo is in, for messages.
pub(super) fn forge_name(run: &FactoryRun) -> &'static str {
    if is_azure(&run.ticket.repo_clone_url) {
        "Azure DevOps"
    } else {
        "GitHub"
    }
}

/// PR `number` of the ticket's repo.
pub(super) fn pr_ref(run: &FactoryRun, number: i32) -> PrRef {
    match parse_repo_remote(&run.ticket.repo_clone_url) {
        Some(RepoRemote::Azure { org, project, repo }) => PrRef::Azure {
            org,
            project,
            repo,
            pr_id: i64::from(number),
        },
        _ => PrRef::Github {
            owner: run.ticket.repo_owner.clone(),
            repo: run.ticket.repo_name.clone(),
            number: i64::from(number),
        },
    }
}

/// The repo as a ship stream names it: `owner/repo`, or `org/project/repo` on
/// Azure DevOps.
pub(super) fn ship_repo(pr: &PrRef) -> String {
    match pr {
        PrRef::Github { owner, repo, .. } => format!("{owner}/{repo}"),
        PrRef::Azure {
            org, project, repo, ..
        } => format!("{org}/{project}/{repo}"),
    }
}

pub(super) fn pr_url(run: &FactoryRun, number: i32) -> String {
    run.ticket
        .pr_url
        .clone()
        .unwrap_or_else(|| match pr_ref(run, number) {
            PrRef::Github { owner, repo, .. } => {
                format!("https://github.com/{owner}/{repo}/pull/{number}")
            }
            PrRef::Azure {
                org, project, repo, ..
            } => {
                // A project's name often holds a space.
                let (project, repo) = (project.replace(' ', "%20"), repo.replace(' ', "%20"));
                format!("https://dev.azure.com/{org}/{project}/_git/{repo}/pullrequest/{number}")
            }
        })
}

pub(super) fn pr_link(run: &FactoryRun, number: i32) -> WorkStreamLinkRef {
    WorkStreamLinkRef::Pr {
        provider: match pr_ref(run, number) {
            PrRef::Github { .. } => PrProvider::Github,
            PrRef::Azure { .. } => PrProvider::Azure,
        },
        url: pr_url(run, number),
    }
}

/// The user's Azure DevOps client, when it is set up for `org`.
pub(crate) async fn azure_for(state: &AppState, org: &str) -> Result<AzureDevOpsClient, String> {
    let client = azure_client(state)
        .await?
        .map_err(|_| "Azure DevOps isn't set up in Settings")?;
    if !client.org().eq_ignore_ascii_case(org) {
        return Err(format!(
            "the repo is in the Azure DevOps organization {org}, and Settings has {}",
            client.org()
        ));
    }
    Ok(client)
}

/// The PR's head and base commits as its provider has them now.
pub(super) async fn forge_head(
    state: &AppState,
    run: &FactoryRun,
    number: i32,
) -> Result<PrHead, String> {
    let head = match pr_ref(run, number) {
        PrRef::Github {
            owner,
            repo,
            number,
        } => github_client(state)
            .await?
            .ok_or("GitHub token not configured")?
            .pr_head(&owner, &repo, number)
            .await
            .map_err(|e| e.to_string()),
        PrRef::Azure {
            org,
            project,
            repo,
            pr_id,
        } => {
            let at = AzureRef {
                project,
                repo,
                pr_id,
            };
            azure_for(state, &org)
                .await?
                .pr_head(&at)
                .await
                .map_err(|e| e.to_string())
        }
    };
    head.map_err(|e| format!("couldn't read PR #{number} from {}: {e}", forge_name(run)))
}

/// Whether the repo is private, snapshotted so a builder on a public repo is
/// kept from the user's memories. A failed read leaves it unknown, which
/// counts as public.
pub(crate) async fn repo_privacy(state: &AppState, repo: &Repo) -> Result<Option<bool>, String> {
    let read = match parse_repo_remote(&repo.clone_url) {
        Some(RepoRemote::Azure { org, project, repo }) => match azure_for(state, &org).await {
            Ok(azure) => azure
                .repo_is_private(&project, &repo)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e),
        },
        _ => match github_client(state).await? {
            Some(github) => github
                .repo_is_private(&repo.owner, &repo.repo)
                .await
                .map_err(|e| e.to_string()),
            None => return Ok(None),
        },
    };
    Ok(read.unwrap_or_else(|e| {
        tracing::warn!(
            "[factory] couldn't read whether {}/{} is private: {e}",
            repo.owner,
            repo.repo
        );
        None
    }))
}
