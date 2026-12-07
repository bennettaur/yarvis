#![allow(unused_imports)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::github::client::{GithubClient, RepoIssuesFilter, create_github_client};
use crate::github::endpoints::{GithubEndpoints, system_clock};
use crate::github::errors::{ClientError, FailureReason};
use crate::github::test_support::*;
use crate::github::transport::{HttpRequest, HttpResponse, TransportError};

/// A GitHub whose GraphQL endpoint answers through `graphql` and whose REST
/// paths answer from `rest` by longest prefix. Records every request as
/// "GRAPHQL" or the REST path.
fn fake_github_with(
    graphql: impl Fn(Value) -> Result<HttpResponse, TransportError> + Send + Sync + 'static,
    rest: Vec<(&'static str, Value)>,
) -> (GithubClient, Recorder<String>) {
    let requests = Recorder::<String>::default();
    let recorded = requests.clone();
    let gh = fallible_client(move |request| {
        let path = pathname(&request);
        if path == "/graphql" {
            recorded.push("GRAPHQL".to_string());
            return graphql(body_json(&request));
        }
        recorded.push(path.clone());
        Ok(
            match rest
                .iter()
                .filter(|(k, _)| path.starts_with(k))
                .max_by_key(|(k, _)| k.len())
            {
                Some((_, body)) => ok_json(body),
                None => response(404, "not found"),
            },
        )
    });
    (gh, requests)
}

fn fake_github(
    graphql: impl Fn(Value) -> HttpResponse + Send + Sync + 'static,
    rest: Vec<(&'static str, Value)>,
) -> (GithubClient, Recorder<String>) {
    fake_github_with(move |body| Ok(graphql(body)), rest)
}

fn data(value: Value) -> HttpResponse {
    ok_json(&json!({ "data": value }))
}

fn graphql_errors(errors: Value) -> HttpResponse {
    ok_json(&json!({ "data": null, "errors": errors }))
}

fn rest_pr() -> Value {
    json!({
        "state": "open",
        "merged": false,
        "mergeable": true,
        "mergeable_state": "clean",
        "head": { "sha": "abc" },
    })
}

fn rest_checks() -> Value {
    json!({ "check_runs": [{ "status": "completed", "conclusion": "success" }] })
}

fn pr_rest_routes() -> Vec<(&'static str, Value)> {
    vec![
        ("/repos/o/r/pulls/1", rest_pr()),
        ("/repos/o/r/commits/abc/check-runs", rest_checks()),
    ]
}

fn as_json<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

fn numbers_and_closed_at(prs: &[crate::types::pr::PrSummary]) -> Value {
    json!(
        prs.iter()
            .map(|p| {
                let v = as_json(p);
                json!([v["number"], v["closedAt"]])
            })
            .collect::<Vec<_>>()
    )
}

mod reads_through_graphql {
    use super::*;

    #[tokio::test]
    async fn reads_a_prs_status_in_one_request_counting_check_runs_and_commit_statuses() {
        let (gh, requests) = fake_github(
            |_| {
                data(json!({
                    "repository": { "pullRequest": {
                        "state": "OPEN",
                        "merged": false,
                        "mergeable": "CONFLICTING",
                        "mergeStateStatus": "DIRTY",
                        "headRefOid": "def",
                        "commits": { "nodes": [{ "commit": { "statusCheckRollup": {
                            "contexts": { "nodes": [
                                { "__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS" },
                                { "__typename": "CheckRun", "status": "IN_PROGRESS", "conclusion": null },
                                { "__typename": "StatusContext", "state": "FAILURE" },
                                { "__typename": "StatusContext", "state": "EXPECTED" },
                            ] },
                        } } }] },
                    } },
                }))
            },
            vec![],
        );
        assert_eq!(
            as_json(&gh.pr_status("o", "r", 1).await.unwrap()),
            json!({
                "state": "open",
                "merged": false,
                "mergeable": false,
                "mergeableState": "dirty",
                "headSha": "def",
                "checks": { "total": 4, "success": 1, "failure": 1, "pending": 2 },
            })
        );
        assert_eq!(requests.all(), vec!["GRAPHQL"]);
    }

    #[tokio::test]
    async fn finds_a_branchs_pr_ignoring_a_forks_branch_of_the_same_name() {
        let pr = |number: i64, head_owner: &str| {
            json!({
                "number": number,
                "title": format!("PR {number}"),
                "url": format!("https://github.com/o/r/pull/{number}"),
                "isDraft": false,
                "state": "MERGED",
                "createdAt": "2026-10-01",
                "updatedAt": "2026-10-02",
                "author": { "login": "me" },
                "repository": { "name": "r", "owner": { "login": "o" } },
                "headRepositoryOwner": { "login": head_owner },
            })
        };
        let (gh, _) = fake_github(
            move |_| {
                data(json!({ "repository": { "pullRequests": {
                    "nodes": [pr(9, "a-fork"), pr(7, "O")],
                } } }))
            },
            vec![],
        );
        let found = as_json(&gh.find_pr_by_branch("o", "r", "feature").await.unwrap());
        assert_eq!(found["number"], 7);
        assert_eq!(found["owner"], "o");
        assert_eq!(found["repo"], "r");
        assert_eq!(found["state"], "closed");
    }

    #[tokio::test]
    async fn lists_every_pr_on_a_branch_but_a_forks_and_when_each_closed() {
        let pr = |number: i64, head_owner: &str, closed_at: Option<&str>| {
            json!({
                "number": number,
                "title": format!("PR {number}"),
                "url": format!("https://github.com/o/r/pull/{number}"),
                "isDraft": false,
                "state": if closed_at.is_some() { "MERGED" } else { "OPEN" },
                "createdAt": "2026-10-01",
                "updatedAt": "2026-10-02",
                "closedAt": closed_at,
                "author": { "login": "me" },
                "repository": { "name": "r", "owner": { "login": "o" } },
                "headRepositoryOwner": { "login": head_owner },
            })
        };
        let (gh, _) = fake_github(
            move |_| {
                data(json!({ "repository": { "pullRequests": { "nodes": [
                    pr(9, "a-fork", None),
                    pr(8, "o", None),
                    pr(7, "O", Some("2026-10-03")),
                ] } } }))
            },
            vec![],
        );
        let prs = gh.find_prs_by_branch("o", "r", "feature").await.unwrap();
        assert_eq!(
            numbers_and_closed_at(&prs),
            json!([[8, null], [7, "2026-10-03"]])
        );
    }

    #[tokio::test]
    async fn keeps_when_a_branchs_prs_closed_when_it_falls_back_to_rest() {
        let rest_pr = |number: i64, closed_at: Option<&str>| {
            json!({
                "number": number,
                "title": format!("PR {number}"),
                "html_url": format!("https://github.com/o/r/pull/{number}"),
                "user": { "login": "me" },
                "draft": false,
                "state": if closed_at.is_some() { "closed" } else { "open" },
                "created_at": "2026-10-01",
                "updated_at": "2026-10-02",
                "closed_at": closed_at,
            })
        };
        let (gh, requests) = fake_github(
            |_| graphql_errors(json!([{ "message": "Something went wrong" }])),
            vec![(
                "/repos/o/r/pulls",
                json!([rest_pr(8, None), rest_pr(7, Some("2026-10-03"))]),
            )],
        );
        let prs = gh.find_prs_by_branch("o", "r", "feature").await.unwrap();
        assert_eq!(
            numbers_and_closed_at(&prs),
            json!([[8, null], [7, "2026-10-03"]])
        );
        assert!(requests.all().contains(&"/repos/o/r/pulls".to_string()));
    }

    #[tokio::test]
    async fn keeps_only_issues_with_every_requested_label() {
        let issue = |number: i64, labels: &[&str]| {
            json!({
                "number": number,
                "title": format!("Issue {number}"),
                "url": format!("https://github.com/o/r/issues/{number}"),
                "state": "OPEN",
                "createdAt": "2026-10-01",
                "updatedAt": "2026-10-02",
                "author": { "login": "me" },
                "assignees": { "nodes": [{ "login": "you" }] },
                "labels": { "nodes": labels.iter().map(|name| json!({ "name": name, "color": "ffffff" })).collect::<Vec<_>>() },
                "comments": { "totalCount": 3 },
            })
        };
        let (gh, _) = fake_github(
            move |_| {
                data(json!({ "repository": { "issues": { "nodes": [
                    issue(1, &["bug", "p1"]),
                    issue(2, &["bug"]),
                ] } } }))
            },
            vec![],
        );
        let issues = gh
            .list_repo_issues(
                "o",
                "r",
                &RepoIssuesFilter {
                    labels: Some(vec!["bug".into(), "p1".into()]),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(issues.len(), 1);
        let first = as_json(&issues[0]);
        assert_eq!(first["externalId"], "1");
        assert_eq!(first["sourceKey"], "o/r");
        assert_eq!(first["state"], "open");
        assert_eq!(first["assignees"], json!(["you"]));
        assert_eq!(first["commentCount"], 3);
    }

    #[tokio::test]
    async fn refuses_a_pull_request_asked_for_as_an_issue() {
        let (gh, _) = fake_github(
            |_| {
                data(
                    json!({ "repository": { "issueOrPullRequest": { "__typename": "PullRequest" } } }),
                )
            },
            vec![],
        );
        let error = gh.issue_detail("o", "r", 6).await.unwrap_err();
        assert!(error.to_string().contains("pull request"), "{error}");
    }

    #[tokio::test]
    async fn marks_the_label_list_truncated_when_github_has_another_page() {
        let (gh, _) = fake_github(
            |_| {
                data(json!({ "repository": {
                    "labels": { "nodes": [{ "name": "bug", "color": "f00" }], "pageInfo": { "hasNextPage": true } },
                    "assignableUsers": { "nodes": [{ "login": "you" }], "pageInfo": { "hasNextPage": false } },
                } }))
            },
            vec![],
        );
        assert_eq!(
            as_json(&gh.repo_issue_meta("o", "r").await.unwrap()),
            json!({
                "labels": [{ "name": "bug", "color": "f00" }],
                "assignees": ["you"],
                "truncated": { "labels": true, "assignees": false },
            })
        );
    }

    #[tokio::test]
    async fn asks_for_the_signed_in_login_once_per_token() {
        let (gh, requests) = fake_github(|_| data(json!({ "viewer": { "login": "me" } })), vec![]);
        assert_eq!(
            as_json(&gh.viewer().await.unwrap()),
            json!({ "login": "me" })
        );
        assert_eq!(
            as_json(&gh.viewer().await.unwrap()),
            json!({ "login": "me" })
        );
        assert_eq!(requests.all(), vec!["GRAPHQL"]);
    }
}

mod falls_back_to_rest {
    use super::*;

    const FALLBACK_REQUESTS: [&str; 4] = [
        "GRAPHQL",
        "/repos/o/r/pulls/1",
        "/repos/o/r/commits/abc/check-runs",
        "/repos/o/r/commits/abc/status",
    ];

    #[tokio::test]
    async fn when_graphqls_rate_limit_is_spent() {
        let (gh, requests) = fake_github(
            |_| {
                graphql_errors(
                    json!([{ "type": "RATE_LIMITED", "message": "API rate limit exceeded" }]),
                )
            },
            pr_rest_routes(),
        );
        let status = as_json(&gh.pr_status("o", "r", 1).await.unwrap());
        assert_eq!(status["mergeable"], true);
        assert_eq!(status["mergeableState"], "clean");
        assert_eq!(status["headSha"], "abc");
        assert_eq!(requests.all(), FALLBACK_REQUESTS);
    }

    #[tokio::test]
    async fn when_githubs_graphql_api_is_failing() {
        let (gh, _) = fake_github(|_| response(502, "oops"), pr_rest_routes());
        assert_eq!(
            as_json(&gh.pr_status("o", "r", 1).await.unwrap())["mergeable"],
            true
        );
    }

    #[tokio::test]
    async fn straight_away_once_a_reply_shows_graphqls_budget_is_spent() {
        let reset = (chrono::Utc::now().timestamp() + 600).to_string();
        let (gh, requests) = fake_github(
            move |_| {
                with_headers(
                    data(json!({ "viewer": { "login": "me" } })),
                    &[
                        ("X-RateLimit-Remaining", "0"),
                        ("X-RateLimit-Reset", &reset),
                    ],
                )
            },
            pr_rest_routes(),
        );
        gh.viewer().await.unwrap();
        gh.pr_status("o", "r", 1).await.unwrap();
        assert_eq!(requests.all(), FALLBACK_REQUESTS);
    }

    #[tokio::test]
    async fn but_not_when_github_refuses_the_token_access() {
        let (gh, requests) = fake_github(
            |_| {
                graphql_errors(json!([{
                    "type": "FORBIDDEN",
                    "message": "Resource protected by organization SAML enforcement.",
                }]))
            },
            pr_rest_routes(),
        );
        let error = gh.pr_status("o", "r", 1).await.unwrap_err();
        assert!(matches!(error, ClientError::Github(_)));
        assert_eq!(error.reason(), Some(FailureReason::SsoRequired));
        assert_eq!(requests.all(), vec!["GRAPHQL"]);
    }

    #[tokio::test]
    async fn but_not_when_the_pr_doesnt_exist() {
        let (gh, requests) = fake_github(
            |_| data(json!({ "repository": { "pullRequest": null } })),
            pr_rest_routes(),
        );
        let error = gh.pr_status("o", "r", 1).await.unwrap_err();
        assert_eq!(error.reason(), Some(FailureReason::NotFound));
        assert_eq!(requests.all(), vec!["GRAPHQL"]);
    }
}

mod graphql_reads_match_rest {
    use super::*;

    #[tokio::test]
    async fn doesnt_narrow_an_unfiltered_issue_list_to_unassigned_issues() {
        let sent = Arc::new(Mutex::new(Value::Null));
        let recorded = sent.clone();
        let (gh, _) = fake_github(
            move |body| {
                *recorded.lock().unwrap() = body["variables"].clone();
                data(json!({ "repository": { "issues": { "nodes": [] } } }))
            },
            vec![],
        );
        gh.list_repo_issues("o", "r", &RepoIssuesFilter::default())
            .await
            .unwrap();
        assert_eq!(sent.lock().unwrap()["filterBy"], json!({}));
        gh.list_repo_issues(
            "o",
            "r",
            &RepoIssuesFilter {
                assignee: Some("me".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            sent.lock().unwrap()["filterBy"],
            json!({ "assignee": "me" })
        );
    }

    #[tokio::test]
    async fn still_reads_a_prs_status_when_a_fine_grained_token_cant_see_its_checks() {
        let (gh, requests) = fake_github(
            |_| {
                ok_json(&json!({
                    "data": { "repository": { "pullRequest": {
                        "state": "OPEN",
                        "merged": false,
                        "mergeable": "MERGEABLE",
                        "mergeStateStatus": "CLEAN",
                        "commits": { "nodes": [{ "commit": { "statusCheckRollup": null } }] },
                    } } },
                    "errors": [{
                        "type": "FORBIDDEN",
                        "path": ["repository", "pullRequest", "commits", "nodes", 0, "commit", "statusCheckRollup"],
                    }],
                }))
            },
            vec![],
        );
        let status = as_json(&gh.pr_status("o", "r", 1).await.unwrap());
        assert_eq!(status["mergeable"], true);
        assert_eq!(status["mergeableState"], "clean");
        assert_eq!(status["checks"]["total"], 0);
        assert_eq!(requests.all(), vec!["GRAPHQL"]);
    }

    #[tokio::test]
    async fn collapses_reviews_to_the_latest_verdict_from_someone_who_could_merge() {
        let review = |login: &str, state: &str, association: &str| json!({ "state": state, "authorAssociation": association, "author": { "login": login } });
        let (gh, _) = fake_github(
            move |_| {
                data(
                    json!({ "repository": { "pullRequest": { "reviews": { "nodes": [
                    review("a", "APPROVED", "MEMBER"),
                    review("a", "DISMISSED", "MEMBER"),
                    review("drive-by", "APPROVED", "NONE"),
                    review("b", "COMMENTED", "MEMBER"),
                ] } } } }),
                )
            },
            vec![],
        );
        assert_eq!(
            as_json(&gh.pr_review_decision("o", "r", 1).await.unwrap()),
            json!("review_required")
        );
    }

    #[tokio::test]
    async fn reads_an_issue_with_its_comments() {
        let (gh, _) = fake_github(
            |_| {
                data(json!({ "repository": { "issueOrPullRequest": {
                    "__typename": "Issue",
                    "number": 5,
                    "title": "Detailed",
                    "url": "https://github.com/o/r/issues/5",
                    "state": "OPEN",
                    "createdAt": "2026-10-01",
                    "updatedAt": "2026-10-02",
                    "author": { "login": "me" },
                    "assignees": { "nodes": [] },
                    "labels": { "nodes": [] },
                    "comments": { "totalCount": 1 },
                    "body": "desc",
                    "thread": { "nodes": [{ "body": "hi", "createdAt": "2026-10-03", "author": { "login": "eve" } }] },
                } } }))
            },
            vec![],
        );
        let detail = as_json(&gh.issue_detail("o", "r", 5).await.unwrap());
        assert_eq!(detail["externalId"], "5");
        assert_eq!(detail["title"], "Detailed");
        assert_eq!(detail["body"], "desc");
        assert_eq!(
            detail["comments"],
            json!([{ "author": "eve", "body": "hi", "createdAt": "2026-10-03" }])
        );
    }

    #[tokio::test]
    async fn shares_one_request_between_concurrent_login_lookups_and_retries_after_a_failure() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let (gh, _) = fake_github(
            move |_| {
                if counted.fetch_add(1, Ordering::SeqCst) == 0 {
                    graphql_errors(json!([{ "type": "FORBIDDEN", "message": "no" }]))
                } else {
                    data(json!({ "viewer": { "login": "me" } }))
                }
            },
            vec![],
        );
        assert!(gh.viewer().await.is_err());
        let (a, b) = tokio::join!(gh.viewer(), gh.viewer());
        assert_eq!(
            [as_json(&a.unwrap()), as_json(&b.unwrap())],
            [json!({ "login": "me" }), json!({ "login": "me" })]
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}

mod falls_back_to_rest_when_graphql_cant_answer {
    use super::*;

    async fn falls_back(
        graphql: impl Fn(Value) -> Result<HttpResponse, TransportError> + Send + Sync + 'static,
    ) {
        let (gh, _) = fake_github_with(graphql, pr_rest_routes());
        assert_eq!(
            as_json(&gh.pr_status("o", "r", 1).await.unwrap())["mergeable"],
            true
        );
    }

    #[tokio::test]
    async fn when_the_network_fails() {
        falls_back(|_| {
            Err(TransportError {
                message: "fetch failed".into(),
                timed_out: false,
            })
        })
        .await;
    }

    #[tokio::test]
    async fn when_theres_no_graphql_endpoint() {
        falls_back(|_| Ok(response(404, "not found"))).await;
    }

    #[tokio::test]
    async fn when_the_reply_is_empty() {
        falls_back(|_| Ok(response(200, "{}"))).await;
    }

    #[tokio::test]
    async fn when_the_reply_is_an_html_page() {
        falls_back(|_| Ok(response(200, "<html>Unicorn</html>"))).await;
    }

    #[tokio::test]
    async fn but_not_when_github_rejects_the_token() {
        let (gh, requests) = fake_github(
            |_| response(401, json!({ "message": "Bad credentials" }).to_string()),
            pr_rest_routes(),
        );
        let error = gh.pr_status("o", "r", 1).await.unwrap_err();
        assert_eq!(error.reason(), Some(FailureReason::Unauthorized));
        assert_eq!(requests.all(), vec!["GRAPHQL"]);
    }
}
