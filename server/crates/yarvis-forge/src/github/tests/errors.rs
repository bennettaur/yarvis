#![allow(unused_imports)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde_json::json;

use crate::github::client::{GithubClient, create_github_client};
use crate::github::endpoints::{GithubEndpoints, system_clock};
use crate::github::errors::{ClientError, FailureReason, GithubError, github_error_from};
use crate::github::test_support::*;
use crate::github::transport::{HttpRequest, HttpResponse};

/// Any fixed moment well before the reset times these tests use.
const NOW_MS: i64 = 1_700_000_000_000;

fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.insert(
            HeaderName::from_bytes(name.to_ascii_lowercase().as_bytes()).unwrap(),
            HeaderValue::from_str(value).unwrap(),
        );
    }
    map
}

/// The error for a response whose body is `{ message }`, or empty without one.
fn error_for(
    status: u16,
    header_pairs: &[(&str, &str)],
    message: Option<&str>,
    request: &str,
) -> GithubError {
    let body = message
        .map(|m| json!({ "message": m }).to_string())
        .unwrap_or_default();
    github_error_from(
        status,
        &headers(header_pairs),
        body.as_bytes(),
        request,
        NOW_MS,
    )
}

mod github_error_from_tests {
    use super::*;

    #[test]
    fn reads_a_401_as_a_token_github_no_longer_accepts() {
        let e = error_for(401, &[], Some("Bad credentials"), "/user");
        assert_eq!(e.reason, FailureReason::Unauthorized);
        assert!(e.to_string().starts_with("github /user -> 401: "));
        assert!(e.explanation.contains("Sign in to GitHub again"));
    }

    #[test]
    fn points_at_the_sso_authorization_page_when_an_org_enforces_saml() {
        let e = error_for(
            403,
            &[(
                "X-GitHub-SSO",
                "required; url=https://github.com/orgs/acme/sso?x=1",
            )],
            None,
            "/repos/acme/app/issues",
        );
        assert_eq!(e.reason, FailureReason::SsoRequired);
        assert!(
            e.explanation
                .contains("https://github.com/orgs/acme/sso?x=1")
        );
    }

    #[test]
    fn names_the_permission_a_fine_grained_token_is_missing() {
        let e = error_for(
            403,
            &[("X-Accepted-GitHub-Permissions", "issues=read")],
            None,
            "/repos/o/r/issues",
        );
        assert_eq!(e.reason, FailureReason::MissingPermission);
        assert!(e.explanation.contains("issues=read"));
    }

    #[test]
    fn names_the_scope_a_classic_token_is_missing() {
        let e = error_for(
            403,
            &[
                ("X-Accepted-OAuth-Scopes", "repo"),
                ("X-OAuth-Scopes", "read:org"),
            ],
            None,
            "/repos/o/r/issues",
        );
        assert_eq!(e.reason, FailureReason::MissingPermission);
        assert!(e.explanation.contains("needs one of: repo; has: read:org"));
    }

    #[test]
    fn doesnt_blame_the_scopes_when_the_token_has_one_github_accepts() {
        let e = error_for(
            403,
            &[
                ("X-Accepted-OAuth-Scopes", "repo, public_repo"),
                ("X-OAuth-Scopes", "repo, read:org"),
            ],
            Some(
                "Although you appear to have the correct authorization credentials, the `acme` organization has enabled OAuth App access restrictions",
            ),
            "/repos/acme/app/issues",
        );
        assert_eq!(e.reason, FailureReason::Forbidden);
        assert!(e.explanation.contains("OAuth App access restrictions"));
    }

    #[test]
    fn tells_a_primary_rate_limit_apart_from_a_permission_problem() {
        let e = error_for(
            403,
            &[
                ("X-RateLimit-Remaining", "0"),
                ("X-RateLimit-Reset", "1900000000"),
            ],
            None,
            "/user",
        );
        assert_eq!(e.reason, FailureReason::RateLimited);
        assert!(e.explanation.contains("resets at"));
    }

    #[test]
    fn reads_retry_after_on_a_secondary_rate_limit() {
        let e = error_for(403, &[("Retry-After", "30")], None, "/user");
        assert_eq!(e.reason, FailureReason::RateLimited);
        assert!(e.explanation.contains("30 seconds"));
    }

