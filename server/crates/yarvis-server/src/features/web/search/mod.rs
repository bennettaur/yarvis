//! Web search behind one small interface, so a second provider is a new
//! file and a line in [`configured_provider`].

mod parallel;

use std::time::Duration;

use futures_util::future::BoxFuture;
use yarvis_llm::error::LlmError;
use yarvis_llm::url_safety::OutboundUrlOptions;

use crate::AppState;
use crate::secret_blob::secret_from_root;

/// Shown to the model, which relays it to the user.
pub const NOT_CONFIGURED: &str = "Web search isn't set up: there is no Parallel API key. The user can add one in Settings → Credentials → Parallel API key. Until then, links they give can still be read.";

const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Where each provider's requests go. A test points them at a fake server.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub parallel: String,
    pub outbound: OutboundUrlOptions,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            parallel: parallel::SEARCH_URL.into(),
            outbound: OutboundUrlOptions::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRequest {
    /// Keyword queries, searched together.
    pub queries: Vec<String>,
    /// What the answer should help with, in a sentence.
    pub objective: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub url: String,
    pub title: String,
    /// `YYYY-MM-DD`, when the provider knows it.
    pub published: Option<String>,
    pub excerpts: Vec<String>,
}

/// Why a search failed, worded for the model. Never the provider's own text,
/// which could be anything.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("{0} refused the API key. The user can replace it in Settings → Credentials.")]
    BadKey(&'static str),
    #[error("The {0} account is out of credit.")]
    OutOfCredit(&'static str),
    #[error("{0} is limiting requests. Try again later.")]
    RateLimited(&'static str),
    #[error("{0} answered {1}.")]
    Status(&'static str, u16),
    #[error("{0} sent an answer Yarvis couldn't read.")]
    BadAnswer(&'static str),
    #[error("Couldn't reach {0}.")]
    Unreachable(&'static str, #[source] LlmError),
}

pub trait SearchProvider: Send + Sync {
    fn name(&self) -> &'static str;

    /// Best match first.
    fn search<'a>(
        &'a self,
        request: &'a SearchRequest,
    ) -> BoxFuture<'a, Result<Vec<SearchResult>, SearchError>>;
}

/// The provider whose key is saved, or `None` when none is.
pub async fn configured_provider(
    state: &AppState,
) -> Result<Option<Box<dyn SearchProvider>>, String> {
    let root = state.secrets.read_root_async().await?;
    let key = secret_from_root(&root, "parallel_api_key").filter(|k| !k.trim().is_empty());
    Ok(key.map(|key| {
        Box::new(parallel::Parallel::new(
            key.trim().to_string(),
            state.web.search.clone(),
        )) as Box<dyn SearchProvider>
    }))
}
