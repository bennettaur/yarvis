#![allow(unused_imports)]

use reqwest::Method;
use serde_json::{Value, json};

use crate::github::client::{IssueUpdate, RepoIssuesFilter};
use crate::github::shapes::{to_issue_detail, to_issue_summary};
use crate::github::test_support::*;
use crate::github::transport::HttpRequest;

fn as_json<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

/// Every call a fake saw, as method, path and JSON body (null when there was none).
type Call = (String, String, Value);

fn call_of(request: &HttpRequest) -> Call {
    (
        request.method.to_string(),
        path_of(request),
        body_json(request),
    )
}

mod github_issue_normalizers {
    use super::*;

    #[test]
    fn maps_a_search_rest_issue_into_a_provider_neutral_summary() {
        let summary = as_json(&to_issue_summary(
            &json!({
                "number": 42,
                "title": "Broken login",
                "html_url": "https://github.com/o/r/issues/42",
                "repository_url": "https://api.github.com/repos/o/r",
                "state": "open",
                "user": { "login": "alice" },
                "assignees": [{ "login": "bob" }, { "login": "carol" }],
                "labels": [{ "name": "bug", "color": "ff0000" }, "legacy-string-label"],
                "created_at": "2026-01-01",
                "updated_at": "2026-01-02",
                "comments": 3,
            }),
            None,
        ));
        for (key, expected) in [
            ("provider", json!("github")),
            ("sourceKey", json!("o/r")),
            ("sourceLabel", json!("o/r")),
            ("externalId", json!("42")),
            ("displayId", json!("#42")),
            ("title", json!("Broken login")),
            ("state", json!("open")),
            ("author", json!("alice")),
            ("assignees", json!(["bob", "carol"])),
            ("commentCount", json!(3)),
        ] {
            assert_eq!(summary[key], expected, "{key}");
        }
        assert_eq!(
            summary["labels"],
            json!([
                { "name": "bug", "color": "ff0000" },
                { "name": "legacy-string-label", "color": null },
            ])
        );
    }

    #[test]
    fn falls_back_to_the_callers_owner_repo_when_the_payload_has_no_repository_url() {
        let summary = as_json(&to_issue_summary(
            &json!({ "number": 7, "title": "x" }),
            Some(("acme", "web")),
        ));
        assert_eq!(summary["sourceKey"], "acme/web");
        assert_eq!(summary["externalId"], "7");
    }

    #[test]
    fn derives_owner_repo_from_an_issue_html_url_when_repository_url_is_absent() {
        let summary = as_json(&to_issue_summary(
            &json!({
                "number": 8,
                "title": "y",
                "html_url": "https://github.com/acme/api/issues/8",
            }),
            None,
        ));
        assert_eq!(summary["sourceKey"], "acme/api");
    }

    #[test]
    fn attaches_comments_to_a_full_detail() {
        let detail = as_json(&to_issue_detail(
            &json!({
                "number": 1,
                "title": "t",
                "body": "the body",
                "repository_url": "https://api.github.com/repos/o/r",
            }),
            &[
                json!({ "user": { "login": "dave" }, "body": "a comment", "created_at": "2026-01-03" }),
            ],
            None,
        ));
        assert_eq!(detail["body"], "the body");
        assert_eq!(
            detail["comments"],
            json!([{ "author": "dave", "body": "a comment", "createdAt": "2026-01-03" }])
        );
    }
}

mod github_issue_client {
    use super::*;

    /// A client that records every call and answers each with `status` and an empty object.
    fn recording(status: u16) -> (crate::github::client::GithubClient, Recorder<Call>) {
        let calls = Recorder::<Call>::default();
        let recorded = calls.clone();
        let gh = client(move |request| {
            recorded.push(call_of(&request));
            response(status, "{}")
        });
        (gh, calls)
    }

    #[tokio::test]
    async fn searches_issues_and_drops_pull_requests() {
        let gh = fake_fetch_longest(vec![(
            "/search/issues",
            json!({ "items": [
                { "number": 1, "title": "A PR", "pull_request": {}, "repository_url": "https://api.github.com/repos/o/r" },
                { "number": 2, "title": "An issue", "repository_url": "https://api.github.com/repos/o/r" },
            ] }),
        )]);
        let issues = gh.search_issues("is:issue is:open").await.unwrap();
        assert_eq!(issues.len(), 1);
        let first = as_json(&issues[0]);
        assert_eq!(first["externalId"], "2");
        assert_eq!(first["title"], "An issue");
    }