    #[test]
    fn reads_a_secondary_limit_that_only_the_message_names() {
        let e = error_for(
            403,
            &[],
            Some("You have exceeded a secondary rate limit."),
            "/user",
        );
        assert_eq!(e.reason, FailureReason::RateLimited);
    }

    #[test]
    fn drops_an_html_error_page_rather_than_showing_it() {
        let e = github_error_from(
            502,
            &headers(&[("Content-Type", "text/html")]),
            b"<html><body>Bad gateway</body></html>",
            "/user",
            NOW_MS,
        );
        assert_eq!(e.explanation, "GitHub returned an error.");
    }

    #[test]
    fn explains_that_a_404_can_be_a_private_repo_the_token_cant_see() {
        let e = error_for(404, &[], Some("Not Found"), "/repos/o/r/issues");
        assert_eq!(e.reason, FailureReason::NotFound);
        assert!(e.explanation.contains("private repository"));
    }

    #[test]
    fn keeps_the_reasons_github_gives_for_a_422_in_either_entry_shape() {
        let body = json!({
            "message": "Validation Failed",
            "errors": [
                "line must be part of the diff",
                { "field": "path", "message": "is invalid" },
                { "field": "body", "code": "missing" },
                { "field": "side" },
                null,
                7,
            ],
        })
        .to_string();
        let e = github_error_from(
            422,
            &HeaderMap::new(),
            body.as_bytes(),
            "post comment",
            NOW_MS,
        );
        assert_eq!(
            e.details,
            vec![
                "line must be part of the diff",
                "path: is invalid",
                "body missing",
                "side",
            ]
        );
        assert_eq!(
            e.explanation,
            "GitHub returned an error: Validation Failed (line must be part of the diff; path: is invalid; body missing; side)"
        );
    }

    #[test]
    fn decides_a_refusals_reason_from_githubs_own_message_not_its_details() {
        let body =
            json!({ "message": "Forbidden", "errors": ["label rate limit exceeded"] }).to_string();
        let e = github_error_from(403, &HeaderMap::new(), body.as_bytes(), "add label", NOW_MS);
        assert_eq!(e.reason, FailureReason::Forbidden);
        assert!(e.explanation.contains("label rate limit exceeded"));
    }

    #[test]
    fn shows_the_details_alone_when_a_non_422_refusal_has_no_message() {
        let body = json!({ "errors": ["upstream timeout"] }).to_string();
        let e = github_error_from(
            500,
            &HeaderMap::new(),
            body.as_bytes(),
            "post comment",
            NOW_MS,
        );
        assert_eq!(e.explanation, "GitHub returned an error: upstream timeout");
    }

    #[test]
    fn keeps_422_reasons_short() {
        let errors: Vec<String> = (0..8).map(|_| "x".repeat(500)).collect();
        let body = json!({ "errors": errors }).to_string();
        let e = github_error_from(
            422,
            &HeaderMap::new(),
            body.as_bytes(),
            "post comment",
            NOW_MS,
        );
        assert_eq!(e.details.len(), 5);
        assert!(e.details.iter().all(|d| d.chars().count() == 200));
        assert!(
            e.explanation
                .starts_with("GitHub returned an error: Validation Failed (")
        );
    }
}

mod github_client_rate_limiting {
    use super::*;

    struct Step {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        message: Option<&'static str>,
    }

    fn step(status: u16) -> Step {
        Step {
            status,
            headers: Vec::new(),
            message: None,
        }
    }

    fn answer(next: &Step) -> HttpResponse {
        let body = next
            .message
            .map(|m| json!({ "message": m }).to_string())
            .unwrap_or_default();
        with_headers(response(next.status, body), &next.headers)
    }

    /// A GitHub that answers each call with the next step, 200 `[]` after that.
    fn scripted(
        steps: Vec<Step>,
    ) -> (
        impl Fn(HttpRequest) -> HttpResponse + Send + Sync,
        Recorder<()>,
    ) {
        let calls = Recorder::<()>::default();
        let recorded = calls.clone();
        let steps = Mutex::new(VecDeque::from(steps));
        let handler = move |_: HttpRequest| {
            recorded.push(());
            match steps.lock().unwrap().pop_front() {
                Some(next) => answer(&next),
                None => response(200, "[]"),
            }
        };
        (handler, calls)
    }

