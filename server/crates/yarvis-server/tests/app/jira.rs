//! Tests for JIRA. Ported from `sidecar/src/jira/routes.test.ts`.
//!
//! Every case is refused by the auth guard, the database guard, the JIRA
//! config gate or input validation before any JIRA call, so no fake JIRA is
//! needed.

use axum::http::StatusCode;
use serde_json::json;
use yarvis_server::settings::TextField;

use crate::common::features::Api;

fn configure(api: &Api, base_url: &str) {
    let settings = api.state.secrets.settings();
    settings
        .set_text_field(TextField::JiraBaseUrl, Some(base_url.into()))
        .unwrap();
    settings
        .set_text_field(TextField::JiraEmail, Some("me@acme.com".into()))
        .unwrap();
    api.state
        .secrets
        .set_secret("jira_api_token", "token".into())
        .unwrap();
}

async fn configured() -> Api {
    let api = Api::new().await;
    configure(&api, "https://acme.atlassian.net");
    api
}

mod auth_and_guards {
    use super::*;

    #[tokio::test]
    async fn requires_the_bearer_token() {
        let api = configured().await;
        let (status, _) = api.call_as(None, "GET", "/api/jira/assigned", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn answers_503_when_no_database_is_configured() {
        let api = Api::without_db().await;
        configure(&api, "https://acme.atlassian.net");
        let (status, _) = api.get("/api/jira/assigned").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn answers_400_with_a_reason_when_jira_is_not_configured() {
        let api = Api::new().await;
        let (status, body) = api.get("/api/jira/assigned").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["reason"], "missing_base_url");
    }

    #[tokio::test]
    async fn answers_400_for_a_non_atlassian_base_url_rather_than_sending_the_token() {
        let api = Api::new().await;
        configure(&api, "https://evil.example.com");
        let (status, body) = api.get("/api/jira/assigned").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["reason"], "invalid_base_url");
    }

    #[tokio::test]
    async fn names_the_first_missing_value() {
        let api = Api::new().await;
        let settings = api.state.secrets.settings();
        settings
            .set_text_field(
                TextField::JiraBaseUrl,
                Some("https://acme.atlassian.net".into()),
            )
            .unwrap();
        let (_, body) = api.get("/api/jira/viewer").await;
        assert_eq!(body["reason"], "missing_email");
        settings
            .set_text_field(TextField::JiraEmail, Some("me@acme.com".into()))
            .unwrap();
        let (_, body) = api.get("/api/jira/viewer").await;
        assert_eq!(body["reason"], "missing_token");
    }
}

mod input_validation {
    use super::*;

