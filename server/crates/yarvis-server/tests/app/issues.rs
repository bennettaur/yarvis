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
        let (status, body) = api.get("/api/issues/github/detail/octo/repo/1").await;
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