    #[tokio::test]
    async fn lists_a_repos_issues_and_drops_pull_requests() {
        let gh = fake_fetch_longest(vec![(
            "/repos/o/r/issues",
            json!([
                { "number": 3, "title": "Real issue", "repository_url": "https://api.github.com/repos/o/r" },
                { "number": 4, "title": "A PR", "pull_request": {}, "repository_url": "https://api.github.com/repos/o/r" },
            ]),
        )]);
        let issues = gh
            .list_repo_issues(
                "o",
                "r",
                &RepoIssuesFilter {
                    assignee: Some("me".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let ids: Vec<String> = issues.iter().map(|i| i.external_id.clone()).collect();
        assert_eq!(ids, vec!["3"]);
    }

    #[tokio::test]
    async fn combines_an_issue_with_its_comments_in_detail() {
        let gh = fake_fetch_longest(vec![
            (
                "/repos/o/r/issues/5/comments",
                json!([{ "user": { "login": "eve" }, "body": "hi", "created_at": "2026-01-04" }]),
            ),
            (
                "/repos/o/r/issues/5",
                json!({
                    "number": 5,
                    "title": "Detailed",
                    "body": "desc",
                    "state": "open",
                    "repository_url": "https://api.github.com/repos/o/r",
                }),
            ),
        ]);
        let detail = as_json(&gh.issue_detail("o", "r", 5).await.unwrap());
        assert_eq!(detail["externalId"], "5");
        assert_eq!(detail["title"], "Detailed");
        assert_eq!(detail["body"], "desc");
        assert_eq!(detail["comments"][0]["author"], "eve");
        assert_eq!(detail["comments"][0]["body"], "hi");
    }

    #[tokio::test]
    async fn refuses_to_treat_a_pull_request_as_an_issue() {
        let gh = fake_fetch_longest(vec![(
            "/repos/o/r/issues/6",
            json!({ "number": 6, "title": "Actually a PR", "pull_request": {} }),
        )]);
        let error = gh.issue_detail("o", "r", 6).await.unwrap_err();
        assert!(error.to_string().contains("pull request"), "{error}");
    }

    #[tokio::test]
    async fn creates_an_issue_and_returns_it_as_a_summary() {
        let calls = Recorder::<Call>::default();
        let recorded = calls.clone();
        let gh = client(move |request| {
            recorded.push(call_of(&request));
            json_response(
                201,
                &json!({
                    "number": 9,
                    "title": "New thing",
                    "html_url": "https://github.com/o/r/issues/9",
                }),
            )
        });
        let issue = gh
            .create_issue("o", "r", "New thing", Some("details"))
            .await
            .unwrap();
        assert_eq!(
            calls.all()[0],
            (
                "POST".to_string(),
                "/repos/o/r/issues".to_string(),
                json!({ "title": "New thing", "body": "details" })
            )
        );
        let issue = as_json(&issue);
        assert_eq!(issue["externalId"], "9");
        assert_eq!(issue["title"], "New thing");
        assert_eq!(issue["sourceKey"], "o/r");
    }

    #[tokio::test]
    async fn patches_only_the_fields_it_is_given_when_updating_an_issue() {
        let (gh, calls) = recording(200);
        gh.update_issue(
            "o",
            "r",
            5,
            &IssueUpdate {
                state: Some("closed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            calls.all()[0],
            (
                "PATCH".to_string(),
                "/repos/o/r/issues/5".to_string(),
                json!({ "state": "closed" })
            )
        );
    }

    #[tokio::test]
    async fn replaces_the_whole_label_and_assignee_set_on_an_update() {
        let (gh, calls) = recording(200);
        gh.update_issue(
            "o",
            "r",
            5,
            &IssueUpdate {
                labels: Some(vec!["bug".into()]),
                assignees: Some(vec![]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            calls.all()[0],
            (
                "PATCH".to_string(),
                "/repos/o/r/issues/5".to_string(),
                json!({ "labels": ["bug"], "assignees": [] })
            )
        );
    }

    #[tokio::test]
    async fn posts_an_issue_comment() {
        let (gh, calls) = recording(201);
        gh.add_issue_comment("o", "r", 5, "looking into it")
            .await
            .unwrap();
        assert_eq!(
            calls.all()[0],
            (
                "POST".to_string(),
                "/repos/o/r/issues/5/comments".to_string(),
                json!({ "body": "looking into it" })
            )
        );
    }

    #[tokio::test]
    async fn throws_when_a_comment_is_rejected() {
        let gh = client(|_| response(403, "forbidden"));
        let error = gh.add_issue_comment("o", "r", 5, "hi").await.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("github POST /repos/o/r/issues/5/comments -> 403"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn reads_a_repos_label_and_assignee_sets_for_the_issue_editors() {
        let gh = fake_fetch_longest(vec![
            (
                "/repos/o/r/labels",
                json!([{ "name": "bug", "color": "d73a4a" }, { "name": "chore" }]),
            ),
            (
                "/repos/o/r/assignees",
                json!([{ "login": "alice" }, { "login": "bob" }, {}]),
            ),
        ]);
        let meta = as_json(&gh.repo_issue_meta("o", "r").await.unwrap());
        assert_eq!(
            meta,
            json!({
                "labels": [
                    { "name": "bug", "color": "d73a4a" },
                    { "name": "chore", "color": null },
                ],
                // The entry with no login is dropped rather than becoming a blank row.
                "assignees": ["alice", "bob"],
                "truncated": { "labels": false, "assignees": false },
            })
        );
    }

    #[tokio::test]
    async fn reports_truncation_when_a_set_fills_its_page() {
        let labels: Vec<Value> = (0..100)
            .map(|i| json!({ "name": format!("l{i}") }))
            .collect();
        let gh = fake_fetch_longest(vec![
            ("/repos/o/r/labels", json!(labels)),
            ("/repos/o/r/assignees", json!([{ "login": "alice" }])),
        ]);
        let meta = as_json(&gh.repo_issue_meta("o", "r").await.unwrap());
        // Only labels filled a page; the short assignee list is complete.
        assert_eq!(
            meta["truncated"],
            json!({ "labels": true, "assignees": false })
        );
    }

    #[tokio::test]
    async fn throws_when_an_issue_update_is_rejected() {
        let gh = client(|_| response(403, "forbidden"));
        let error = gh
            .update_issue(
                "o",
                "r",
                5,
                &IssueUpdate {
                    title: Some("x".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("github PATCH /repos/o/r/issues/5 -> 403"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn creates_a_missing_label_before_applying_it() {
        let calls = Recorder::<(String, String)>::default();
        let recorded = calls.clone();
        let gh = client(move |request| {
            let method = request.method.to_string();
            let path = path_of(&request);
            recorded.push((method.clone(), path.clone()));
            // The label does not exist yet: the existence probe 404s.
            if method == "GET" && path == "/repos/o/r/labels/in%20progress" {
                return response(404, "not found");
            }
            response(200, "{}")
        });
        gh.ensure_label("o", "r", "in progress", None)
            .await
            .unwrap();
        let seen = calls.all();
        assert!(seen.contains(&("GET".into(), "/repos/o/r/labels/in%20progress".into())));
        assert!(seen.contains(&("POST".into(), "/repos/o/r/labels".into())));
    }

    #[tokio::test]
    async fn does_not_recreate_a_label_that_already_exists() {
        let calls = Recorder::<String>::default();
        let recorded = calls.clone();
        let gh = client(move |request| {
            recorded.push(format!("{} {}", request.method, path_of(&request)));
            response(200, "{}")
        });
        gh.ensure_label("o", "r", "bug", None).await.unwrap();
        assert_eq!(calls.all(), vec!["GET /repos/o/r/labels/bug"]);
    }

    #[tokio::test]
    async fn swallows_a_422_from_a_concurrent_label_create() {
        // Probe 404s (missing), then the create races another and 422s.
        let gh = client(|request| {
            response(
                if request.method == Method::GET {
                    404
                } else {
                    422
                },
                "{}",
            )
        });
        gh.ensure_label("o", "r", "bug", None).await.unwrap();
    }

    #[tokio::test]
    async fn throws_when_the_label_existence_probe_fails_with_a_non_404() {
        let gh = client(|_| response(500, "boom"));
        let error = gh.ensure_label("o", "r", "bug", None).await.unwrap_err();
        assert!(
            error.to_string().contains("github get label -> 500"),
            "{error}"
        );
    }
}

/// Route handlers and `tokio::spawn` need the future to be Send, so this fails
/// to compile if a non-Send value (a URL serializer, say) is held across an await.
#[test]
fn list_repo_issues_can_run_on_another_thread() {
    fn assert_send<T: Send>(_: T) {}
    let client = crate::github::client::create_github_client(
        &crate::github::endpoints::GithubConfig::default(),
        "t",
    );
    let filter = RepoIssuesFilter::default();
    assert_send(client.list_repo_issues("o", "r", &filter));
}