    #[tokio::test]
    async fn refuses_search_without_a_jql_query() {
        let api = configured().await;
        let (status, _) = api.get("/api/jira/search").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_a_jql_query_over_2000_characters() {
        let api = configured().await;
        let jql = "a".repeat(2001);
        let (status, body) = api.get(&format!("/api/jira/search?jql={jql}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "jql too long");
    }

    #[tokio::test]
    async fn refuses_a_detail_request_with_a_malformed_issue_key() {
        let api = configured().await;
        let (status, _) = api.get("/api/jira/issue/notakey").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_a_key_that_would_reach_another_endpoint() {
        let api = configured().await;
        for key in ["PROJ-1%3Fx%3D1", "PROJ-1%23x", "PROJ-1%20", "PROJ-1.json"] {
            let (status, _) = api.get(&format!("/api/jira/issue/{key}")).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{key}");
        }
        let (status, _) = api.get("/api/jira/projects/A%3Fx/issue-types").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// `native_guard` refuses dot segments and encoded slashes for every
    /// ported route, so these never reach the handler.
    #[tokio::test]
    async fn never_routes_a_key_that_climbs_out_of_the_path() {
        let api = configured().await;
        for key in ["PROJ-1%2F..%2F..%2Fmyself", "..", "PROJ-1%5C..%5Cx"] {
            let (status, _) = api.get(&format!("/api/jira/issue/{key}")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{key}");
        }
        let (status, _) = api.get("/api/jira/projects/..%2Fx/issue-types").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn refuses_a_transition_with_no_body() {
        let api = configured().await;
        let (status, _) = api
            .call("POST", "/api/jira/issue/PROJ-1/transition", None)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_create_issue_with_a_missing_summary() {
        let api = configured().await;
        let (status, _) = api
            .call(
                "POST",
                "/api/jira/issues",
                Some(json!({ "projectKey": "PROJ", "issueTypeName": "Task" })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_an_update_with_no_fields() {
        let api = configured().await;
        let (status, body) = api
            .call("PATCH", "/api/jira/issue/PROJ-1", Some(json!({})))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "no fields to update");
    }

    #[tokio::test]
    async fn refuses_an_assignee_body_without_account_id() {
        let api = configured().await;
        let (status, _) = api
            .call("PUT", "/api/jira/issue/PROJ-1/assignee", Some(json!({})))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn refuses_start_work_for_a_bad_key_or_repo_id() {
        let api = configured().await;
        for body in [
            json!({ "sourceKey": "PROJ", "externalId": "../x", "title": "t" }),
            json!({ "sourceKey": "PR/OJ", "externalId": "PROJ-1", "title": "t" }),
            json!({ "sourceKey": "PROJ", "externalId": "PROJ-1", "title": "t", "repoIds": ["nope"] }),
        ] {
            let (status, _) = api
                .call("POST", "/api/jira/start-work", Some(body.clone()))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
    }
}

mod tool_schemas {
    use yarvis_server::features::chat::tool_family::ToolDeps;
    use yarvis_server::features::jira::tools;

    use super::*;
    use crate::issues::assert_family_matches;

    #[tokio::test]
    async fn match_the_sidecars() {
        let api = Api::new().await;
        let deps = ToolDeps::for_metadata(&api.state);
        assert_family_matches(&tools::tools(&deps), "jira");
    }

    #[tokio::test]
    async fn describe_a_remote_controllable_session_when_the_turn_has_remote_control() {
        let api = Api::new().await;
        let deps = ToolDeps {
            remote_control: true,
            ..ToolDeps::for_metadata(&api.state)
        };
        assert_family_matches(&tools::tools(&deps), "jira.remoteControl");
    }
}

mod tools_without_jira {
    use yarvis_llm::generate::ToolError;
    use yarvis_server::features::chat::tool_family::ToolDeps;
    use yarvis_server::features::jira::tools;

    use super::*;
    use crate::issues::run_tool;

    #[tokio::test]
    async fn return_an_error_not_a_failure_when_jira_is_not_configured() {
        let api = Api::new().await;
        let family = tools::tools(&ToolDeps::for_metadata(&api.state));
        for (name, input) in [
            ("jira_search_issues", json!({ "jql": "x" })),
            ("jira_get_issue", json!({ "key": "PROJ-1" })),
            (
                "jira_create_issue",
                json!({ "projectKey": "PROJ", "summary": "s", "issueTypeName": "Task" }),
            ),
        ] {
            let result = run_tool(&family, name, input).await.unwrap();
            let error = result["error"].as_str().unwrap_or_default();
            assert!(error.contains("not configured"), "{name}: {result}");
        }
    }

    #[tokio::test]
    async fn refuse_a_key_that_could_reach_another_endpoint() {
        let api = configured().await;
        let family = tools::tools(&ToolDeps::for_metadata(&api.state));
        for name in ["jira_get_issue", "jira_comment_on_issue"] {
            let result = run_tool(
                &family,
                name,
                json!({ "key": "PROJ-1/../myself", "body": "x" }),
            )
            .await;
            assert!(
                matches!(result, Err(ToolError::InvalidInput(_))),
                "{name}: {result:?}"
            );
        }
    }

    #[tokio::test]
    async fn refuse_an_update_with_no_fields() {
        let api = configured().await;
        let family = tools::tools(&ToolDeps::for_metadata(&api.state));
        let result = run_tool(&family, "jira_update_issue", json!({ "key": "PROJ-1" })).await;
        assert_eq!(
            result,
            Err(ToolError::InvalidInput("no fields to update".into()))
        );
    }
}
