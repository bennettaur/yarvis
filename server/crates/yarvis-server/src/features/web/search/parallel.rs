//! parallel.ai's Search API: `POST /v1/search`, which returns ranked pages
//! with excerpts for our own model to read. Its Task and Responses APIs do
//! the research themselves, outside the limits a run is held to here.
//! Reference: <https://docs.parallel.ai/api-reference/search/web>.

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use yarvis_llm::guarded::post_json_same_origin;
use yarvis_llm::http::{HttpClient, default_http_client};

use super::{Endpoints, SEARCH_TIMEOUT, SearchError, SearchProvider, SearchRequest, SearchResult};

pub const SEARCH_URL: &str = "https://api.parallel.ai/v1/search";

const NAME: &str = "Parallel";
/// The mode Parallel recommends for agents, at a fifth of the default's price.
const MODE: &str = "fast";
/// What one request's price includes; more costs extra.
const MAX_RESULTS: usize = 10;
/// Excerpts to ask for across all results. The caller cuts what it gets too.
const MAX_EXCERPT_CHARS: usize = 12_000;
const MAX_ANSWER_BYTES: usize = 2 * 1024 * 1024;

pub struct Parallel {
    key: String,
    endpoints: Endpoints,
    http: HttpClient,
}

impl Parallel {
    pub fn new(key: String, endpoints: Endpoints) -> Self {
        Self {
            key,
            endpoints,
            http: default_http_client(),
        }
    }
}

#[derive(Deserialize)]
struct Answer {
    results: Vec<FoundPage>,
}

#[derive(Deserialize)]
struct FoundPage {
    url: String,
    title: Option<String>,
    publish_date: Option<String>,
    excerpts: Option<Vec<String>>,
}

impl SearchProvider for Parallel {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search<'a>(
        &'a self,
        request: &'a SearchRequest,
    ) -> BoxFuture<'a, Result<Vec<SearchResult>, SearchError>> {
        async move {
            let mut body = json!({
                "search_queries": request.queries,
                "mode": MODE,
                "max_chars_total": MAX_EXCERPT_CHARS,
                "advanced_settings": { "max_results": MAX_RESULTS },
            });
            if let Some(objective) = &request.objective {
                body["objective"] = json!(objective);
            }
            let answer = post_json_same_origin(
                &self.http,
                &self.endpoints.parallel,
                &[("x-api-key".into(), self.key.clone())],
                &body,
                MAX_ANSWER_BYTES,
                SEARCH_TIMEOUT,
                self.endpoints.outbound,
            )
            .await
            .map_err(|e| SearchError::Unreachable(NAME, e))?;
            match answer.status.as_u16() {
                200..=299 => {}
                401 | 403 => return Err(SearchError::BadKey(NAME)),
                402 => return Err(SearchError::OutOfCredit(NAME)),
                429 => return Err(SearchError::RateLimited(NAME)),
                status => return Err(SearchError::Status(NAME, status)),
            }
            let answer: Answer =
                serde_json::from_slice(&answer.body).map_err(|_| SearchError::BadAnswer(NAME))?;
            Ok(answer
                .results
                .into_iter()
                .take(MAX_RESULTS)
                .map(|found| SearchResult {
                    url: found.url,
                    title: found.title.unwrap_or_default(),
                    published: found.publish_date,
                    excerpts: found.excerpts.unwrap_or_default(),
                })
                .collect())
        }
        .boxed()
    }
}
