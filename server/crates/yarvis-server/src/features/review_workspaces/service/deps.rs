//! What a review needs from the outside world: the provider, the remote, the
//! credentials, the setup script, git and the core. Behind a trait so tests
//! can fake the provider and gate git.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use yarvis_forge::azure::is_allowed_azure_org_url;

use super::{ReviewResult, ReviewWorkspaceError};
use crate::AppState;
use crate::features::azure::azure_credentials;
use crate::features::github::github_token;
use crate::features::pr::source::pr_source_for;
use crate::features::pr::types::PrRef;
use crate::features::review_workspaces::claude_session::review_claude_deps;
use crate::features::review_workspaces::git::{
    GitCredentials, ReviewGit, ReviewGitOptions, review_git,
};
use crate::features::workspaces::service::{PrLocator, find_repo_for_pr};

/// What a review needs to know about a PR from its provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrMeta {
    pub title: String,
    pub author: String,
    pub head_ref: String,
    pub base_ref: String,
    pub from_fork: bool,
}

#[async_trait]
pub trait ReviewDeps: Send + Sync {
    async fn load_pr(&self, pr_ref: &PrRef) -> ReviewResult<PrMeta>;
    /// The registered repo's clone URL, or the provider's https URL.
    async fn remote_url_for(&self, pr_ref: &PrRef) -> ReviewResult<String>;
    /// The provider token for git, read from the secrets on every call so a
    /// rotated or removed token takes effect at once and no copy is kept.
    async fn credentials_for(&self, pr_ref: &PrRef) -> Option<GitCredentials>;
    /// The registered repo's setup script for this PR's repo, if it has one.
    async fn setup_script_for(&self, pr_ref: &PrRef) -> ReviewResult<Option<String>>;
    fn git(&self, options: &ReviewGitOptions) -> ReviewGit;
    /// Ends the workspace's Ask Claude session, whose checkouts are being
    /// removed.
    async fn end_claude_session(&self, workspace_id: Uuid) -> Result<(), String>;

    /// Reads the viewer's reviews made on the provider; `None` when it isn't
    /// configured, or in a test that has none.
    async fn mark_provider(
        &self,
        _pr_ref: &PrRef,
    ) -> Option<Arc<dyn crate::features::pr::review_marks::ReviewMarkProvider>> {
        None
    }
}

/// The deps routes and background work use: a test's, else the real ones.
pub fn review_deps(state: &AppState) -> Arc<dyn ReviewDeps> {
    match &state.review_workspaces.review_deps {
        Some(deps) => deps.clone(),
        None => Arc::new(DefaultReviewDeps {
            state: state.clone(),
        }),
    }
}

