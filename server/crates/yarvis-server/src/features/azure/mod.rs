//! Azure DevOps pull-request routes.

pub mod routes;
pub mod service;

pub use routes::router;

use yarvis_forge::azure::{AzureDevOpsClient, is_allowed_azure_org_url};

use crate::AppState;
use crate::features::llm::secret_or_env;

/// Why no Azure client could be built, so the PRs page can name the setting
/// to fix rather than give one generic hint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AzureGate {
    MissingToken,
    MissingOrgUrl,
    InvalidOrgUrl,
}

impl AzureGate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingToken => "missing_token",
            Self::MissingOrgUrl => "missing_org_url",
            Self::InvalidOrgUrl => "invalid_org_url",
        }
    }
}

/// The saved PAT and org URL, each falling back to the server's environment
/// (`AZURE_DEVOPS_TOKEN`, `AZURE_DEVOPS_ORG_URL`). The
/// outer error is the secrets store's message, for the log.
pub async fn azure_credentials(
    state: &AppState,
) -> Result<(Option<String>, Option<String>), String> {
    let settings = state.settings.clone();
    let (root, saved_org_url) = tokio::join!(
        state.secrets.read_root_async(),
        tokio::task::spawn_blocking(move || settings.snapshot().azure_devops_org_url),
    );
    let env = |name: &str| std::env::var(name).ok();
    let token = secret_or_env(&root?, "azure_devops_token", "AZURE_DEVOPS_TOKEN", env);
    let org_url = saved_org_url
        .map_err(|e| format!("reading the settings failed: {e}"))?
        .filter(|url| !url.is_empty())
        .or_else(|| env("AZURE_DEVOPS_ORG_URL").filter(|url| !url.is_empty()));
    Ok((token, org_url))
}

/// A client for the configured PAT and org. An org URL that isn't Azure
/// DevOps's is refused here, so the PAT is never sent to another host.
pub async fn azure_client(
    state: &AppState,
) -> Result<Result<AzureDevOpsClient, AzureGate>, String> {
    Ok(azure_client_for(state, &azure_credentials(state).await?))
}

/// The client for `credentials` already read, for a caller that also needs to
/// know whose they are.
pub fn azure_client_for(
    state: &AppState,
    (token, org_url): &(Option<String>, Option<String>),
) -> Result<AzureDevOpsClient, AzureGate> {
    let token = token.clone().ok_or(AzureGate::MissingToken)?;
    let org_url = org_url.as_deref().ok_or(AzureGate::MissingOrgUrl)?;
    if !is_allowed_azure_org_url(org_url) {
        // Missing values are the usual state for a GitHub-only setup; an
        // invalid one is a value the user did set, so it is worth a log line.
        tracing::warn!("[azure] invalid org URL: {org_url}");
        return Err(AzureGate::InvalidOrgUrl);
    }
    let client = match state.forge.azure_transport() {
        Some(transport) => AzureDevOpsClient::with_transport(token, org_url, transport),
        None => AzureDevOpsClient::new(token, org_url),
    };
    // Only fails on the org URL, which was checked above.
    client.map_err(|_| AzureGate::InvalidOrgUrl)
}
