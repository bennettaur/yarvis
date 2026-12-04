#![allow(unused_imports)]

use serde_json::{Value, json};

use crate::github::client::{BranchRef, GithubClient, PolledPr, PrNumberRef, create_github_client};
use crate::github::errors::{ClientError, FailureReason, GithubError};
use crate::github::test_support::*;
use crate::github::transport::HttpRequest;

/// A GitHub whose GraphQL endpoint answers through `graphql`, recording each
/// request body; REST is never expected, and its paths are recorded.
fn fake_github(
    graphql: impl Fn(Value) -> Value + Send + Sync + 'static,
) -> (GithubClient, Recorder<Value>, Recorder<String>) {
    let requests = Recorder::<Value>::default();
    let rest = Recorder::<String>::default();
    let (recorded_requests, recorded_rest) = (requests.clone(), rest.clone());
    let gh = client_as("poll-batch-token", move |request| {
        let path = pathname(&request);
        if path != "/graphql" {
            recorded_rest.push(path);
            return response(404, "not found");
        }
        let body = body_json(&request);
        recorded_requests.push(body.clone());
        ok_json(&graphql(body))
    });
    (gh, requests, rest)
}

/// A PR as the poll query returns it: open, mergeable, one passing and one running check.
fn polled_pr(number: i64, extra: Value) -> Value {
    let mut pr = json!({
        "number": number,
        "url": format!("https://github.com/o/r/pull/{number}"),
        "isDraft": false,
        "state": "OPEN",
        "merged": false,
        "mergeable": "MERGEABLE",
        "mergeStateStatus": "CLEAN",
        "headRefOid": format!("sha{number}"),
        "headRefName": "main",
        "closedAt": null,
        "headRepositoryOwner": { "login": "o" },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": { "nodes": [
            { "__typename": "CheckRun", "status": "COMPLETED", "conclusion": "SUCCESS" },
            { "__typename": "StatusContext", "state": "PENDING" },
        ] } } } }] },
        "reviews": { "nodes": [
            { "state": "APPROVED", "authorAssociation": "MEMBER", "author": { "login": "rev" } },
        ] },
    });
    if let Value::Object(extra) = extra {
        pr.as_object_mut().unwrap().extend(extra);
    }
    pr
}

fn branch(owner: &str, repo: &str, branch: &str) -> BranchRef {
    BranchRef {
        owner: owner.into(),
        repo: repo.into(),
        branch: branch.into(),
    }
}

fn number_ref(number: i64) -> PrNumberRef {
    PrNumberRef {
        owner: "o".into(),
        repo: "r".into(),
        number,
    }
}

fn as_json<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

/// The PR numbers of a branch's answer.
fn numbers(result: &Result<Vec<PolledPr>, GithubError>) -> Vec<i64> {
    result
        .as_ref()
        .unwrap()
        .iter()
        .map(|pr| pr.number)
        .collect()
}

mod branch_pr_statuses {
    use super::*;

    #[tokio::test]
    async fn reads_every_branchs_pr_status_and_verdict_in_one_request() {
        let (gh, requests, rest) = fake_github(|_| {
            json!({ "data": {
                "p0": { "pullRequests": { "nodes": [polled_pr(7, json!({}))] } },
                "p1": { "pullRequests": { "nodes": [] } },
            } })
        });

        let results = gh
            .branch_pr_statuses(&[branch("o", "r", "a"), branch("o", "r", "b")])
            .await
            .unwrap();

        assert_eq!(requests.len(), 1);
        assert!(rest.all().is_empty());
        assert_eq!(
            as_json(results[0].as_ref().unwrap()),
            json!([{
                "number": 7,
                "url": "https://github.com/o/r/pull/7",
                "draft": false,
                "headBranch": "main",
                "closedAt": null,
                "status": {
                    "state": "open",
                    "merged": false,
                    "mergeable": true,
                    "mergeableState": "clean",
                    "headSha": "sha7",
                    "checks": { "total": 2, "success": 1, "failure": 0, "pending": 1 },
                },
                "reviewDecision": "approved",
            }])
        );
        assert_eq!(as_json(results[1].as_ref().unwrap()), json!([]));
    }

    #[tokio::test]
    async fn passes_over_a_forks_pr_on_a_branch_of_the_same_name() {
        let (gh, _, _) = fake_github(|_| {
            json!({ "data": { "p0": { "pullRequests": { "nodes": [
                polled_pr(9, json!({ "headRepositoryOwner": { "login": "forker" } })),
                polled_pr(7, json!({})),
            ] } } } })
        });

        let results = gh
            .branch_pr_statuses(&[branch("O", "r", "main")])
            .await
            .unwrap();

        assert_eq!(numbers(&results[0]), vec![7]);
    }

    #[tokio::test]
    async fn returns_every_pr_on_a_branch_newest_first() {
        let (gh, _, _) = fake_github(|_| {
            json!({ "data": { "p0": { "pullRequests": { "nodes": [
                polled_pr(9, json!({})),
                polled_pr(7, json!({})),
            ] } } } })
        });

        let results = gh
            .branch_pr_statuses(&[branch("o", "r", "main")])
            .await
            .unwrap();

        assert_eq!(numbers(&results[0]), vec![9, 7]);
    }

    #[tokio::test]
    async fn finds_no_pr_on_a_branch_that_only_forks_have_opened() {
        let (gh, _, _) = fake_github(|_| {
            json!({ "data": { "p0": { "pullRequests": { "nodes": [
                polled_pr(9, json!({ "headRepositoryOwner": { "login": "forker" } })),
            ] } } } })
        });

        let results = gh
            .branch_pr_statuses(&[branch("o", "r", "main")])
            .await
            .unwrap();

        assert_eq!(as_json(results[0].as_ref().unwrap()), json!([]));
    }