pub fn locator_for(pr_ref: &PrRef) -> PrLocator {
    match pr_ref {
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

/// The secrets [`https_remote_for`] reads.
#[derive(Debug, Clone, Default)]
pub struct ForgeSecrets {
    pub github_token: Option<String>,
    pub azure_org_url: Option<String>,
    pub azure_token: Option<String>,
}

impl ForgeSecrets {
    async fn read(state: &AppState) -> Result<Self, String> {
        let (github, azure) = tokio::join!(github_token(state), azure_credentials(state));
        let (azure_token, azure_org_url) = azure?;
        Ok(Self {
            github_token: github?,
            azure_org_url,
            azure_token,
        })
    }
}

#[derive(Debug, Clone)]
pub struct HttpsRemote {
    pub url: String,
    pub credentials: Option<GitCredentials>,
}

/// The https remote for a PR's repo and the credentials for it. GitHub's host
/// is fixed; Azure's comes from the configured organization URL, which is
/// checked to be an Azure DevOps host before a token is sent to it.
pub fn https_remote_for(secrets: &ForgeSecrets, pr_ref: &PrRef) -> ReviewResult<HttpsRemote> {
    match pr_ref {
        PrRef::Github { owner, repo, .. } => Ok(HttpsRemote {
            url: format!("https://github.com/{owner}/{repo}.git"),
            credentials: secrets
                .github_token
                .as_ref()
                .filter(|t| !t.is_empty())
                .map(|token| GitCredentials {
                    host: "github.com".into(),
                    username: "x-access-token".into(),
                    token: token.clone(),
                }),
        }),
        PrRef::Azure { project, repo, .. } => {
            let Some(org_url) = secrets
                .azure_org_url
                .as_deref()
                .filter(|url| is_allowed_azure_org_url(url))
            else {
                return Err(ReviewWorkspaceError::bad_request(
                    "azure devops is not configured",
                ));
            };
            let base = org_url.trim_end_matches('/');
            let host = url::Url::parse(base)
                .ok()
                .and_then(|u| u.host_str().map(str::to_string))
                .unwrap_or_default();
            Ok(HttpsRemote {
                url: format!(
                    "{base}/{}/_git/{}",
                    encode_uri_component(project),
                    encode_uri_component(repo)
                ),
                credentials: secrets
                    .azure_token
                    .as_ref()
                    .filter(|t| !t.is_empty())
                    .map(|token| GitCredentials {
                        host,
                        username: "yarvis".into(),
                        token: token.clone(),
                    }),
            })
        }
    }
}

/// JavaScript's `encodeURIComponent`.
fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The real dependencies. A registered repo's clone URL wins (usually ssh,
/// authenticated by the user's agent the way coding workspaces are) and an
/// unregistered one is fetched over https. Either way the provider token
/// rides along on network commands, through a credential helper that only
/// answers an https request to the provider's own host, so it is unused on
/// an ssh remote.
pub struct DefaultReviewDeps {
    pub state: AppState,
}

#[async_trait]
impl ReviewDeps for DefaultReviewDeps {
    async fn load_pr(&self, pr_ref: &PrRef) -> ReviewResult<PrMeta> {
        let source = pr_source_for(&self.state, pr_ref)
            .await
            .map_err(ReviewWorkspaceError::bad_request)?;
        let detail = source
            .detail()
            .await
            .map_err(|e| ReviewWorkspaceError::internal(e.to_string()))?;
        Ok(PrMeta {
            title: detail.title,
            author: detail.author,
            head_ref: detail.head_ref,
            base_ref: detail.base_ref,
            from_fork: detail.from_fork,
        })
    }

    async fn remote_url_for(&self, pr_ref: &PrRef) -> ReviewResult<String> {
        let db = self.state.db.pool()?;
        if let Some(repo) = find_repo_for_pr(db, &locator_for(pr_ref)).await? {
            return Ok(repo.clone_url);
        }
        let secrets = ForgeSecrets::read(&self.state)
            .await
            .map_err(ReviewWorkspaceError::internal)?;
        Ok(https_remote_for(&secrets, pr_ref)?.url)
    }

    async fn credentials_for(&self, pr_ref: &PrRef) -> Option<GitCredentials> {
        let secrets = match ForgeSecrets::read(&self.state).await {
            Ok(secrets) => secrets,
            Err(e) => {
                tracing::warn!("[review-workspaces] could not read the provider token: {e}");
                return None;
            }
        };
        // No usable Azure org URL means nothing to authenticate to over https,
        // and a registered ssh remote needs no token.
        https_remote_for(&secrets, pr_ref).ok()?.credentials
    }

    async fn setup_script_for(&self, pr_ref: &PrRef) -> ReviewResult<Option<String>> {
        let db = self.state.db.pool()?;
        Ok(find_repo_for_pr(db, &locator_for(pr_ref))
            .await?
            .and_then(|repo| repo.setup_script)
            .filter(|script| !script.trim().is_empty()))
    }

    fn git(&self, options: &ReviewGitOptions) -> ReviewGit {
        review_git(options)
    }

    async fn mark_provider(
        &self,
        pr_ref: &PrRef,
    ) -> Option<Arc<dyn crate::features::pr::review_marks::ReviewMarkProvider>> {
        crate::features::pr::review_marks::review_mark_provider(&self.state, pr_ref).await
    }

    async fn end_claude_session(&self, workspace_id: Uuid) -> Result<(), String> {
        review_claude_deps(&self.state)
            .kill(&workspace_id.to_string())
            .await
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn azure() -> PrRef {
        PrRef::Azure {
            org: "Org".into(),
            project: "My Project".into(),
            repo: "R&D".into(),
            pr_id: 3,
        }
    }

    #[test]
    fn encodes_azures_project_and_repo_and_ignores_a_trailing_slash_on_the_org_url() {
        let secrets = ForgeSecrets {
            azure_org_url: Some("https://dev.azure.com/Org/".into()),
            azure_token: Some("pat".into()),
            ..ForgeSecrets::default()
        };
        let remote = https_remote_for(&secrets, &azure()).unwrap();
        assert_eq!(
            remote.url,
            "https://dev.azure.com/Org/My%20Project/_git/R%26D"
        );
        let credentials = remote.credentials.unwrap();
        assert_eq!(
            (
                credentials.host.as_str(),
                credentials.username.as_str(),
                credentials.token.as_str()
            ),
            ("dev.azure.com", "yarvis", "pat")
        );
    }

    #[test]
    fn refuses_a_missing_or_non_azure_org_url() {
        for org_url in [
            None,
            Some("https://evil.example/Org"),
            Some("http://dev.azure.com/Org"),
        ] {
            let secrets = ForgeSecrets {
                azure_org_url: org_url.map(str::to_string),
                ..ForgeSecrets::default()
            };
            let err = https_remote_for(&secrets, &azure()).unwrap_err();
            assert_eq!(err.status(), Some(axum::http::StatusCode::BAD_REQUEST));
        }
    }

    #[test]
    fn offers_no_credentials_without_a_token() {
        let github = PrRef::Github {
            owner: "o".into(),
            repo: "r".into(),
            number: 1,
        };
        let remote = https_remote_for(&ForgeSecrets::default(), &github).unwrap();
        assert_eq!(remote.url, "https://github.com/o/r.git");
        assert!(remote.credentials.is_none());
    }
}
