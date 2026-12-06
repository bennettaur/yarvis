//! Tests for JIRA. Ported from `sidecar/src/jira/routes.test.ts`.
//!
//! The cases that reach JIRA run against `fake_jira`, a stand-in transport.

use axum::http::StatusCode;
use serde_json::json;
use yarvis_server::settings::TextField;

use crate::common::features::{Api, fenced_under};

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

/// A stand-in for JIRA, put in place through
/// `features::github::State::with_jira_transport`.
pub mod fake_jira {
    use std::sync::{Arc, Mutex};

    use futures_util::FutureExt;
    use futures_util::future::BoxFuture;
    use serde_json::Value;
    use yarvis_forge::github::GithubEndpoints;
    use yarvis_forge::jira::{ClientError, Request, Response, Transport};

    use crate::common::features::Api;

    /// One request: method, path after `/rest/api/3` with its query, and JSON
    /// body (null when there was none).
    pub type Sent = (String, String, Value);

    const API: &str = "https://acme.atlassian.net/rest/api/3";

    struct Fake {
        /// Answers keyed by "METHOD path", the path without its query.
        /// `Err(status)` answers with that status; anything unlisted gets 404.
        routes: Vec<(String, Result<Value, u16>)>,
        sent: Arc<Mutex<Vec<Sent>>>,
    }

    impl Transport for Fake {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, ClientError>> {
            let body = request
                .body
                .as_deref()
                .map_or(Value::Null, |b| serde_json::from_slice(b).unwrap());
            let path = request.url.trim_start_matches(API).to_string();
            let key = format!(
                "{} {}",
                request.method,
                path.split('?').next().unwrap_or_default()
            );
            self.sent
                .lock()
                .unwrap()
                .push((request.method.to_string(), path, body));
            let response = match self.routes.iter().find(|(k, _)| *k == key).map(|(_, r)| r) {
                Some(Ok(v)) => Response {
                    status: 200,
                    body: v.to_string().into_bytes(),
                },
                Some(Err(status)) => Response {
                    status: *status,
                    body: br#"{"errorMessages":["refused"]}"#.to_vec(),
                },
                None => Response {
                    status: 404,
                    body: b"not found".to_vec(),
                },
            };
            async move { Ok(response) }.boxed()
        }
    }

    /// Answers JIRA calls from `routes`, and returns what was sent.
    pub fn install(
        api: &mut Api,
        routes: Vec<(&str, Result<Value, u16>)>,
    ) -> Arc<Mutex<Vec<Sent>>> {
        let sent = Arc::default();
        let fake = Fake {
            routes: routes
                .into_iter()
                .map(|(k, r)| (k.to_string(), r))
                .collect(),
            sent: Arc::clone(&sent),
        };
        let endpoints =
            GithubEndpoints::loopback("http://127.0.0.1:9", "http://127.0.0.1:9/graphql").unwrap();
        api.state.forge =
            yarvis_server::features::github::State::with_jira_transport(endpoints, Arc::new(fake));
        sent
    }

    /// The requests that changed something, as "METHOD path" and body.
    pub fn writes(sent: &Arc<Mutex<Vec<Sent>>>) -> Vec<(String, Value)> {
        sent.lock()
            .unwrap()
            .iter()
            .filter(|(m, _, _)| m != "GET")
            .map(|(m, p, b)| (format!("{m} {p}"), b.clone()))
            .collect()
    }
}

/// The tools against a fake JIRA. Ported from `sidecar/src/jira/tools.test.ts`.
mod tools_with_jira {
    use serde_json::Value;
    use yarvis_server::features::chat::tool_family::{ToolDeps, ToolFamily};
    use yarvis_server::features::jira::tools;

    use super::*;
    use crate::issues::run_tool;

    /// A zero-width space and an HTML comment: the hidden content
    /// `sanitize_issue_text` strips. A field forwarded raw keeps the marker.
    fn hostile(visible: &str) -> String {
        format!("{}\u{200b}{}<!--x-->", &visible[..2], &visible[2..])
    }

    fn adf(text: &str) -> Value {
        json!({ "type": "doc", "version": 1, "content": [
            { "type": "paragraph", "content": [{ "type": "text", "text": text }] }
        ]})
    }

