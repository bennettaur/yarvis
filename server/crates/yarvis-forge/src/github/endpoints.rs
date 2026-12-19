//! Where GitHub requests go, and the per-process state every client shares.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use super::client::ViewerEntry;
use super::rate_limit::RateLimits;
use super::transport::{DownloadTransport, ReqwestTransport, SharedTransport};

const DEFAULT_API: &str = "https://api.github.com";
const DEFAULT_GRAPHQL: &str = "https://api.github.com/graphql";
const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

/// The REST base and GraphQL endpoint. github.com unless both are overridden
/// with URLs on this machine: a client sends its stored token to whatever
/// these name, so there is no way to build one for another host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubEndpoints {
    api: String,
    graphql: String,
}

impl Default for GithubEndpoints {
    fn default() -> Self {
        Self {
            api: DEFAULT_API.into(),
            graphql: DEFAULT_GRAPHQL.into(),
        }
    }
}

impl GithubEndpoints {
    /// A local stand-in for GitHub, such as the demo's or a test's fake.
    /// Refused unless both URLs are plain http(s) base URLs on loopback, with
    /// no credentials, query or fragment to carry into every request.
    pub fn loopback(api: &str, graphql: &str) -> Result<Self, String> {
        Ok(Self {
            api: loopback_base(api)?,
            graphql: loopback_base(graphql)?,
        })
    }

    pub fn api(&self) -> &str {
        &self.api
    }

    pub fn graphql(&self) -> &str {
        &self.graphql
    }

    /// True when these point somewhere other than github.com. The device flow
    /// signs in on github.com only, so sign-in is off then.
    pub fn is_overridden(&self) -> bool {
        *self != Self::default()
    }
}

fn loopback_base(raw: &str) -> Result<String, String> {
    let url = url::Url::parse(raw.trim()).map_err(|_| format!("{raw} is not a URL"))?;
    let on_loopback = matches!(url.scheme(), "http" | "https")
        && url
            .host_str()
            .is_some_and(|host| LOOPBACK_HOSTS.contains(&host));
    if !on_loopback {
        return Err(format!("{raw} must point at localhost"));
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "{raw} must be a base URL with no credentials or query"
        ));
    }
    Ok(format!(
        "{}{}",
        url.origin().ascii_serialization(),
        url.path().trim_end_matches('/')
    ))
}

/// Milliseconds since the epoch. Replaced in tests to move time.
pub(crate) type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub(crate) fn system_clock() -> Clock {
    Arc::new(|| chrono::Utc::now().timestamp_millis())
}

/// What every GitHub client in the process shares: the endpoints, one HTTP
/// client per host, and the caches that belong to a token rather than to one
/// client (its rate-limit backoff and its login). Build one per process and
/// hand it to [`create_github_client`](super::create_github_client).
#[derive(Clone)]
pub struct GithubConfig(pub(crate) Arc<ConfigInner>);

pub(crate) struct ConfigInner {
    pub endpoints: GithubEndpoints,
    pub transport: SharedTransport,
    /// Fetches the signed links GitHub redirects downloads to, without the token.
    pub download: SharedTransport,
    pub clock: Clock,
    pub rate_limits: RateLimits,
    pub viewer_logins: Mutex<HashMap<u64, ViewerEntry>>,
    pub viewer_generation: AtomicU64,
    /// When each distinct GraphQL-to-REST fallback reason was last logged.
    pub fallback_notes: Mutex<HashMap<String, i64>>,
    /// Keys the token hash, so caches never hold the token itself.
    token_hasher: RandomState,
}

impl GithubConfig {
    pub fn new(endpoints: GithubEndpoints) -> Self {
        let transport = ReqwestTransport::for_origins([endpoints.api(), endpoints.graphql()]);
        Self::build(
            endpoints,
            Arc::new(transport),
            Arc::new(DownloadTransport),
            system_clock(),
        )
    }

    /// A config whose every request, downloads included, goes to `transport`.
    #[cfg(test)]
    pub(crate) fn with_transport(
        endpoints: GithubEndpoints,
        transport: SharedTransport,
        clock: Clock,
    ) -> Self {
        Self::build(endpoints, transport.clone(), transport, clock)
    }

    fn build(
        endpoints: GithubEndpoints,
        transport: SharedTransport,
        download: SharedTransport,
        clock: Clock,
    ) -> Self {
        Self(Arc::new(ConfigInner {
            endpoints,
            transport,
            download,
            clock,
            rate_limits: RateLimits::default(),
            viewer_logins: Mutex::default(),
            viewer_generation: AtomicU64::new(0),
            fallback_notes: Mutex::default(),
            token_hasher: RandomState::new(),
        }))
    }

    pub fn endpoints(&self) -> &GithubEndpoints {
        &self.0.endpoints
    }

    /// A stand-in for a token in long-lived maps.
    pub(crate) fn token_key(&self, token: &str) -> u64 {
        self.0.token_hasher.hash_one(token)
    }
}

impl Default for GithubConfig {
    fn default() -> Self {
        Self::new(GithubEndpoints::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_a_local_stand_in_and_trims_a_trailing_slash() {
        let endpoints =
            GithubEndpoints::loopback("http://127.0.0.1:4010/", "http://[::1]:4011/graphql")
                .unwrap();
        assert_eq!(endpoints.api(), "http://127.0.0.1:4010");
        assert_eq!(endpoints.graphql(), "http://[::1]:4011/graphql");
        assert!(endpoints.is_overridden());
        assert!(!GithubEndpoints::default().is_overridden());
    }

    #[test]
    fn refuses_any_other_host_so_the_token_never_leaves_the_machine() {
        assert!(
            GithubEndpoints::loopback(
                "https://ghe.example.com/api/v3",
                "http://127.0.0.1:1/graphql"
            )
            .is_err()
        );
        assert!(
            GithubEndpoints::loopback("http://127.0.0.1:1", "https://api.github.com/graphql")
                .is_err()
        );
        assert!(
            GithubEndpoints::loopback("http://localhost.example.com", "http://127.0.0.1:1")
                .is_err()
        );
    }

    #[test]
    fn refuses_credentials_a_query_or_a_fragment() {
        for bad in [
            "http://user:pass@127.0.0.1:1",
            "http://127.0.0.1:1?x=1",
            "http://127.0.0.1:1#x",
        ] {
            assert!(
                GithubEndpoints::loopback(bad, "http://127.0.0.1:1/graphql").is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn keys_a_token_without_keeping_it() {
        let config = GithubConfig::default();
        assert_eq!(config.token_key("t"), config.token_key("t"));
        assert_ne!(config.token_key("a"), config.token_key("b"));
    }
}
