use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use yarvis_forge::github::app::{AppJwtSigner, InstallationToken};
use yarvis_forge::github::{GithubConfig, GithubEndpoints};
use yarvis_forge::rest::Transport;
use yarvis_git::{GhRunner, GitRunner};

use super::auth_routes::DeviceFlow;

/// What every provider client in the process shares. Built once, so GitHub
/// clients share one rate-limit backoff, one viewer-login cache and one HTTP
/// client per host.
#[derive(Clone)]
pub struct State(Arc<Inner>);

struct Inner {
    github: GithubConfig,
    /// Built on first use, since it saves through the Core facade, which
    /// needs the whole `AppState`. `None` inside means sign-in is off.
    device_flow: OnceLock<Option<Arc<dyn DeviceFlow>>>,
    /// Where Azure DevOps requests go instead of the network. Tests only: the
    /// client refuses any org URL but Azure DevOps's, so a local fake can't
    /// stand in the way it does for GitHub.
    azure_transport: Option<Arc<dyn Transport>>,
    /// Where JIRA requests go instead of the network. Tests only, for the
    /// same reason: the client refuses any host but `*.atlassian.net`.
    jira_transport: Option<Arc<dyn Transport>>,
    /// What signs the factory's GitHub App JWTs in place of the stored
    /// private key. Tests only, so they need no real key.
    app_signer: Option<Arc<dyn AppJwtSigner>>,
    /// The factory's GitHub App installation tokens, by what they are for,
    /// reused until shortly before they expire.
    app_tokens: Mutex<HashMap<String, InstallationToken>>,
    /// What runs `gh` for a factory builder's reads in place of the real one.
    /// Tests only, since the real `gh` would call GitHub.
    read_gh: OnceLock<Arc<dyn GitRunner>>,
}

impl Inner {
    fn new(endpoints: GithubEndpoints) -> Self {
        Self {
            github: GithubConfig::new(endpoints),
            device_flow: OnceLock::new(),
            azure_transport: None,
            jira_transport: None,
            app_signer: None,
            app_tokens: Mutex::new(HashMap::new()),
            read_gh: OnceLock::new(),
        }
    }
}

impl State {
    pub fn new(endpoints: GithubEndpoints) -> Self {
        Self(Arc::new(Inner::new(endpoints)))
    }

    /// The config every GitHub client is built from, with
    /// `yarvis_forge::github::create_github_client`.
    pub fn github_config(&self) -> &GithubConfig {
        &self.0.github
    }

    pub(crate) fn device_flow(
        &self,
        build: impl FnOnce() -> Option<Arc<dyn DeviceFlow>>,
    ) -> Option<Arc<dyn DeviceFlow>> {
        self.0.device_flow.get_or_init(build).clone()
    }

    /// The transport Azure DevOps clients (PRs and Boards) use instead of
    /// the network, set only in tests.
    pub fn azure_transport(&self) -> Option<Arc<dyn Transport>> {
        self.0.azure_transport.clone()
    }

    /// The transport JIRA clients use instead of the network, set only in tests.
    pub fn jira_transport(&self) -> Option<Arc<dyn Transport>> {
        self.0.jira_transport.clone()
    }

    /// The signer set in place of the stored GitHub App key, in tests.
    pub fn app_signer(&self) -> Option<Arc<dyn AppJwtSigner>> {
        self.0.app_signer.clone()
    }

    /// What runs `gh` for a factory builder's read, with `token`.
    pub fn read_gh(&self, token: &str) -> Arc<dyn GitRunner> {
        match self.0.read_gh.get() {
            Some(fake) => fake.clone(),
            None => Arc::new(GhRunner::new(Some(token))),
        }
    }

    /// For tests: a factory builder's reads run through `runner`.
    #[doc(hidden)]
    pub fn set_read_gh(&self, runner: Arc<dyn GitRunner>) {
        let _ = self.0.read_gh.set(runner);
    }

    /// The factory's GitHub App token saved under `key`, when it has at least
    /// `margin` left before it expires.
    pub fn cached_app_token(
        &self,
        key: &str,
        margin: chrono::Duration,
    ) -> Option<InstallationToken> {
        let tokens = self.0.app_tokens.lock().unwrap_or_else(|e| e.into_inner());
        let token = tokens.get(key)?;
        let expires = chrono::DateTime::parse_from_rfc3339(&token.expires_at).ok()?;
        (expires.with_timezone(&chrono::Utc) - chrono::Utc::now() > margin).then(|| token.clone())
    }

    /// Saves a factory GitHub App token under `key` for [`Self::cached_app_token`].
    pub fn cache_app_token(&self, key: String, token: InstallationToken) {
        let mut tokens = self.0.app_tokens.lock().unwrap_or_else(|e| e.into_inner());
        let now = chrono::Utc::now();
        tokens.retain(|_, t| {
            chrono::DateTime::parse_from_rfc3339(&t.expires_at)
                .is_ok_and(|expires| expires.with_timezone(&chrono::Utc) > now)
        });
        tokens.insert(key, token);
    }

    /// For tests: the factory's GitHub App JWTs are signed by `signer`.
    #[doc(hidden)]
    pub fn with_app_signer(endpoints: GithubEndpoints, signer: Arc<dyn AppJwtSigner>) -> Self {
        Self(Arc::new(Inner {
            app_signer: Some(signer),
            ..Inner::new(endpoints)
        }))
    }

    /// For tests: sign-in runs through `flow`, or is off with `None`.
    #[doc(hidden)]
    pub fn with_device_flow(endpoints: GithubEndpoints, flow: Option<Arc<dyn DeviceFlow>>) -> Self {
        let state = Self::new(endpoints);
        let _ = state.0.device_flow.set(flow);
        state
    }

    /// For tests: Azure DevOps requests go to `transport`.
    #[doc(hidden)]
    pub fn with_azure_transport(endpoints: GithubEndpoints, transport: Arc<dyn Transport>) -> Self {
        Self(Arc::new(Inner {
            azure_transport: Some(transport),
            ..Inner::new(endpoints)
        }))
    }

    /// For tests: JIRA requests go to `transport`.
    #[doc(hidden)]
    pub fn with_jira_transport(endpoints: GithubEndpoints, transport: Arc<dyn Transport>) -> Self {
        Self(Arc::new(Inner {
            jira_transport: Some(transport),
            ..Inner::new(endpoints)
        }))
    }
}

impl Default for State {
    fn default() -> Self {
        Self::new(GithubEndpoints::default())
    }
}