    fn issue() -> Value {
        json!({ "key": "PROJ-1", "fields": {
            "summary": hostile("Fix login"),
            "reporter": { "displayName": hostile("Jane Doe") },
            "assignee": { "displayName": hostile("Bob Smith"), "accountId": "acc-bob" },
            "labels": [hostile("urgent")],
            "status": { "name": "To Do", "statusCategory": { "key": "new" } },
            "issuetype": { "name": "Bug" },
            "project": { "key": "PROJ", "name": "My Project" },
        }})
    }

    fn transitions() -> Value {
        json!({ "transitions": [
            { "id": "11", "name": "Start progress",
              "to": { "name": "In Progress", "statusCategory": { "key": "indeterminate" } } },
            { "id": "31", "name": "Finish",
              "to": { "name": "Done", "statusCategory": { "key": "done" } } },
        ]})
    }

    /// The reads every change tool makes, plus the writes it may send.
    fn change_routes(users: Value) -> Vec<(&'static str, Result<Value, u16>)> {
        vec![
            ("GET /issue/PROJ-1/transitions", Ok(transitions())),
            ("POST /issue/PROJ-1/transitions", Ok(json!({}))),
            ("PUT /issue/PROJ-1/assignee", Ok(json!({}))),
            ("PUT /issue/PROJ-1", Ok(json!({}))),
            ("POST /issue/PROJ-1/comment", Ok(json!({}))),
            ("GET /issue/PROJ-1", Ok(issue())),
            (
                "GET /myself",
                Ok(json!({ "displayName": "Me", "accountId": "acc-me" })),
            ),
            ("GET /user/assignable/search", Ok(users)),
        ]
    }

