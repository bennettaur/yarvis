//! Tests for the issue routes. Ported from `sidecar/src/issues/routes.test.ts`.
//!
//! The guard and validation cases are refused before any GitHub call. The
//! cases that need a fake GitHub (editing, commenting, repo metadata, a
//! successful create) wait on the shared GitHub config.

use axum::http::StatusCode;
use serde_json::json;

use crate::common::features::Api;

async fn configured() -> Api {
    let api = Api::new().await;
    api.state
        .secrets
        .set_secret("github_token", "ghp_test".into())
        .unwrap();
    api
}

async fn add_repo(api: &Api, owner: &str, repo: &str, pull_issues: bool) {
    sqlx::query(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path, pull_issues)
         VALUES ($1, $2, $1, $3, $4, $5)",
    )
    .bind(repo)
    .bind(owner)
    .bind(format!("git@github.com:{owner}/{repo}.git"))
    .bind(format!("/tmp/{repo}"))
    .bind(pull_issues)
    .execute(api.db())
    .await
    .unwrap();
}

mod auth_and_guards {
    use super::*;

    #[tokio::test]
    async fn requires_the_bearer_token() {
        let api = configured().await;
        let (status, _) = api
            .call_as(None, "GET", "/api/issues/github/repos", None)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn answers_404_for_an_unsupported_provider() {
        let api = configured().await;
        let (status, _) = api.get("/api/issues/linear/repos").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn answers_404_for_a_github_only_route_for_jira() {
        let api = configured().await;
        let (status, _) = api.get("/api/issues/jira/repos").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn answers_503_when_no_database_is_configured() {
        let api = Api::without_db().await;
        let (status, _) = api.get("/api/issues/github/repos").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn answers_400_for_live_queries_when_no_github_token_is_configured() {
        let api = Api::new().await;
        let (status, body) = api.get("/api/issues/github/assigned").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["reason"], "missing_token");
    }
}

mod input_validation {
    use super::*;

    #[tokio::test]
    async fn refuses_search_without_a_query() {
        let api = configured().await;
        let (status, _) = api.get("/api/issues/github/search").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_a_detail_request_with_an_invalid_owner() {
        let api = configured().await;
        let (status, _) = api.get("/api/issues/github/detail/bad..owner/repo/1").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_a_detail_request_with_a_non_numeric_issue_id() {
        let api = configured().await;
        let (status, _) = api.get("/api/issues/github/detail/octo/repo/abc").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_creating_an_issue_without_a_title() {
        let api = configured().await;
        let (status, _) = api
            .call(
                "POST",
                "/api/issues/github/create/octo/repo",
                Some(json!({ "body": "no title" })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_creating_an_issue_whose_title_is_only_whitespace() {
        let api = configured().await;
        let (status, _) = api
            .call(
                "POST",
                "/api/issues/github/create/octo/repo",
                Some(json!({ "title": "   " })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_creating_an_issue_in_a_repo_whose_owner_is_invalid() {
        let api = configured().await;
        let (status, _) = api
            .call(
                "POST",
                "/api/issues/github/create/bad..owner/repo",
                Some(json!({ "title": "x" })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn answers_404_creating_an_issue_for_a_non_github_provider() {
        let api = configured().await;
        let (status, _) = api
            .call(
                "POST",
                "/api/issues/jira/create/octo/repo",
                Some(json!({ "title": "x" })),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    async fn update(api: &Api, body: serde_json::Value) -> StatusCode {
        api.call("PATCH", "/api/issues/github/detail/octo/repo/1", Some(body))
            .await
            .0
    }

    #[tokio::test]
    async fn refuses_an_update_that_carries_no_fields() {
        let api = configured().await;
        assert_eq!(update(&api, json!({})).await, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_an_update_with_an_unknown_state() {
        let api = configured().await;
        assert_eq!(
            update(&api, json!({ "state": "merged" })).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn refuses_an_update_carrying_more_assignees_than_github_accepts() {
        let api = configured().await;
        let assignees: Vec<String> = (0..11).map(|i| format!("user{i}")).collect();
        assert_eq!(
            update(&api, json!({ "assignees": assignees })).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn refuses_an_update_with_a_blank_label_name() {
        let api = configured().await;
        assert_eq!(
            update(&api, json!({ "labels": ["bug", "  "] })).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn refuses_a_comment_with_a_blank_body() {
        let api = configured().await;
        let (status, _) = api
            .call(
                "POST",
                "/api/issues/github/detail/octo/repo/1/comments",
                Some(json!({ "body": "   " })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_a_comment_on_a_non_numeric_issue_id() {
        let api = configured().await;
        let (status, _) = api
            .call(
                "POST",
                "/api/issues/github/detail/octo/repo/abc/comments",
                Some(json!({ "body": "hi" })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// The sidecar answered 400 for an encoded separator; `native_guard`
    /// answers 404 for it on every ported route, before the handler.
    #[tokio::test]
    async fn never_routes_an_encoded_separator_or_dot_segment() {
        let api = configured().await;
        for path in [
            "/api/issues/github/repo-meta/oct%2Fo..%2Fx/repo",
            "/api/issues/github/repo-meta/octo/%2E%2E",
            "/api/issues/github/repo-meta/octo/re%2Fpo",
        ] {
            let (status, _) = api.get(path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        }
    }

    #[tokio::test]
    async fn answers_404_for_repo_meta_for_jira() {
        let api = configured().await;
        let (status, _) = api.get("/api/issues/jira/repo-meta/octo/repo").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn refuses_start_work_with_a_missing_title() {
        let api = configured().await;
        let (status, _) = api
            .call(
                "POST",
                "/api/issues/github/start-work",
                Some(json!({ "sourceKey": "octo/repo", "externalId": "1" })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_start_work_on_a_non_integer_issue_id() {
        let api = configured().await;
        let (status, body) = api
            .call(
                "POST",
                "/api/issues/github/start-work",
                Some(json!({ "sourceKey": "octo/repo", "externalId": "abc", "title": "x" })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"].as_str().unwrap().contains("bad issue id"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn refuses_start_work_for_a_repo_that_is_not_registered() {
        let api = configured().await;
        let (status, body) = api
            .call(
                "POST",
                "/api/issues/github/start-work",
                Some(json!({ "sourceKey": "octo/repo", "externalId": "4", "title": "x" })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"].as_str().unwrap().contains("not registered"),
            "{body}"
        );
    }
}

mod creating_an_issue {
    use super::*;

    async fn create_in(api: &Api, owner: &str, repo: &str) -> (StatusCode, serde_json::Value) {
        api.call(
            "POST",
            &format!("/api/issues/github/create/{owner}/{repo}"),
            Some(json!({ "title": "Fix the thing" })),
        )
        .await
    }

    #[tokio::test]
    async fn refuses_a_repo_that_is_registered_but_not_set_to_pull_issues() {
        let api = configured().await;
        add_repo(&api, "octo", "web", false).await;
        let (status, body) = create_in(&api, "octo", "web").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("not set to pull issues"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn refuses_a_repo_the_user_never_registered() {
        let api = configured().await;
        let (status, _) = create_in(&api, "someone", "else").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

mod configured_repos {
    use super::*;

    #[tokio::test]
    async fn lists_only_repos_set_to_pull_issues() {
        let api = configured().await;
        add_repo(&api, "octo", "web", true).await;
        add_repo(&api, "octo", "quiet", false).await;
        let (status, body) = api.get("/api/issues/github/repos").await;
        assert_eq!(status, StatusCode::OK);
        let names: Vec<&str> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["repo"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["web"]);
    }
}

mod saved_filters {
    use super::*;

    #[tokio::test]
    async fn creates_lists_and_deletes_a_filter_per_provider() {
        let api = Api::new().await;
        let (status, created) = api
            .call(
                "POST",
                "/api/issues/jira/filters",
                Some(json!({ "name": "Mine", "query": "assignee = currentUser()" })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(created["name"], "Mine");

        let (_, jira) = api.get("/api/issues/jira/filters").await;
        assert_eq!(jira.as_array().unwrap().len(), 1);
        let (_, github) = api.get("/api/issues/github/filters").await;
        assert_eq!(github, json!([]));

        let id = created["id"].as_str().unwrap();
        let (status, body) = api
            .call("DELETE", &format!("/api/issues/jira/filters/{id}"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["deleted"], true);
        let (_, jira) = api.get("/api/issues/jira/filters").await;
        assert_eq!(jira, json!([]));
    }

    #[tokio::test]
    async fn deleting_an_id_that_is_not_a_uuid_deletes_nothing() {
        let api = Api::new().await;
        let (status, body) = api
            .call("DELETE", "/api/issues/github/filters/not-a-uuid", None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["deleted"], false);
    }

    #[tokio::test]
    async fn refuses_a_filter_with_an_empty_query() {
        let api = Api::new().await;
        let (status, _) = api
            .call(
                "POST",
                "/api/issues/github/filters",
                Some(json!({ "name": "x", "query": "" })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

mod stars {
    use super::*;

    #[tokio::test]
    async fn stars_and_unstars_an_issue_once() {
        let api = Api::new().await;
        let star = json!({ "sourceKey": "octo/web", "externalId": "7", "title": "Bug" });
        for _ in 0..2 {
            let (status, _) = api
                .call("POST", "/api/issues/github/stars", Some(star.clone()))
                .await;
            assert_eq!(status, StatusCode::CREATED);
        }
        let (_, list) = api.get("/api/issues/github/stars").await;
        assert_eq!(list.as_array().unwrap().len(), 1);
        assert_eq!(list[0]["externalId"], "7");

        let (status, body) = api
            .call(
                "DELETE",
                "/api/issues/github/stars?sourceKey=octo/web&externalId=7",
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["deleted"], true);
        let (_, list) = api.get("/api/issues/github/stars").await;
        assert_eq!(list, json!([]));
    }

    #[tokio::test]
    async fn refuses_an_unstar_without_both_keys() {
        let api = Api::new().await;
        let (status, _) = api
            .call(
                "DELETE",
                "/api/issues/github/stars?sourceKey=octo/web",
                None,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_an_overlong_external_id() {
        let api = Api::new().await;
        let (status, _) = api
            .call(
                "POST",
                "/api/issues/azure/stars",
                Some(json!({ "sourceKey": "Proj", "externalId": "1".repeat(65) })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn lists_no_links_for_a_provider_with_none() {
    let api = Api::new().await;
    let (status, body) = api.get("/api/issues/azure/links").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!([]));
}

/// A GitHub on a loopback port. GraphQL always answers 502, so every read
/// falls back to REST and `answer` alone decides what GitHub says.
mod fake_github {
    use std::sync::{Arc, Mutex};

    use axum::body::Bytes;
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::IntoResponse;
    use yarvis_forge::github::GithubEndpoints;

    use crate::common::features::Api;

    pub type Answer = dyn Fn(&Method, &str, &str) -> (u16, String) + Send + Sync;

    #[derive(Clone, Default)]
    pub struct Calls(Arc<Mutex<Vec<(String, String)>>>);

    impl Calls {
        /// `"METHOD /path"` for each REST call, in order.
        pub fn lines(&self) -> Vec<String> {
            self.0
                .lock()
                .unwrap()
                .iter()
                .map(|(l, _)| l.clone())
                .collect()
        }

        /// The JSON bodies sent with `method`.
        pub fn bodies(&self, method: &str) -> Vec<serde_json::Value> {
            self.0
                .lock()
                .unwrap()
                .iter()
                .filter(|(l, _)| l.starts_with(&format!("{method} ")))
                .map(|(_, b)| serde_json::from_str(b).unwrap())
                .collect()
        }
    }

    /// Points `api`'s GitHub clients at a fake that answers with `answer`.
    pub async fn install(
        api: &mut Api,
        answer: impl Fn(&Method, &str, &str) -> (u16, String) + Send + Sync + 'static,
    ) -> Calls {
        let calls = Calls::default();
        let answer: Arc<Answer> = Arc::new(answer);
        let recorded = calls.clone();
        let router = axum::Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| {
            let answer = answer.clone();
            let recorded = recorded.clone();
            async move {
                let path = uri.path_and_query().map_or("", |p| p.as_str()).to_string();
                if path == "/graphql" {
                    return (StatusCode::BAD_GATEWAY, "graphql is down").into_response();
                }
                let body = String::from_utf8_lossy(&body).to_string();
                recorded
                    .0
                    .lock()
                    .unwrap()
                    .push((format!("{method} {path}"), body.clone()));
                let (status, reply) = answer(&method, &path, &body);
                (StatusCode::from_u16(status).unwrap(), reply).into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let endpoints =
            GithubEndpoints::loopback(&format!("http://{addr}"), &format!("http://{addr}/graphql"))
                .unwrap();
        api.state.forge = yarvis_server::features::github::State::new(endpoints);
        calls
    }
}

mod updating_an_issue {
    use super::*;

    async fn patch_issue(api: &Api, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
        api.call("PATCH", "/api/issues/github/detail/octo/repo/1", Some(body))
            .await
    }

    #[tokio::test]
    async fn responds_with_detail_fetched_after_the_edit_not_the_callers_input() {
        let mut api = configured().await;
        let calls = fake_github::install(&mut api, |_, path, _| {
            if path.contains("/comments") {
                return (200, "[]".into());
            }
            // GitHub's stored title differs from the request on purpose.
            let issue = json!({ "number": 1, "title": "As stored by GitHub", "body": "b", "state": "closed" });
            (200, issue.to_string())
        })
        .await;

        let (status, body) =
            patch_issue(&api, json!({ "title": "As sent", "state": "closed" })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["externalId"], "1");
        assert_eq!(body["title"], "As stored by GitHub");
        assert_eq!(body["state"], "closed");
        assert_eq!(body["sourceKey"], "octo/repo");
        assert_eq!(calls.lines()[0], "PATCH /repos/octo/repo/issues/1");
    }

    #[tokio::test]
    async fn passes_githubs_refusal_of_the_edit_through_with_its_reason() {
        let mut api = configured().await;
        fake_github::install(&mut api, |_, _, _| {
            (403, json!({ "message": "no write access" }).to_string())
        })
        .await;
        let (status, body) = patch_issue(&api, json!({ "state": "closed" })).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["reason"], "forbidden");
        assert!(
            body["error"].as_str().unwrap().contains("no write access"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn answers_502_when_github_itself_fails() {
        let mut api = configured().await;
        fake_github::install(&mut api, |_, _, _| (500, "oops".into())).await;
        let (status, body) = patch_issue(&api, json!({ "state": "closed" })).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["reason"], "upstream_error");
    }

    #[tokio::test]
    async fn forwards_an_empty_label_set_so_clearing_every_label_reaches_github() {
        let mut api = configured().await;
        let calls = fake_github::install(&mut api, |_, path, _| {
            if path.contains("/comments") {
                return (200, "[]".into());
            }
            (
                200,
                json!({ "number": 1, "title": "t", "labels": [] }).to_string(),
            )
        })
        .await;
        let (status, body) =
            patch_issue(&api, json!({ "labels": [], "assignees": ["alice"] })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            calls.bodies("PATCH"),
            [json!({ "labels": [], "assignees": ["alice"] })]
        );
    }
}

mod commenting_and_repo_metadata {
    use axum::http::Method;

    use super::*;

    #[tokio::test]
    async fn posts_the_comment_and_responds_with_detail_fetched_afterwards() {
        let mut api = configured().await;
        let calls = fake_github::install(&mut api, |method, path, _| {
            if *method == Method::GET && path.contains("/comments") {
                let stored = json!([{ "user": { "login": "me" }, "body": "as stored", "created_at": "2026-01-03" }]);
                return (200, stored.to_string());
            }
            if *method == Method::POST {
                return (201, "{}".into());
            }
            (200, json!({ "number": 1, "title": "t" }).to_string())
        })
        .await;
        let (status, body) = api
            .call(
                "POST",
                "/api/issues/github/detail/octo/repo/1/comments",
                Some(json!({ "body": "  as sent  " })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        // The stored comment comes back, not the draft that was posted.
        assert_eq!(body["comments"][0]["author"], "me");
        assert_eq!(body["comments"][0]["body"], "as stored");
        assert_eq!(body["comments"][0]["createdAt"], "2026-01-03");
        assert_eq!(calls.lines()[0], "POST /repos/octo/repo/issues/1/comments");
    }

    #[tokio::test]
    async fn answers_403_when_github_rejects_the_comment() {
        let mut api = configured().await;
        fake_github::install(&mut api, |_, _, _| (403, "locked".into())).await;
        let (status, _) = api
            .call(
                "POST",
                "/api/issues/github/detail/octo/repo/1/comments",
                Some(json!({ "body": "hi" })),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn serves_the_repos_label_and_assignee_sets() {
        let mut api = configured().await;
        fake_github::install(&mut api, |_, path, _| {
            if path.starts_with("/repos/octo/repo/labels") {
                return (
                    200,
                    json!([{ "name": "bug", "color": "d73a4a" }]).to_string(),
                );
            }
            (200, json!([{ "login": "alice" }]).to_string())
        })
        .await;
        let (status, body) = api.get("/api/issues/github/repo-meta/octo/repo").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body,
            json!({
                "labels": [{ "name": "bug", "color": "d73a4a" }],
                "assignees": ["alice"],
                "truncated": { "labels": false, "assignees": false },
            })
        );
    }

    #[tokio::test]
    async fn answers_404_with_the_reason_when_github_cant_find_the_repo() {
        let mut api = configured().await;
        fake_github::install(&mut api, |_, _, _| (404, "nope".into())).await;
        let (status, body) = api.get("/api/issues/github/repo-meta/octo/repo").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body["reason"], "not_found");
    }
}

#[tokio::test]
async fn creating_opens_the_issue_in_a_repo_configured_to_pull_issues() {
    let mut api = configured().await;
    add_repo(&api, "octo", "web", true).await;
    fake_github::install(&mut api, |_, _, _| {
        (
            201,
            json!({ "number": 12, "title": "Fix the thing", "state": "open" }).to_string(),
        )
    })
    .await;
    let (status, body) = api
        .call(
            "POST",
            "/api/issues/github/create/octo/web",
            Some(json!({ "title": "Fix the thing" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["externalId"], "12");
    assert_eq!(body["sourceKey"], "octo/web");
}

mod live_lists {
    use super::*;

    fn issue(number: i64, created_at: &str) -> serde_json::Value {
        json!({ "number": number, "title": format!("#{number}"), "state": "open", "created_at": created_at })
    }

    #[tokio::test]
    async fn lists_the_viewers_issues_across_configured_repos_newest_first() {
        let mut api = configured().await;
        add_repo(&api, "octo", "web", true).await;
        add_repo(&api, "octo", "api", true).await;
        let calls = fake_github::install(&mut api, |_, path, _| {
            if path == "/user" {
                return (200, json!({ "login": "me" }).to_string());
            }
            if path.starts_with("/repos/octo/web/issues") {
                return (200, json!([issue(1, "2026-01-01T00:00:00Z")]).to_string());
            }
            (200, json!([issue(2, "2026-02-01T00:00:00Z")]).to_string())
        })
        .await;
        let (status, body) = api.get("/api/issues/github/assigned").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let ids: Vec<&str> = body
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["externalId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["2", "1"]);
        let lists: Vec<String> = calls
            .lines()
            .into_iter()
            .filter(|l| l.contains("/issues?"))
            .collect();
        assert_eq!(lists.len(), 2);
        assert!(lists.iter().all(|l| l.contains("assignee=me")), "{lists:?}");
    }

    #[tokio::test]
    async fn answers_an_empty_list_without_calling_github_when_no_repo_pulls_issues() {
        let mut api = configured().await;
        let calls = fake_github::install(&mut api, |_, _, _| (500, "unused".into())).await;
        let (status, body) = api.get("/api/issues/github/all").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!([]));
        assert!(calls.lines().is_empty(), "{:?}", calls.lines());
    }
}

/// Checks each tool of `family` against the sidecar's snapshot in
/// `tests/fixtures/tool_schemas/{fixture}.json`, one tool at a time so a
/// failure names the tool.
pub fn assert_family_matches(
    family: &yarvis_server::features::chat::tool_family::ToolFamily,
    fixture: &str,
) {
    let path = format!(
        "{}/tests/fixtures/tool_schemas/{fixture}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let expected: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let expected = expected.as_object().unwrap();
    let mut names = Vec::new();
    for tool in &family.tools {
        let spec = tool.tool.spec();
        names.push(spec.name.clone());
        let Some(want) = expected.get(&spec.name) else {
            panic!("{} isn't in {fixture}.json", spec.name);
        };
        assert_eq!(
            spec.description.as_deref(),
            want["description"].as_str(),
            "{} description",
            spec.name
        );
        assert_eq!(
            spec.input_schema, want["inputSchema"],
            "{} inputSchema",
            spec.name
        );
    }
    names.sort();
    let mut want_names: Vec<String> = expected.keys().cloned().collect();
    want_names.sort();
    assert_eq!(names, want_names, "tool names in {fixture}.json");
}

/// Runs `name` from `family` with `input`, as a turn would.
pub async fn run_tool(
    family: &yarvis_server::features::chat::tool_family::ToolFamily,
    name: &str,
    input: serde_json::Value,
) -> Result<serde_json::Value, yarvis_llm::generate::ToolError> {
    let tool = family
        .tools
        .iter()
        .find(|t| t.tool.spec().name == name)
        .unwrap_or_else(|| panic!("no tool {name}"));
    tool.tool
        .execute(
            input,
            yarvis_llm::generate::ToolContext {
                tool_call_id: "call-1".into(),
                messages: std::sync::Arc::default(),
                cancel: tokio_util::sync::CancellationToken::new(),
            },
        )
        .await
}