    #[tokio::test]
    async fn sends_refs_only_as_variables_never_in_the_query_text() {
        let (gh, requests, _) =
            fake_github(|_| json!({ "data": { "p0": { "pullRequests": { "nodes": [] } } } }));
        let injected = "x\"){ viewer { login } } #";

        gh.branch_pr_statuses(&[branch("o", "r", injected)])
            .await
            .unwrap();

        let sent = &requests.all()[0];
        assert!(!sent["query"].as_str().unwrap().contains(injected));
        assert_eq!(sent["variables"]["b0"], injected);
    }

    #[tokio::test]
    async fn leaves_the_verdict_unknown_on_a_draft_which_isnt_waiting_on_review() {
        let (gh, _, _) = fake_github(|_| {
            json!({ "data": { "p0": { "pullRequests": { "nodes": [
                polled_pr(7, json!({ "isDraft": true })),
            ] } } } })
        });

        let results = gh
            .branch_pr_statuses(&[branch("o", "r", "a")])
            .await
            .unwrap();

        assert_eq!(results[0].as_ref().unwrap()[0].review_decision, None);
    }
}

mod a_forks_head_branch {
    use super::*;

    #[tokio::test]
    async fn is_stored_as_owner_branch_which_no_branch_of_the_repos_own_can_match() {
        let (gh, _, _) = fake_github(|_| {
            json!({ "data": {
                "p0": { "pullRequest": polled_pr(7, json!({
                    "isCrossRepository": true,
                    "headRefName": "main",
                    "headRepositoryOwner": { "login": "forker" },
                })) },
                "p1": { "pullRequest": polled_pr(8, json!({})) },
            } })
        });

        let results = gh
            .pr_statuses_by_number(&[number_ref(7), number_ref(8)])
            .await
            .unwrap();

        let heads: Vec<&str> = results
            .iter()
            .map(|r| r.as_ref().unwrap().head_branch.as_str())
            .collect();
        assert_eq!(heads, vec!["forker:main", "main"]);
    }
}

mod pr_statuses_by_number {
    use super::*;

    #[tokio::test]
    async fn fails_only_the_pr_whose_repo_github_couldnt_resolve() {
        let (gh, _, _) = fake_github(|_| {
            json!({
                "data": { "p0": { "pullRequest": polled_pr(7, json!({})) }, "p1": null },
                "errors": [{
                    "type": "NOT_FOUND",
                    "path": ["p1"],
                    "message": "Could not resolve to a Repository",
                }],
            })
        });

        let results = gh
            .pr_statuses_by_number(&[
                number_ref(7),
                PrNumberRef {
                    owner: "o".into(),
                    repo: "gone".into(),
                    number: 3,
                },
            ])
            .await
            .unwrap();

        assert!(results[0].is_ok());
        assert_eq!(
            results[1].as_ref().unwrap_err().reason,
            FailureReason::NotFound
        );
    }

    #[tokio::test]
    async fn keeps_a_pr_whose_check_runs_the_token_may_not_read() {
        let (gh, _, _) = fake_github(|_| {
            json!({
                "data": { "p0": { "pullRequest": polled_pr(7, json!({})) } },
                "errors": [{
                    "type": "FORBIDDEN",
                    "path": ["p0", "pullRequest", "commits", "nodes", 0, "commit", "statusCheckRollup"],
                    "message": "Resource not accessible by integration",
                }],
            })
        });

        let results = gh.pr_statuses_by_number(&[number_ref(7)]).await.unwrap();

        assert!(results[0].is_ok());
    }

    #[tokio::test]
    async fn throws_a_spent_rate_limit_without_falling_back_to_rest() {
        let (gh, _, rest) = fake_github(|_| {
            json!({
                "data": null,
                "errors": [{ "type": "RATE_LIMITED", "message": "API rate limit exceeded" }],
            })
        });

        let error = gh
            .pr_statuses_by_number(&[number_ref(7)])
            .await
            .unwrap_err();

        assert_eq!(error.reason(), Some(FailureReason::RateLimited));
        assert!(rest.all().is_empty());
    }

    #[tokio::test]
    async fn matches_each_answer_to_its_ref_by_alias_past_the_first() {
        let (gh, _, _) = fake_github(|_| {
            json!({ "data": {
                "p0": { "pullRequest": polled_pr(1, json!({})) },
                "p1": { "pullRequest": null },
                "p2": { "pullRequest": polled_pr(3, json!({})) },
            } })
        });

        let results = gh
            .pr_statuses_by_number(&[number_ref(1), number_ref(2), number_ref(3)])
            .await
            .unwrap();

        let numbers: Vec<Option<i64>> = results
            .iter()
            .map(|r| r.as_ref().ok().map(|pr| pr.number))
            .collect();
        assert_eq!(numbers, vec![Some(1), None, Some(3)]);
        // A PR gone from a repo that still resolves is not found, not a crash.
        assert_eq!(
            results[1].as_ref().unwrap_err().reason,
            FailureReason::NotFound
        );
    }

    #[tokio::test]
    async fn refuses_more_refs_than_one_request_takes_rather_than_sending_a_query_github_may_reject()
     {
        let (gh, requests, _) = fake_github(|_| json!({ "data": {} }));
        let refs: Vec<PrNumberRef> = (1..=26).map(number_ref).collect();

        let error = gh.pr_statuses_by_number(&refs).await.unwrap_err();

        // The sidecar threw a RangeError; this is the client's input-refused error.
        assert!(matches!(error, ClientError::InvalidInput(_)));
        assert!(requests.all().is_empty());
    }
}