    async fn family_with(
        routes: Vec<(&'static str, Result<Value, u16>)>,
    ) -> (
        Api,
        ToolFamily,
        std::sync::Arc<std::sync::Mutex<Vec<fake_jira::Sent>>>,
    ) {
        let mut api = configured().await;
        let sent = fake_jira::install(&mut api, routes);
        let family = tools::tools(&ToolDeps::for_metadata(&api.state));
        (api, family, sent)
    }

    fn user(id: &str, name: &str) -> Value {
        json!({ "accountId": id, "displayName": name })
    }

    #[tokio::test]
    async fn strips_hidden_characters_from_every_free_text_field_of_jira_search_issues() {
        let (_api, family, _) = family_with(vec![(
            "GET /search/jql",
            Ok(json!({ "issues": [issue()] })),
        )])
        .await;
        let result = run_tool(&family, "jira_search_issues", json!({ "jql": "x" }))
            .await
            .unwrap();
        let rows = &result["issues"];
        assert_eq!(
            rows[0]["summary"],
            fenced_under(&result["warning"], "ticket-text", "Fix login"),
            "{result}"
        );
        assert_eq!(rows[0]["reporter"], "Jane Doe");
        assert_eq!(rows[0]["assignee"], "Bob Smith");
        assert_eq!(rows[0]["labels"], json!(["urgent"]));
    }

    #[tokio::test]
    async fn strips_hidden_characters_from_body_comments_reporter_labels_and_linked_issues_of_jira_get_issue()
     {
        let mut detail = issue();
        detail["fields"]["description"] = adf(&hostile("Body text"));
        detail["fields"]["assignee"]["displayName"] = json!(hostile("As Signee"));
        detail["fields"]["reporter"]["displayName"] = json!(hostile("Rep Order"));
        detail["fields"]["priority"] = json!({ "name": "High" });
        detail["fields"]["issuelinks"] = json!([{
            "type": { "outward": "blocks", "inward": "is blocked by" },
            "outwardIssue": { "key": "PROJ-9", "fields": {
                "summary": hostile("Blocker sum"),
                "status": { "name": "To Do", "statusCategory": { "key": "new" } },
                "issuetype": { "name": "Task" },
            }},
        }]);
        let (_api, family, _) = family_with(vec![
            ("GET /issue/PROJ-1", Ok(detail)),
            (
                "GET /issue/PROJ-1/comment",
                Ok(json!({ "comments": [{
                    "author": { "displayName": "C" },
                    "body": adf(&hostile("hi there")),
                    "created": "",
                }]})),
            ),
            ("GET /issue/PROJ-1/transitions", Ok(transitions())),
        ])
        .await;

        let result = run_tool(&family, "jira_get_issue", json!({ "key": "PROJ-1" }))
            .await
            .unwrap();

        // Sanitized, then fenced as untrusted text.
        let fenced = |text: &str, value: &Value| {
            let value = value.as_str().unwrap();
            assert!(
                value.starts_with("<ticket-text-")
                    && value.contains(&format!(">\n{text}\n</ticket-text-")),
                "{value}"
            );
        };
        fenced("Body text", &result["description"]);
        fenced("hi there", &result["comments"][0]["body"]);
        assert_eq!(result["reporter"], "Rep Order");
        assert_eq!(result["assignee"], "As Signee");
        assert_eq!(result["labels"], json!(["urgent"]));
        fenced("Blocker sum", &result["linkedIssues"][0]["summary"]);
    }

    #[tokio::test]
    async fn transitions_by_target_status_or_by_transition_name() {
        let (_api, family, sent) = family_with(change_routes(json!([]))).await;
        for status in ["done", "Start progress"] {
            let result = run_tool(
                &family,
                "jira_transition_issue",
                json!({ "key": "PROJ-1", "status": status }),
            )
            .await
            .unwrap();
            assert!(result.get("error").is_none(), "{result}");
        }
        assert_eq!(
            fake_jira::writes(&sent),
            [
                (
                    "POST /issue/PROJ-1/transitions".to_string(),
                    json!({ "transition": { "id": "31" } })
                ),
                (
                    "POST /issue/PROJ-1/transitions".to_string(),
                    json!({ "transition": { "id": "11" } })
                ),
            ]
        );
    }

    #[tokio::test]
    async fn lists_the_available_transitions_when_none_leads_to_the_asked_for_status() {
        let (_api, family, sent) = family_with(change_routes(json!([]))).await;
        let result = run_tool(
            &family,
            "jira_transition_issue",
            json!({ "key": "PROJ-1", "status": "In Review" }),
        )
        .await
        .unwrap();
        assert!(
            result["error"].as_str().unwrap().contains("In Review"),
            "{result}"
        );
        let to: Vec<&str> = result["available"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["toStatus"].as_str().unwrap())
            .collect();
        assert_eq!(to, ["In Progress", "Done"]);
        assert!(fake_jira::writes(&sent).is_empty());
    }

    #[tokio::test]
    async fn assigns_to_the_user_to_nobody_or_to_the_one_matching_user() {
        let (_api, family, sent) =
            family_with(change_routes(json!([user("acc-ann", "Ann")]))).await;
        for assignee in ["me", "nobody", "Ann"] {
            let result = run_tool(
                &family,
                "jira_assign_issue",
                json!({ "key": "PROJ-1", "assignee": assignee }),
            )
            .await
            .unwrap();
            assert!(result.get("error").is_none(), "{assignee}: {result}");
        }
        let bodies: Vec<Value> = fake_jira::writes(&sent)
            .into_iter()
            .map(|(_, b)| b)
            .collect();
        assert_eq!(
            bodies,
            [
                json!({ "accountId": "acc-me" }),
                json!({ "accountId": null }),
                json!({ "accountId": "acc-ann" }),
            ]
        );
    }

    #[tokio::test]
    async fn returns_the_matches_rather_than_guessing_when_a_name_matches_several_people() {
        let (_api, family, sent) = family_with(change_routes(json!([
            user("a1", "Ann Lee"),
            user("a2", "Ann Park"),
        ])))
        .await;
        let result = run_tool(
            &family,
            "jira_assign_issue",
            json!({ "key": "PROJ-1", "assignee": "Ann" }),
        )
        .await
        .unwrap();
        assert!(
            result["error"].as_str().unwrap().contains("more than one"),
            "{result}"
        );
        assert_eq!(result["matches"], json!(["Ann Lee", "Ann Park"]));
        assert!(fake_jira::writes(&sent).is_empty());
    }

    #[tokio::test]
    async fn picks_the_exact_name_when_the_search_also_finds_longer_ones() {
        let (_api, family, sent) = family_with(change_routes(json!([
            user("a1", "Alex Kim"),
            user("a2", "Alex Kimball"),
        ])))
        .await;
        run_tool(
            &family,
            "jira_assign_issue",
            json!({ "key": "PROJ-1", "assignee": "alex kim" }),
        )
        .await
        .unwrap();
        assert_eq!(
            fake_jira::writes(&sent),
            [(
                "PUT /issue/PROJ-1/assignee".to_string(),
                json!({ "accountId": "a1" })
            )]
        );
    }

    #[tokio::test]
    async fn says_so_when_no_assignable_user_matches() {
        let (_api, family, sent) = family_with(change_routes(json!([]))).await;
        let result = run_tool(
            &family,
            "jira_assign_issue",
            json!({ "key": "PROJ-1", "assignee": "Zed" }),
        )
        .await
        .unwrap();
        assert_eq!(
            result,
            json!({ "error": "no assignable user matches \"Zed\"", "matches": [] })
        );
        assert!(fake_jira::writes(&sent).is_empty());
    }

    #[tokio::test]
    async fn returns_jiras_error_to_the_model_instead_of_throwing() {
        let mut routes = change_routes(json!([]));
        routes.retain(|(k, _)| *k != "POST /issue/PROJ-1/transitions");
        routes.push(("POST /issue/PROJ-1/transitions", Err(400)));
        let (_api, family, _) = family_with(routes).await;
        let result = run_tool(
            &family,
            "jira_transition_issue",
            json!({ "key": "PROJ-1", "status": "Done" }),
        )
        .await
        .unwrap();
        let error = result["error"].as_str().unwrap_or_default();
        assert!(error.contains("400"), "{result}");
    }

    #[tokio::test]
    async fn edits_only_the_given_fields_and_comments() {
        let (_api, family, sent) = family_with(change_routes(json!([]))).await;
        run_tool(
            &family,
            "jira_update_issue",
            json!({ "key": "PROJ-1", "labels": ["a", "b"] }),
        )
        .await
        .unwrap();
        let commented = run_tool(
            &family,
            "jira_comment_on_issue",
            json!({ "key": "PROJ-1", "body": "PR is up" }),
        )
        .await
        .unwrap();
        assert_eq!(commented, json!({ "commented": true, "key": "PROJ-1" }));
        let writes = fake_jira::writes(&sent);
        assert_eq!(writes.len(), 2, "{writes:?}");
        assert_eq!(writes[0].0, "PUT /issue/PROJ-1");
        assert_eq!(writes[0].1, json!({ "fields": { "labels": ["a", "b"] } }));
        assert_eq!(writes[1].0, "POST /issue/PROJ-1/comment");
        assert_eq!(
            writes[1].1["body"]["content"][0]["content"][0]["text"],
            "PR is up"
        );
    }

    #[tokio::test]
    async fn starting_work_refuses_a_harness_the_assistant_may_not_start_before_reading_the_ticket()
    {
        let (mut api, _, sent) = family_with(Vec::new()).await;
        let _root = crate::issues::offline_workspaces(&mut api);
        // Saved, but not ticked for the assistant.
        let path = api.state.settings.path();
        let mut settings: Value = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_else(|| json!({}));
        settings["agentHarnesses"] = json!([{ "id": "locked", "name": "Locked", "kind": "claude-code", "command": "claude" }]);
        std::fs::write(path, settings.to_string()).unwrap();
        let family = tools::tools(&ToolDeps::for_metadata(&api.state));

        let result = run_tool(
            &family,
            "jira_start_work_on_issue",
            json!({
                "key": "PROJ-1",
                "repoIds": [],
                "assignSelf": true,
                "transitionToInProgress": true,
                "harness": "locked",
            }),
        )
        .await
        .unwrap();

        let error = result["error"].as_str().unwrap_or_default();
        assert!(error.contains("not a harness you may start"), "{result}");
        assert!(!error.contains("list_agent_harnesses"), "{result}");
        assert!(sent.lock().unwrap().is_empty(), "the ticket was read");
        let (workspaces,): (i64,) = sqlx::query_as("SELECT count(*) FROM workspaces")
            .fetch_one(api.db())
            .await
            .unwrap();
        assert_eq!(workspaces, 0);
    }
}