    /// A REST-only read, so these exercise the backoff without a GraphQL fallback in the way.
    async fn rest_read(gh: &GithubClient) -> Result<Vec<crate::types::pr::PrFile>, ClientError> {
        gh.pr_files("o", "r", 1).await
    }

    #[tokio::test]
    async fn calls_github_again_once_the_wait_has_passed() {
        let clock = TestClock::at(1_792_324_800_000); // 2026-10-18T12:00:00Z
        let (handler, calls) = scripted(vec![Step {
            headers: vec![("Retry-After", "30")],
            ..step(429)
        }]);
        let config = config_with(GithubEndpoints::default(), clock.clock(), move |r| {
            Ok(handler(r))
        });
        let gh = create_github_client(&config, "recovering-token");
        assert!(matches!(rest_read(&gh).await, Err(ClientError::Github(_))));
        clock.set(1_792_324_831_000); // 12:00:31Z
        assert!(rest_read(&gh).await.unwrap().is_empty());
        assert_eq!(calls.len(), 2);
    }

    #[tokio::test]
    async fn doesnt_hold_back_after_a_403_that_isnt_a_rate_limit() {
        let (handler, _) = scripted(vec![Step {
            headers: vec![("X-GitHub-SSO", "required; url=x")],
            ..step(403)
        }]);
        let gh = client_as("sso-token", handler);
        assert!(matches!(rest_read(&gh).await, Err(ClientError::Github(_))));
        assert!(rest_read(&gh).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn backs_off_a_secondary_limit_that_only_the_message_names() {
        let (handler, calls) = scripted(vec![Step {
            message: Some("You have exceeded a secondary rate limit"),
            ..step(403)
        }]);
        let gh = client_as("secondary-token", handler);
        assert!(matches!(rest_read(&gh).await, Err(ClientError::Github(_))));
        assert!(matches!(rest_read(&gh).await, Err(ClientError::Github(_))));
        assert_eq!(calls.len(), 1);
    }

    #[tokio::test]
    async fn limits_each_token_on_its_own() {
        let (limited, _) = scripted(vec![step(429)]);
        // One config, so the two clients share rate-limit state as the sidecar's module did.
        let shared = Arc::new(Mutex::new(Vec::<String>::new()));
        let limited = Arc::new(limited);
        let seen = shared.clone();
        let config = config_with(GithubEndpoints::default(), system_clock(), move |r| {
            let token = header_of(&r, "authorization").unwrap_or_default();
            seen.lock().unwrap().push(token.clone());
            Ok(if token.contains("token-a") {
                limited(r)
            } else {
                response(200, "[]")
            })
        });
        let a = create_github_client(&config, "token-a");
        assert!(rest_read(&a).await.is_err());
        let b = create_github_client(&config, "token-b");
        assert!(rest_read(&b).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn stops_calling_github_until_the_time_it_gave() {
        let calls = Recorder::<()>::default();
        let recorded = calls.clone();
        let gh = client_as("rate-limited-token", move |_| {
            recorded.push(());
            with_headers(response(429, ""), &[("Retry-After", "60")])
        });

        assert!(matches!(rest_read(&gh).await, Err(ClientError::Github(_))));
        let second = rest_read(&gh).await.unwrap_err();
        assert_eq!(second.reason(), Some(FailureReason::RateLimited));
        assert_eq!(calls.len(), 1);
    }

    #[tokio::test]
    async fn keeps_the_search_limit_apart_from_the_rest_of_the_api() {
        let paths = Recorder::<String>::default();
        let recorded = paths.clone();
        let gh = client_as("search-limited-token", move |r| {
            let path = pathname(&r);
            recorded.push(path.clone());
            if path.starts_with("/search/") {
                return with_headers(response(403, ""), &[("X-RateLimit-Remaining", "0")]);
            }
            response(200, "[]")
        });

        assert!(matches!(
            gh.search_issues("is:open").await,
            Err(ClientError::Github(_))
        ));
        assert!(rest_read(&gh).await.unwrap().is_empty());
        assert_eq!(
            paths.all(),
            vec!["/search/issues", "/repos/o/r/pulls/1/files"]
        );
    }
}
