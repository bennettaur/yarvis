//! Where the GitHub and Google clients send their requests.
//!
//! The real services, unless the demo or the e2e suite points them at local
//! fakes with `YARVIS_GITHUB_API_URL`, `YARVIS_GITHUB_GRAPHQL_URL`,
//! `YARVIS_GOOGLE_CALENDAR_API_URL` and `YARVIS_GOOGLE_TOKEN_URL`. A service's
//! stored credentials go wherever these point, and the variables could be
//! planted in the shell or launchd environment the server inherits, so an
//! override is used only when it names this machine.

use crate::features::google;
pub use yarvis_forge::github::GithubEndpoints;

const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];

#[derive(Debug, Clone, Default)]
pub struct ServiceEndpoints {
    pub github: GithubEndpoints,
    pub google: google::Endpoints,
}

impl ServiceEndpoints {
    pub fn from_env() -> Self {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    /// Overrides come in pairs, one pair per service, and a pair is used
    /// whole or not at all: with only one half set, the other would keep
    /// sending the same credentials to the real service.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let mut endpoints = Self::default();
        if let Some([api, graphql]) = pair(
            "GitHub",
            ["YARVIS_GITHUB_API_URL", "YARVIS_GITHUB_GRAPHQL_URL"],
            &lookup,
        ) {
            // Both halves already passed `parse_override`, which holds them to the
            // same rule `loopback` checks, so this only fails if the two drift apart.
            match GithubEndpoints::loopback(&api, &graphql) {
                Ok(github) => endpoints.github = github,
                Err(e) => tracing::warn!("[config] ignoring the GitHub overrides: {e}"),
            }
        }
        if let Some([calendar, token]) = pair(
            "Google",
            ["YARVIS_GOOGLE_CALENDAR_API_URL", "YARVIS_GOOGLE_TOKEN_URL"],
            &lookup,
        ) {
            endpoints.google = google::Endpoints { token, calendar };
        }
        endpoints
    }
}

fn pair(
    service: &str,
    names: [&str; 2],
    lookup: &impl Fn(&str) -> Option<String>,
) -> Option<[String; 2]> {
    let [a, b] = names.map(|name| parse_override(name, lookup(name).as_deref()));
    match (a, b) {
        (None, None) => None,
        (Some(a), Some(b)) => {
            tracing::info!("[config] {service} requests go to {a}");
            Some([a, b])
        }
        _ => {
            tracing::warn!(
                "[config] ignoring the {service} overrides: set both {} and {}",
                names[0],
                names[1]
            );
            None
        }
    }
}

/// One override, as a plain base URL on this machine: loopback only, with no
/// username, password, query or fragment to smuggle into the requests built
/// from it. Anything else is ignored with a warning, which leaves the real
/// service in use.
pub fn parse_override(name: &str, raw: Option<&str>) -> Option<String> {
    let value = raw.map(str::trim).filter(|v| !v.is_empty())?;
    let Ok(url) = url::Url::parse(value) else {
        tracing::warn!("[config] ignoring {name}: not a URL");
        return None;
    };
    let is_loopback = matches!(url.scheme(), "http" | "https")
        && url
            .host_str()
            .is_some_and(|host| LOOPBACK_HOSTS.contains(&host));
    if !is_loopback {
        tracing::warn!("[config] ignoring {name}: must point at localhost");
        return None;
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        tracing::warn!("[config] ignoring {name}: must be a base URL with no credentials or query");
        return None;
    }
    // Rebuilt from the parsed URL, so what's used is exactly what was checked.
    Some(format!(
        "{}{}",
        url.origin().ascii_serialization(),
        url.path().trim_end_matches('/')
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn parse(raw: &str) -> Option<String> {
        parse_override("X", Some(raw))
    }

    #[test]
    fn accepts_a_base_url_on_this_machine_and_trims_a_trailing_slash() {
        assert_eq!(
            parse("http://127.0.0.1:4010/").as_deref(),
            Some("http://127.0.0.1:4010")
        );
        assert_eq!(
            parse("http://localhost:4010/v3").as_deref(),
            Some("http://localhost:4010/v3")
        );
        assert_eq!(
            parse("http://[::1]:4010").as_deref(),
            Some("http://[::1]:4010")
        );
    }

    #[test]
    fn refuses_any_other_host_even_over_https() {
        assert_eq!(parse("https://ghe.example.com/api/v3"), None);
        assert_eq!(parse("http://api.example.com"), None);
    }

    #[test]
    fn refuses_credentials_a_query_or_a_fragment_which_would_travel_with_every_request() {
        assert_eq!(parse("http://user:pass@127.0.0.1:4010"), None);
        assert_eq!(parse("http://127.0.0.1:4010?x=1"), None);
        assert_eq!(parse("http://127.0.0.1:4010#x"), None);
    }

    #[test]
    fn treats_unset_blank_and_malformed_values_as_no_override() {
        assert_eq!(parse_override("X", None), None);
        assert_eq!(parse("  "), None);
        assert_eq!(parse("not a url"), None);
    }

    fn from(vars: &[(&str, &str)]) -> ServiceEndpoints {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        ServiceEndpoints::from_lookup(|name| vars.get(name).cloned())
    }

    #[test]
    fn reads_both_pairs_of_overrides() {
        let endpoints = from(&[
            ("YARVIS_GITHUB_API_URL", "http://127.0.0.1:1"),
            ("YARVIS_GITHUB_GRAPHQL_URL", "http://127.0.0.1:1/graphql"),
            (
                "YARVIS_GOOGLE_CALENDAR_API_URL",
                "http://127.0.0.1:2/calendar/v3",
            ),
            ("YARVIS_GOOGLE_TOKEN_URL", "http://127.0.0.1:2/token"),
        ]);
        assert_eq!(endpoints.github.api(), "http://127.0.0.1:1");
        assert_eq!(endpoints.github.graphql(), "http://127.0.0.1:1/graphql");
        assert_eq!(endpoints.google.calendar, "http://127.0.0.1:2/calendar/v3");
        assert_eq!(endpoints.google.token, "http://127.0.0.1:2/token");
    }

    #[test]
    fn ignores_half_a_pair_so_the_other_half_cant_send_the_token_to_the_real_service() {
        let endpoints = from(&[("YARVIS_GITHUB_API_URL", "http://127.0.0.1:1")]);
        assert_eq!(endpoints.github, GithubEndpoints::default());
    }

    #[test]
    fn ignores_half_a_google_pair_and_a_google_override_off_this_machine() {
        let default = google::Endpoints::default();
        let half = from(&[("YARVIS_GOOGLE_TOKEN_URL", "http://127.0.0.1:2/token")]);
        assert_eq!(half.google.token, default.token);
        assert_eq!(half.google.calendar, default.calendar);

        let remote = from(&[
            (
                "YARVIS_GOOGLE_CALENDAR_API_URL",
                "https://calendar.example.com/calendar/v3",
            ),
            ("YARVIS_GOOGLE_TOKEN_URL", "http://127.0.0.1:2/token"),
        ]);
        assert_eq!(remote.google.token, default.token);
        assert_eq!(remote.google.calendar, default.calendar);
    }
}
