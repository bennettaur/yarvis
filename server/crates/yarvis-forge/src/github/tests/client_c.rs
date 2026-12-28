//! Stacked pull requests, restack detection, review contributions, endpoints
//! and review threads.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::github::client::{
    BaseBranchFacts, BranchRef, ChecksRollup, CommentPlacement, CommentReview, GithubClient,
    Mergeability, ReviewEvent, ReviewLineComment, SubmittedReview, create_github_client,
};
use crate::github::endpoints::{GithubEndpoints, system_clock};
use crate::github::errors::{ClientError, FailureReason};
use crate::github::shapes::{summarize_check_items, to_review_thread, to_stack_entry};
use crate::github::test_support::*;
use crate::github::transport::{HttpRequest, HttpResponse};
use crate::types::pr::{
    CheckItem, ChecksSummary, DiffSide, MergeMethod, NewComment, PrRef, ReviewDecision,
};

/// A GraphQL-aware fake: the stack walk issues several different queries
/// against one endpoint, so the routing keys on the operation, not the path.
fn graphql_fake(
    handler: impl Fn(&str, &Value) -> Value + Send + Sync + 'static,
) -> impl Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static {
    move |request| {
        let body = body_json(&request);
        let query = body["query"].as_str().unwrap_or("");
        ok_json(&json!({ "data": handler(query, &body["variables"]) }))
    }
}

/// A PullRequest node as the stack queries select it.
fn node(number: i64, head: &str, base: &str) -> Value {
    node_with(number, head, base, json!({}))
}

fn node_with(number: i64, head: &str, base: &str, extra: Value) -> Value {
    let mut node = json!({
        "number": number,
        "title": format!("pr {number}"),
        "url": format!("https://github.com/o/r/pull/{number}"),
        "state": "OPEN",
        "isDraft": false,
        "isInMergeQueue": false,
        "headRefName": head,
        "baseRefName": base,
        "mergeStateStatus": "CLEAN",
        "reviewDecision": null,
    });
    for (key, value) in extra.as_object().unwrap() {
        node[key] = value.clone();
    }
    node
}

/// Serves the stack queries out of one branch->PR map, so a test states the
/// stack it means and nothing about how the walk finds it.
fn stack_handler(
    nodes: Vec<Value>,
    trunk: &'static str,
    behind_by: Vec<(&'static str, i64)>,
) -> impl Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static {
    graphql_fake(move |query, variables| {
        if query.contains("compare(headRef") {
            // One aliased field per adjacent pair; `behind_by` is keyed by head branch.
            let mut out = serde_json::Map::new();
            let mut i = 0;
            while let Some(head) = variables.get(format!("h{i}")) {
                let behind = behind_by
                    .iter()
                    .find(|(branch, _)| Some(*branch) == head.as_str())
                    .map_or(0, |(_, n)| *n);
                out.insert(
                    format!("c{i}"),
                    json!({ "compare": { "behindBy": behind } }),
                );
                i += 1;
            }
            return json!({ "repository": out });
        }
        if variables.get("n0").is_some() {
            let mut out = serde_json::Map::new();
            let mut i = 0;
            while let Some(number) = variables.get(format!("n{i}")) {
                let found = nodes.iter().find(|n| &n["number"] == number);
                out.insert(format!("k{i}"), found.cloned().unwrap_or(Value::Null));
                i += 1;
            }
            return json!({ "repository": out });
        }
        if query.contains("defaultBranchRef") {
            let found = nodes.iter().find(|n| n["number"] == variables["number"]);
            return json!({ "repository": {
                "defaultBranchRef": { "name": trunk },
                "pullRequest": found.cloned().unwrap_or(Value::Null),
            } });
        }
        let key = if query.contains("headRefName:$branch") {
            "headRefName"
        } else {
            "baseRefName"
        };
        // Answers with only the fields the query asks for, so a test sees where the checks come from.
        let asks_for_checks = query.contains("statusCheckRollup");
        let matching: Vec<Value> = nodes
            .iter()
            .filter(|n| n[key] == variables["branch"])
            .map(|n| {
                let mut n = n.clone();
                if !asks_for_checks {
                    n.as_object_mut().unwrap().remove("commits");
                }
                n
            })
            .collect();
        json!({ "repository": { "pullRequests": { "nodes": matching } } })
    })
}

fn stack_client(nodes: Vec<Value>) -> GithubClient {
    client(stack_handler(nodes, "main", vec![]))
}

fn numbers(entries: &[crate::types::pr::StackEntry]) -> Vec<i64> {
    entries.iter().map(|e| e.number).collect()
}

fn pr_ref() -> PrRef {
    PrRef::Github {
        owner: "o".into(),
        repo: "r".into(),
        number: 1,
    }
}

fn failing_checks() -> Value {
    json!({
        "commits": { "nodes": [ { "commit": { "statusCheckRollup": { "contexts": { "nodes": [
            { "__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "FAILURE" }
        ] } } } } ] }
    })
}

fn default_stack() -> Vec<Value> {
    vec![
        node(1, "auth", "main"),
        node(2, "api", "auth"),
        node(3, "ui", "api"),
    ]
}

// ---------------------------------------------------------------------------
// github stacked pull requests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn walks_base_and_head_refs_into_a_stack_bottom_first() {
    let result = stack_client(default_stack())
        .pr_stack("o", "r", 2)
        .await
        .unwrap();

    assert_eq!(result.trunk, "main");
    assert_eq!(numbers(&result.entries), [1, 2, 3]);
    assert_eq!(
        result
            .entries
            .iter()
            .map(|e| e.is_current)
            .collect::<Vec<_>>(),
        [false, true, false]
    );
}

#[tokio::test]
async fn skips_a_forks_pull_request_whose_branch_shares_a_layers_name() {
    let mut forked = vec![node_with(
        7,
        "auth",
        "main",
        json!({ "isCrossRepository": true }),
    )];
    forked.extend(default_stack());
    forked.push(node_with(
        8,
        "api",
        "elsewhere",
        json!({ "isCrossRepository": true }),
    ));
    forked.push(node_with(
        9,
        "x",
        "ui",
        json!({ "isCrossRepository": true }),
    ));
    let result = stack_client(forked).pr_stack("o", "r", 2).await.unwrap();
    assert_eq!(numbers(&result.entries), [1, 2, 3]);
}

#[tokio::test]
async fn finds_no_layers_above_a_forks_pull_request_whose_head_branch_isnt_in_this_repo() {
    let from_fork = node_with(5, "main", "api", json!({ "isCrossRepository": true }));
    let mut nodes = vec![node(6, "docs", "main")];
    nodes.extend(default_stack());
    nodes.push(from_fork);
    let result = stack_client(nodes).pr_stack("o", "r", 5).await.unwrap();
    assert_eq!(numbers(&result.entries), [1, 2, 5]);
}

#[tokio::test]
async fn reads_every_layers_checks_in_one_request_after_the_walk() {
    let layered = vec![
        node_with(1, "auth", "main", failing_checks()),
        node(2, "api", "auth"),
        node_with(3, "ui", "api", failing_checks()),
    ];
    let queries = Recorder::<String>::default();
    let serve = stack_handler(layered, "main", vec![]);
    let seen = queries.clone();
    let gh = client(move |request| {
        seen.push(body_json(&request)["query"].as_str().unwrap().to_string());
        serve(request)
    });
    let entries = gh.pr_stack("o", "r", 2).await.unwrap().entries;

    let failing = to_stack_entry(
        &node_with(1, "auth", "main", failing_checks()),
        pr_ref(),
        false,
    )
    .checks;
    let passing = to_stack_entry(&node(2, "api", "auth"), pr_ref(), true).checks;
    assert_eq!(
        entries.iter().map(|e| e.checks.clone()).collect::<Vec<_>>(),
        [failing.clone(), passing, failing]
    );
    // The steps pick among up to ten candidates, so they don't carry the checks.
    let all = queries.all();
    let steps: Vec<_> = all.iter().filter(|q| q.contains("pullRequests(")).collect();
    assert!(!steps.is_empty());
    assert!(steps.iter().all(|q| !q.contains("statusCheckRollup")));
}

#[tokio::test]
async fn reports_a_pull_request_that_is_not_stacked_as_a_stack_of_one() {
    let result = stack_client(vec![node(9, "solo", "main")])
        .pr_stack("o", "r", 9)
        .await
        .unwrap();
    assert_eq!(numbers(&result.entries), [9]);
}

// Two PRs targeting each other's head branch is a shape GitHub permits, and
// the walk would otherwise follow it forever.
#[tokio::test]
async fn stops_when_the_walk_comes_back_to_a_pull_request_it_has_already_seen() {
    let cycle = vec![node(1, "a", "b"), node(2, "b", "a")];
    let result = stack_client(cycle).pr_stack("o", "r", 1).await.unwrap();
    assert_eq!(numbers(&result.entries), [2, 1]);
}

#[test]
fn flags_a_layer_github_reports_as_behind_the_one_below_it() {
    let entry = to_stack_entry(
        &node_with(2, "api", "auth", json!({ "mergeStateStatus": "BEHIND" })),
        pr_ref(),
        false,
    );
    assert!(entry.needs_update);
    assert!(!to_stack_entry(&node(2, "api", "auth"), pr_ref(), false).needs_update);
}

#[test]
fn carries_each_layers_lifecycle_state() {
    let merged = to_stack_entry(
        &node_with(1, "auth", "main", json!({ "state": "MERGED" })),
        pr_ref(),
        false,
    );
    assert_eq!(merged.state, "merged");
    assert!(merged.merged);
    assert!(
        to_stack_entry(
            &node_with(1, "a", "main", json!({ "isInMergeQueue": true })),
            pr_ref(),
            false
        )
        .queued
    );
}

#[test]
fn summarizes_a_layers_checks_from_the_rollup() {
    let entry = to_stack_entry(
        &node_with(
            1,
            "auth",
            "main",
            json!({ "commits": { "nodes": [ { "commit": { "statusCheckRollup": { "contexts": { "nodes": [
                { "__typename": "CheckRun", "name": "build", "status": "COMPLETED", "conclusion": "SUCCESS" },
                { "__typename": "CheckRun", "name": "test", "status": "IN_PROGRESS", "conclusion": null },
            ] } } } } ] } }),
        ),
        pr_ref(),
        false,
    );
    assert_eq!(
        entry.checks,
        ChecksSummary {
            total: 2,
            success: 1,
            failure: 0,
            pending: 1
        }
    );
}

// A legacy commit status reports "still running" as a PENDING conclusion on a
// context that has no separate status, so the uppercase pass has to catch it.
#[test]
fn counts_a_pending_commit_status_as_running_not_failing() {
    let item = CheckItem {
        name: "ci".into(),
        status: "COMPLETED".into(),
        conclusion: Some("PENDING".into()),
        url: None,
        check_run_id: None,
    };
    assert_eq!(
        summarize_check_items(&[item]),
        ChecksSummary {
            total: 1,
            success: 0,
            failure: 0,
            pending: 1
        }
    );
}

#[test]
fn maps_githubs_review_decision_onto_the_shared_verdict() {
    use crate::types::pr::ReviewDecision;
    assert_eq!(
        to_stack_entry(
            &node_with(
                1,
                "a",
                "main",
                json!({ "reviewDecision": "CHANGES_REQUESTED" })
            ),
            pr_ref(),
            false
        )
        .review_decision,
        Some(ReviewDecision::ChangesRequested)
    );
    assert_eq!(
        to_stack_entry(&node(1, "a", "main"), pr_ref(), false).review_decision,
        None
    );
}

// ---------------------------------------------------------------------------
// github stack restack detection
// ---------------------------------------------------------------------------

// `mergeStateStatus` only reports BEHIND where the base branch requires
// branches to be up to date, so on an ordinary repo the comparison is the
// only thing that answers this at all.
#[tokio::test]
async fn flags_a_layer_whose_branch_is_behind_the_one_below_it() {
    let gh = client(stack_handler(default_stack(), "main", vec![("ui", 4)]));
    let result = gh.pr_stack("o", "r", 2).await.unwrap();

    assert_eq!(
        result
            .entries
            .iter()
            .map(|e| e.needs_update)
            .collect::<Vec<_>>(),
        [false, false, true]
    );
}

#[tokio::test]
async fn compares_every_adjacent_pair_in_one_request_the_bottom_against_the_trunk() {
    let queries = Recorder::<String>::default();
    let inner = stack_handler(default_stack(), "main", vec![]);
    let seen = queries.clone();
    let gh = client(move |request| {
        seen.push(body_json(&request)["query"].as_str().unwrap().to_string());
        inner(request)
    });

    gh.pr_stack("o", "r", 2).await.unwrap();
    let all = queries.all();
    let compares: Vec<_> = all
        .iter()
        .filter(|q| q.contains("compare(headRef"))
        .collect();
    assert_eq!(compares.len(), 1);
    // Three layers, three pairs: main->auth, auth->api, api->ui.
    let aliases = compares[0]
        .match_indices("c")
        .filter(|(i, _)| {
            let rest = &compares[0][i + 1..];
            let digits = rest.chars().take_while(char::is_ascii_digit).count();
            digits > 0 && rest[digits..].starts_with(':')
        })
        .count();
    assert_eq!(aliases, 3);
}

#[tokio::test]
async fn keeps_the_stack_when_the_comparison_fails() {
    let inner = stack_handler(default_stack(), "main", vec![]);
    let gh = client(move |request| {
        if body_json(&request)["query"]
            .as_str()
            .unwrap()
            .contains("compare(headRef")
        {
            return response(500, "nope");
        }
        inner(request)
    });

    assert_eq!(gh.pr_stack("o", "r", 2).await.unwrap().entries.len(), 3);
}

#[tokio::test]
async fn reports_a_stack_it_had_to_stop_walking_as_truncated() {
    // A chain longer than the depth cap: each layer's base is the one below it.
    let deep: Vec<Value> = (0..14)
        .map(|i| {
            let base = if i == 0 {
                "main".to_string()
            } else {
                format!("layer-{i}")
            };
            node(i + 1, &format!("layer-{}", i + 1), &base)
        })
        .collect();
    let len = deep.len();
    let result = stack_client(deep).pr_stack("o", "r", 14).await.unwrap();
    assert!(result.truncated);
    assert!(result.entries.len() < len);
}

#[tokio::test]
async fn reports_a_stack_it_walked_to_the_end_as_complete() {
    assert!(
        !stack_client(default_stack())
            .pr_stack("o", "r", 2)
            .await
            .unwrap()
            .truncated
    );
}

// ---------------------------------------------------------------------------
// review contributions
// ---------------------------------------------------------------------------

fn contribution_node(id: &str, state: &str, number: i64) -> Value {
    json!({
        "occurredAt": "2026-10-01T10:00:00Z",
        "pullRequestReview": { "id": id, "state": state, "submittedAt": "2026-10-01T10:00:05Z" },
        "pullRequest": { "number": number, "repository": { "name": "r", "owner": { "login": "o" } } },
    })
}

/// Answers each GraphQL page request in turn, recording the variables sent.
fn paged_contributions(pages: Vec<Value>, restricted: i64) -> (GithubClient, Recorder<Value>) {
    let variables = Recorder::<Value>::default();
    let seen = variables.clone();
    let gh = client(move |request| {
        seen.push(body_json(&request)["variables"].clone());
        let page = &pages[(seen.len() - 1).min(pages.len() - 1)];
        ok_json(&json!({ "data": { "viewer": { "contributionsCollection": {
            "restrictedContributionsCount": restricted,
            "pullRequestReviewContributions": page,
        } } } }))
    });
    (gh, variables)
}

fn from() -> DateTime<Utc> {
    "2026-09-30T00:00:00Z".parse().unwrap()
}

fn to() -> DateTime<Utc> {
    "2026-10-02T00:00:00Z".parse().unwrap()
}

#[tokio::test]
async fn follows_pages_and_drops_nodes_it_cant_identify() {
    let mut unsafe_name = contribution_node("R_x", "APPROVED", 3);
    // A name GitHub would never return, which would corrupt the ref key.
    unsafe_name["pullRequest"] =
        json!({ "number": 3, "repository": { "name": "a/b", "owner": { "login": "o" } } });
    let (gh, variables) = paged_contributions(
        vec![
            json!({
                "pageInfo": { "hasNextPage": true, "endCursor": "c1" },
                "nodes": [
                    contribution_node("R_1", "APPROVED", 1),
                    { "pullRequestReview": null },
                    unsafe_name,
                ],
            }),
            json!({
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [contribution_node("R_2", "CHANGES_REQUESTED", 2)],
            }),
        ],
        2,
    );

    let read = gh.review_contributions(from(), to()).await.unwrap();
    let sent = variables.all();
    assert_eq!(
        sent.iter().map(|v| v["after"].clone()).collect::<Vec<_>>(),
        [Value::Null, json!("c1")]
    );
    assert_eq!(sent[0]["from"], "2026-09-30T00:00:00.000Z");
    assert_eq!(sent[0]["to"], "2026-10-02T00:00:00.000Z");
    assert!(!read.truncated);
    assert_eq!(read.restricted_count, 2);
    let contributions = serde_json::to_value(&read.contributions).unwrap();
    assert_eq!(
        contributions[0],
        json!({
            "reviewId": "R_1",
            "state": "approved",
            "submittedAt": "2026-10-01T10:00:05Z",
            "owner": "o",
            "repo": "r",
            "number": 1,
        })
    );
    assert_eq!(contributions.as_array().unwrap().len(), 2);
    assert_eq!(contributions[1]["reviewId"], "R_2");
    assert_eq!(contributions[1]["state"], "changes_requested");
    assert_eq!(contributions[1]["number"], 2);
}

#[tokio::test]
async fn falls_back_to_the_contributions_time_when_the_review_has_no_submit_time() {
    let mut review = contribution_node("R_1", "APPROVED", 1);
    review["pullRequestReview"] = json!({ "id": "R_1", "state": "APPROVED" });
    let (gh, _) = paged_contributions(
        vec![json!({ "pageInfo": { "hasNextPage": false }, "nodes": [review] })],
        0,
    );
    let read = gh.review_contributions(from(), to()).await.unwrap();
    assert_eq!(read.contributions[0].submitted_at, "2026-10-01T10:00:00Z");
}

#[tokio::test]
async fn stops_at_the_page_cap_and_says_so() {
    let (gh, variables) = paged_contributions(
        vec![json!({
            "pageInfo": { "hasNextPage": true, "endCursor": "more" },
            "nodes": [contribution_node("R_1", "APPROVED", 1)],
        })],
        0,
    );
    let read = gh.review_contributions(from(), to()).await.unwrap();
    assert_eq!(variables.len(), 5);
    assert!(read.truncated);
}

#[tokio::test]
async fn returns_the_submitted_reviews_node_id_and_the_commit_it_was_made_on() {
    let commit = "a".repeat(40);
    let gh = fake_fetch(vec![(
        "/repos/o/r/pulls/1/reviews",
        json!({ "id": 9, "node_id": "PRR_9", "commit_id": commit }),
    )]);
    let review = gh
        .submit_review("o", "r", 1, ReviewEvent::Approve, None, None)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&review).unwrap(),
        json!({ "nodeId": "PRR_9", "commitId": commit })
    );
}

/// The body and result of an approval GitHub answers with `status` and `reply`.
async fn approve_at(
    viewed_head: Option<&str>,
    status: u16,
    reply: Value,
) -> (Vec<Value>, Result<SubmittedReview, ClientError>) {
    let sent = Recorder::<HttpRequest>::default();
    let seen = sent.clone();
    let gh = client(move |request| {
        seen.push(request);
        response(status, reply.to_string())
    });
    let result = gh
        .submit_review("o", "r", 1, ReviewEvent::Approve, None, viewed_head)
        .await;
    (sent.all().iter().map(body_json).collect(), result)
}

#[tokio::test]
async fn puts_a_review_on_the_commit_the_reviewer_saw() {
    let head = "a".repeat(40);
    let (sent, _) = approve_at(Some(&head), 200, json!({})).await;
    assert_eq!(
        sent,
        [json!({ "event": "APPROVE", "body": "", "commit_id": head })]
    );
}

#[tokio::test]
async fn names_no_commit_for_a_client_that_sent_none() {
    let (sent, _) = approve_at(None, 200, json!({})).await;
    assert_eq!(sent, [json!({ "event": "APPROVE", "body": "" })]);
}

#[tokio::test]
async fn never_retries_a_review_whose_commit_github_refused() {
    let head = "a".repeat(40);
    let refusal = json!({
        "message": "Validation Failed",
        "errors": [{ "field": "commit_id", "code": "invalid" }],
    });
    let (sent, result) = approve_at(Some(&head), 422, refusal).await;
    assert_eq!(sent.len(), 1);
    let error = result.unwrap_err().to_string();
    assert!(error.contains("Reload to review"), "{error}");
}

#[tokio::test]
async fn posts_line_comments_together_as_one_comment_review_at_the_given_commit() {
    let sent = Recorder::<HttpRequest>::default();
    let seen = sent.clone();
    let gh = client(move |request| {
        seen.push(request);
        ok_json(&json!({ "node_id": "PRR_3" }))
    });
    let result = gh
        .submit_comment_review(
            "o",
            "r",
            1,
            &CommentReview {
                commit_id: "c".repeat(40),
                body: "Summary".into(),
                comments: vec![ReviewLineComment {
                    path: "a.ts".into(),
                    line: 4,
                    body: "Look here".into(),
                }],
            },
        )
        .await
        .unwrap();
    assert_eq!(result.as_deref(), Some("PRR_3"));
    let requests = sent.all();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].url,
        "https://api.github.com/repos/o/r/pulls/1/reviews"
    );
    assert_eq!(
        body_json(&requests[0]),
        json!({
            "event": "COMMENT",
            "commit_id": "c".repeat(40),
            "body": "Summary",
            "comments": [{ "path": "a.ts", "line": 4, "side": "RIGHT", "body": "Look here" }],
        })
    );
}

#[tokio::test]
async fn still_succeeds_when_the_submit_reply_has_no_readable_node_id() {
    let gh = client(|_| response(200, ""));
    let review = gh
        .submit_review("o", "r", 1, ReviewEvent::Approve, None, None)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&review).unwrap(),
        json!({ "nodeId": null, "commitId": null })
    );
}

// ---------------------------------------------------------------------------
// github endpoints
// ---------------------------------------------------------------------------

fn recording(
    urls: &Recorder<String>,
) -> impl Fn(HttpRequest) -> HttpResponse + Send + Sync + 'static {
    let urls = urls.clone();
    move |request| {
        urls.push(request.url);
        ok_json(&json!({ "login": "octo", "data": { "viewer": { "login": "octo" } } }))
    }
}

fn client_on(endpoints: GithubEndpoints, urls: &Recorder<String>) -> GithubClient {
    let handler = recording(urls);
    let config = config_with(endpoints, system_clock(), move |r| Ok(handler(r)));
    create_github_client(&config, "t")
}

#[tokio::test]
async fn sends_rest_and_graphql_requests_to_the_configured_endpoints() {
    let urls = Recorder::<String>::default();
    let endpoints =
        GithubEndpoints::loopback("http://127.0.0.1:4010", "http://127.0.0.1:4010/graphql")
            .unwrap();
    let gh = client_on(endpoints, &urls);
    gh.search_issues("is:open").await.unwrap();
    gh.viewer().await.unwrap();
    let urls = urls.all();
    assert!(
        urls[0].starts_with("http://127.0.0.1:4010/search/issues"),
        "{}",
        urls[0]
    );
    assert_eq!(urls[1], "http://127.0.0.1:4010/graphql");
}

#[tokio::test]
async fn sends_requests_to_the_endpoints_the_config_overrides() {
    let urls = Recorder::<String>::default();
    let endpoints =
        GithubEndpoints::loopback("http://127.0.0.1:4010", "http://127.0.0.1:4011/q").unwrap();
    client_on(endpoints, &urls).viewer().await.unwrap();
    assert_eq!(urls.all()[0], "http://127.0.0.1:4011/q");
}

#[tokio::test]
async fn uses_github_com_when_the_config_doesnt_override_it() {
    let urls = Recorder::<String>::default();
    client_on(GithubEndpoints::default(), &urls)
        .viewer()
        .await
        .unwrap();
    assert_eq!(urls.all()[0], "https://api.github.com/graphql");
}

// ---------------------------------------------------------------------------
// github review threads
// ---------------------------------------------------------------------------

fn thread_node(id: &str) -> Value {
    thread_node_with(id, json!({}))
}

fn thread_node_with(id: &str, extra: Value) -> Value {
    let mut node = json!({
        "id": id,
        "isResolved": false,
        "isOutdated": false,
        "path": "src/a.ts",
        "line": 12,
        "startLine": null,
        "diffSide": "RIGHT",
        "viewerCanReply": true,
        "viewerCanResolve": true,
        "viewerCanUnresolve": false,
        "comments": { "nodes": [ {
            "id": format!("{id}-c"),
            "author": { "login": "rev" },
            "body": "nit",
            "createdAt": "",
            "url": "https://github.com/o/r/pull/4#discussion_r1",
        } ] },
    });
    for (key, value) in extra.as_object().unwrap() {
        node[key] = value.clone();
    }
    node
}

#[test]
fn keeps_the_ids_side_range_permissions_and_links_a_reply_or_resolve_needs() {
    let thread = to_review_thread(&thread_node_with(
        "T1",
        json!({
            "startLine": 9,
            "diffSide": "LEFT",
            "startDiffSide": "LEFT",
            "isResolved": true,
            "viewerCanUnresolve": true,
            "viewerCanResolve": false,
        }),
    ));
    assert_eq!(
        serde_json::to_value(&thread).unwrap(),
        json!({
            "id": "T1",
            "path": "src/a.ts",
            "line": 12,
            "startLine": 9,
            "startSide": "LEFT",
            "side": "LEFT",
            "isResolved": true,
            "isOutdated": false,
            "canReply": true,
            "canResolve": false,
            "canUnresolve": true,
            "comments": [{
                "id": "T1-c",
                "author": "rev",
                "trusted": false,
                "body": "nit",
                "createdAt": "",
                "url": "https://github.com/o/r/pull/4#discussion_r1",
            }],
        })
    );
}

#[test]
fn trusts_a_comment_only_from_the_repos_owners_members_and_collaborators() {
    let trusted_for = |association: Option<&str>| {
        let mut node = thread_node("T1");
        if let Some(association) = association {
            node["comments"]["nodes"][0]["authorAssociation"] = json!(association);
        }
        to_review_thread(&node).comments[0].trusted
    };
    assert_eq!(trusted_for(Some("OWNER")), Some(true));
    assert_eq!(trusted_for(Some("MEMBER")), Some(true));
    assert_eq!(trusted_for(Some("COLLABORATOR")), Some(true));
    assert_eq!(trusted_for(Some("CONTRIBUTOR")), Some(false));
    assert_eq!(trusted_for(Some("NONE")), Some(false));
    assert_eq!(trusted_for(None), Some(false));
}

#[test]
fn says_when_a_thread_has_more_comments_than_were_loaded() {
    let node = thread_node("T1");
    let count = node["comments"]["nodes"].as_array().unwrap().len() as i64;
    let truncated = |total: i64| {
        let mut node = node.clone();
        node["comments"]["totalCount"] = json!(total);
        to_review_thread(&node).comments_truncated
    };
    assert_eq!(truncated(count + 1), Some(true));
    assert_eq!(truncated(count), None);
}

#[test]
fn drops_a_start_line_that_only_repeats_the_line() {
    assert_eq!(
        to_review_thread(&thread_node_with("T1", json!({ "startLine": 12 }))).start_line,
        None
    );
}

// Old line 12 and new line 12 are different lines, so this is a range.
#[test]
fn keeps_a_range_that_crosses_from_the_old_file_to_the_new_one() {
    let thread = to_review_thread(&thread_node_with(
        "T1",
        json!({ "startLine": 12, "startDiffSide": "LEFT", "diffSide": "RIGHT" }),
    ));
    assert_eq!(thread.start_line, Some(12));
    assert_eq!(thread.start_side, Some(DiffSide::Left));
    assert_eq!(thread.line, Some(12));
    assert_eq!(thread.side, DiffSide::Right);
}

#[test]
fn keeps_where_an_outdated_thread_was_written() {
    let original = |start_side: &str| {
        let thread = to_review_thread(&thread_node_with(
            "T1",
            json!({
                "line": null, "originalLine": 12, "originalStartLine": 9,
                "startDiffSide": start_side, "diffSide": "RIGHT",
            }),
        ));
        (
            thread.line,
            thread.original_start_line,
            thread.original_line,
        )
    };
    assert_eq!(original("RIGHT"), (None, Some(9), Some(12)));
    // The old file's line 9 isn't the start of this range.
    assert_eq!(original("LEFT"), (None, None, Some(12)));
}

enum Page {
    Threads {
        ids: Vec<&'static str>,
        next: Option<&'static str>,
        has_next_page: Option<bool>,
    },
    Fail,
}

fn page(ids: &[&'static str], next: Option<&'static str>) -> Page {
    Page::Threads {
        ids: ids.to_vec(),
        next,
        has_next_page: None,
    }
}

/// A fake answering the detail query with `pages[0]` and each follow-up
/// (`after` = the previous page's cursor) with the next, or failing it when
/// the page is `Fail`.
fn paged_threads(pages: Vec<Page>) -> (Recorder<Value>, GithubClient) {
    let afters = Recorder::<Value>::default();
    let seen = afters.clone();
    let gh = client(move |request| {
        seen.push(body_json(&request)["variables"]["after"].clone());
        let (ids, next, has_next_page) = match pages.get(seen.len() - 1) {
            Some(Page::Fail) => return response(500, "boom"),
            Some(Page::Threads {
                ids,
                next,
                has_next_page,
            }) => (ids.clone(), *next, *has_next_page),
            None => (vec![], None, None),
        };
        ok_json(&json!({ "data": { "repository": { "pullRequest": {
            "number": 4,
            "state": "OPEN",
            "author": { "login": "me" },
            "commits": { "nodes": [] },
            "reviewThreads": {
                "pageInfo": {
                    "hasNextPage": has_next_page.unwrap_or(next.is_some()),
                    "endCursor": next,
                },
                "nodes": ids.iter().map(|id| thread_node(id)).collect::<Vec<_>>(),
            },
        } } } }))
    });
    (afters, gh)
}

fn thread_ids(detail: &crate::types::pr::PrDetail) -> Vec<&str> {
    detail
        .review_threads
        .iter()
        .map(|t| t.id.as_str())
        .collect()
}

#[tokio::test]
async fn pages_through_threads_past_the_first_page() {
    let (afters, gh) = paged_threads(vec![
        page(&["T1"], Some("c1")),
        page(&["T2"], Some("c2")),
        page(&["T3"], None),
    ]);
    let detail = gh.pr_detail("o", "r", 4).await.unwrap();
    assert_eq!(thread_ids(&detail), ["T1", "T2", "T3"]);
    assert_eq!(detail.review_threads_truncated, None);
    assert_eq!(afters.all(), [Value::Null, json!("c1"), json!("c2")]);
}

#[tokio::test]
async fn stops_at_the_page_cap_and_says_threads_are_missing() {
    const IDS: [&str; 15] = [
        "T0", "T1", "T2", "T3", "T4", "T5", "T6", "T7", "T8", "T9", "T10", "T11", "T12", "T13",
        "T14",
    ];
    const CURSORS: [&str; 15] = [
        "c0", "c1", "c2", "c3", "c4", "c5", "c6", "c7", "c8", "c9", "c10", "c11", "c12", "c13",
        "c14",
    ];
    let pages = (0..15).map(|i| page(&[IDS[i]], Some(CURSORS[i]))).collect();
    let (afters, gh) = paged_threads(pages);
    let detail = gh.pr_detail("o", "r", 4).await.unwrap();
    // The detail query plus ten follow-up pages.
    assert_eq!(afters.len(), 11);
    assert_eq!(detail.review_threads.len(), 11);
    assert_eq!(detail.review_threads_truncated, Some(true));
}

#[tokio::test]
async fn stops_when_github_says_there_is_more_but_gives_no_cursor_to_it() {
    let (afters, gh) = paged_threads(vec![
        page(&["T1"], Some("c1")),
        Page::Threads {
            ids: vec!["T2"],
            next: None,
            has_next_page: Some(true),
        },
    ]);
    let detail = gh.pr_detail("o", "r", 4).await.unwrap();
    assert_eq!(afters.len(), 2);
    assert_eq!(thread_ids(&detail), ["T1", "T2"]);
    assert_eq!(detail.review_threads_truncated, Some(true));
}

#[tokio::test]
async fn keeps_the_threads_it_read_when_a_later_page_fails() {
    let (_, gh) = paged_threads(vec![
        page(&["T1"], Some("c1")),
        page(&["T2"], Some("c2")),
        Page::Fail,
    ]);
    let detail = gh.pr_detail("o", "r", 4).await.unwrap();
    assert_eq!(thread_ids(&detail), ["T1", "T2"]);
    assert_eq!(detail.review_threads_truncated, Some(true));
}

/// Records each request and answers GraphQL and REST alike with `reply`.
fn capture(reply: Value) -> (Recorder<(String, Value)>, GithubClient) {
    let calls = Recorder::<(String, Value)>::default();
    let seen = calls.clone();
    let gh = client(move |request| {
        seen.push((request.url.clone(), body_json(&request)));
        ok_json(&reply)
    });
    (calls, gh)
}

fn new_comment(line: i64) -> NewComment {
    NewComment {
        path: "a.ts".into(),
        line,
        body: "x".into(),
        side: None,
        start_line: None,
        start_side: None,
    }
}

#[tokio::test]
async fn posts_a_range_with_its_start_line_and_side() {
    let (calls, gh) = capture(json!({ "head": { "sha": "abc" } }));
    let input = NewComment {
        start_line: Some(9),
        side: Some(DiffSide::Left),
        ..new_comment(12)
    };
    gh.post_comment("o", "r", 4, &input, None).await.unwrap();
    let calls = calls.all();
    assert_eq!(
        calls[1].0,
        "https://api.github.com/repos/o/r/pulls/4/comments"
    );
    assert_eq!(
        calls[1].1,
        json!({
            "body": "x",
            "commit_id": "abc",
            "path": "a.ts",
            "line": 12,
            "side": "LEFT",
            "start_line": 9,
            "start_side": "LEFT",
        })
    );
}

#[tokio::test]
async fn posts_a_single_line_without_range_fields() {
    let (calls, gh) = capture(json!({ "head": { "sha": "abc" } }));
    gh.post_comment("o", "r", 4, &new_comment(12), None)
        .await
        .unwrap();
    let body = calls.all()[1].1.clone();
    assert!(body.get("start_line").is_none());
    assert_eq!(body["side"], "RIGHT");
}

/// A client whose comment POSTs answer with `replies` in turn; the PR read always succeeds.
fn comment_replies(replies: Vec<(u16, Value)>) -> (Recorder<(String, Value)>, GithubClient) {
    let calls = Recorder::<(String, Value)>::default();
    let seen = calls.clone();
    let replies = std::sync::Mutex::new(std::collections::VecDeque::from(replies));
    let gh = client(move |request| {
        seen.push((request.url.clone(), body_json(&request)));
        if request.method != reqwest::Method::POST {
            return ok_json(&json!({ "head": { "sha": "abc" } }));
        }
        let (status, body) = replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or((201, json!({})));
        json_response(status, &body)
    });
    (calls, gh)
}

fn outside_diff() -> (u16, Value) {
    (
        422,
        json!({
            "message": "Validation Failed",
            "errors": ["pull_request_review_thread.line must be part of the diff"],
        }),
    )
}

fn created() -> (u16, Value) {
    (201, json!({}))
}

fn github_error(error: ClientError) -> crate::github::errors::GithubError {
    match error {
        ClientError::Github(e) => e,
        other => panic!("expected a GitHub error, got {other:?}"),
    }
}

#[tokio::test]
async fn says_a_comment_landed_on_its_line_when_github_takes_it() {
    let (_, gh) = comment_replies(vec![created()]);
    let result = gh
        .post_comment("o", "r", 4, &new_comment(12), None)
        .await
        .unwrap();
    assert_eq!(result.commit_id, "abc");
    assert_eq!(result.placement, CommentPlacement::Line);
}

#[tokio::test]
async fn moves_a_comment_onto_the_file_when_its_line_is_outside_the_diff() {
    let (calls, gh) = comment_replies(vec![outside_diff(), created()]);
    let input = NewComment {
        side: Some(DiffSide::Left),
        ..new_comment(12)
    };
    let result = gh.post_comment("o", "r", 4, &input, None).await.unwrap();
    assert_eq!(result.commit_id, "abc");
    assert_eq!(result.placement, CommentPlacement::File);
    assert_eq!(
        calls.all()[2].1,
        json!({
            "commit_id": "abc",
            "path": "a.ts",
            "subject_type": "file",
            "body": "**Line 12 of the old file**\n\nx",
        })
    );
}

#[tokio::test]
async fn names_a_ranges_lines_in_the_file_level_fallback() {
    let (calls, gh) = comment_replies(vec![outside_diff(), created()]);
    let input = NewComment {
        start_line: Some(9),
        ..new_comment(12)
    };
    gh.post_comment("o", "r", 4, &input, None).await.unwrap();
    assert_eq!(calls.all()[2].1["body"], "**Lines 9-12**\n\nx");
}

#[tokio::test]
async fn moves_a_comment_onto_the_file_when_github_says_its_line_could_not_be_resolved() {
    let (calls, gh) = comment_replies(vec![
        (
            422,
            json!({
                "message": "Validation Failed",
                "errors": [{
                    "resource": "PullRequestReviewComment",
                    "code": "custom",
                    "field": "pull_request_review_thread.line",
                    "message": "could not be resolved",
                }],
            }),
        ),
        created(),
    ]);
    let result = gh
        .post_comment("o", "r", 4, &new_comment(12), None)
        .await
        .unwrap();
    assert_eq!(result.placement, CommentPlacement::File);
    assert_eq!(calls.len(), 3);
}

#[tokio::test]
async fn moves_a_comment_onto_the_file_when_github_finds_no_diff_hunk_for_it() {
    let (calls, gh) = comment_replies(vec![
        (
            422,
            json!({
                "message": "Validation Failed",
                "errors": [{ "field": "pull_request_review_thread.diff_hunk", "code": "missing_field" }],
            }),
        ),
        created(),
    ]);
    let result = gh
        .post_comment("o", "r", 4, &new_comment(12), None)
        .await
        .unwrap();
    assert_eq!(result.placement, CommentPlacement::File);
    assert_eq!(calls.len(), 3);
}

#[tokio::test]
async fn anchors_a_comment_to_the_head_the_reviewer_viewed_without_reading_the_pr() {
    let (calls, gh) = comment_replies(vec![created()]);
    let head = "d".repeat(40);
    let result = gh
        .post_comment("o", "r", 4, &new_comment(12), Some(&head))
        .await
        .unwrap();
    assert_eq!(result.commit_id, head);
    let calls = calls.all();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1["commit_id"], head);
}

#[tokio::test]
async fn says_so_when_the_viewed_head_is_no_longer_part_of_the_pr() {
    let (calls, gh) = comment_replies(vec![(
        422,
        json!({
            "message": "Validation Failed",
            "errors": [{ "field": "commit_id", "code": "invalid" }],
        }),
    )]);
    let error = gh
        .post_comment("o", "r", 4, &new_comment(12), Some(&"d".repeat(40)))
        .await
        .unwrap_err();
    assert!(
        github_error(error)
            .explanation
            .contains("no longer part of the pull request")
    );
    assert_eq!(calls.len(), 1);
}

#[tokio::test]
async fn rethrows_a_token_failure_on_the_fallback_as_it_is() {
    let (_, gh) = comment_replies(vec![
        outside_diff(),
        (401, json!({ "message": "Bad credentials" })),
    ]);
    let error = github_error(
        gh.post_comment("o", "r", 4, &new_comment(12), None)
            .await
            .unwrap_err(),
    );
    assert_eq!(error.reason, FailureReason::Unauthorized);
    assert!(!error.explanation.contains("isn't part of the diff"));
}

#[tokio::test]
async fn falls_back_when_one_of_several_422_reasons_is_about_the_line() {
    let (calls, gh) = comment_replies(vec![
        (
            422,
            json!({
                "message": "Validation Failed",
                "errors": [
                    "pull_request_review_thread.line must be part of the diff",
                    { "field": "subject", "code": "custom" },
                ],
            }),
        ),
        created(),
    ]);
    let result = gh
        .post_comment("o", "r", 4, &new_comment(12), None)
        .await
        .unwrap();
    assert_eq!(result.placement, CommentPlacement::File);
    assert_eq!(calls.len(), 3);
}

#[tokio::test]
async fn names_a_range_that_crosses_from_the_old_file_to_the_new_one() {
    let (calls, gh) = comment_replies(vec![outside_diff(), created()]);
    let input = NewComment {
        start_line: Some(9),
        start_side: Some(DiffSide::Left),
        ..new_comment(12)
    };
    gh.post_comment("o", "r", 4, &input, None).await.unwrap();
    assert_eq!(
        calls.all()[2].1["body"],
        "**Line 9 of the old file to line 12**\n\nx"
    );
}

#[tokio::test]
async fn throws_when_github_refuses_the_file_level_fallback_too() {
    let (calls, gh) = comment_replies(vec![
        outside_diff(),
        (422, json!({ "message": "Validation Failed" })),
    ]);
    let error = github_error(
        gh.post_comment("o", "r", 4, &new_comment(12), None)
            .await
            .unwrap_err(),
    );
    assert!(
        error
            .explanation
            .starts_with("The line isn't part of the diff"),
        "{}",
        error.explanation
    );
    assert_eq!(calls.len(), 3);
}

#[tokio::test]
async fn does_not_fall_back_when_the_path_could_not_be_resolved() {
    let (calls, gh) = comment_replies(vec![(
        422,
        json!({
            "message": "Validation Failed",
            "errors": [{ "field": "pull_request_review_thread.path", "message": "could not be resolved" }],
        }),
    )]);
    let error = gh
        .post_comment("o", "r", 4, &new_comment(12), None)
        .await
        .unwrap_err();
    github_error(error);
    assert_eq!(calls.len(), 2);
}

#[tokio::test]
async fn falls_back_only_on_a_422() {
    let (_, body) = outside_diff();
    let (calls, gh) = comment_replies(vec![(403, body)]);
    let error = gh
        .post_comment("o", "r", 4, &new_comment(12), None)
        .await
        .unwrap_err();
    github_error(error);
    assert_eq!(calls.len(), 2);
}

#[tokio::test]
async fn throws_other_validation_failures_with_githubs_reason_without_a_fallback() {
    let (calls, gh) = comment_replies(vec![(
        422,
        json!({
            "message": "Validation Failed",
            "errors": [{ "resource": "PullRequestReviewComment", "field": "path", "code": "invalid" }],
        }),
    )]);
    let error = gh
        .post_comment("o", "r", 4, &new_comment(12), None)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Validation Failed (path invalid)"),
        "{error}"
    );
    github_error(error);
    assert_eq!(calls.len(), 2);
}

#[tokio::test]
async fn replies_through_the_thread_reply_mutation() {
    let (calls, gh) = capture(json!({ "data": {} }));
    gh.reply_to_thread("T1", "agreed").await.unwrap();
    let body = calls.all()[0].1.clone();
    assert!(
        body["query"]
            .as_str()
            .unwrap()
            .contains("addPullRequestReviewThreadReply")
    );
    assert_eq!(body["variables"], json!({ "id": "T1", "body": "agreed" }));
}

#[tokio::test]
async fn resolves_and_unresolves_by_thread_id() {
    let (calls, gh) = capture(json!({ "data": {} }));
    gh.set_thread_resolved("T1", true).await.unwrap();
    gh.set_thread_resolved("T1", false).await.unwrap();
    let calls = calls.all();
    let query = |i: usize| calls[i].1["query"].as_str().unwrap().to_string();
    assert!(query(0).contains("resolveReviewThread"));
    assert!(query(1).contains("unresolveReviewThread"));
    assert_eq!(
        calls
            .iter()
            .map(|c| c.1["variables"].clone())
            .collect::<Vec<_>>(),
        [json!({ "id": "T1" }), json!({ "id": "T1" })]
    );
}

fn merge_candidate_node(extra: Value) -> Value {
    let mut node = json!({
        "number": 5, "title": "t", "url": "u", "isDraft": false, "state": "OPEN",
        "createdAt": "c", "updatedAt": "u", "author": { "login": "me" },
        "repository": { "name": "r", "owner": { "login": "o" }, "defaultBranchRef": { "name": "main" },
            "mergeCommitAllowed": true, "squashMergeAllowed": true, "rebaseMergeAllowed": false,
            "viewerDefaultMergeMethod": "SQUASH" },
        "baseRefName": "main", "headRefName": "f", "headRefOid": "abc",
        "isCrossRepository": false, "mergeable": "UNKNOWN", "reviewDecision": "REVIEW_REQUIRED",
        "reviewThreads": { "totalCount": 120, "nodes": [{ "isResolved": true }, { "isResolved": false }] },
        "head": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "EXPECTED" } } }] },
        "signatures": { "nodes": [
            { "commit": { "signature": { "isValid": true } } },
            { "commit": { "signature": { "isValid": false } } },
            { "commit": { "signature": null } }
        ] }
    });
    for (key, value) in extra.as_object().unwrap() {
        node[key] = value.clone();
    }
    node
}

#[tokio::test]
async fn reads_what_the_merge_queue_judges_a_pr_on() {
    let (calls, gh) = capture(json!({ "data": { "search": {
        "issueCount": 3,
        "nodes": [merge_candidate_node(json!({})), {}]
    } } }));
    let found = gh.search_merge_candidates("is:pr", 50).await.unwrap();
    assert_eq!(
        calls.all()[0].1["variables"],
        json!({ "q": "is:pr", "limit": 50 })
    );
    // The empty node is an issue the search also matched.
    assert_eq!(found.candidates.len(), 1);
    assert!(found.truncated);
    let c = &found.candidates[0];
    assert_eq!(c.merge_method, Some(MergeMethod::Squash));
    assert_eq!(c.mergeable, Mergeability::Unknown);
    assert_eq!(c.checks, Some(ChecksRollup::Pending));
    assert_eq!(c.unresolved_threads, 1);
    assert!(c.threads_truncated);
    assert_eq!(c.unsigned_commits, 2);
    assert_eq!(c.review_decision, Some(ReviewDecision::ReviewRequired));
    assert_eq!(c.summary.base_ref.as_deref(), Some("main"));
    assert_eq!(c.default_branch.as_deref(), Some("main"));
}

#[tokio::test]
async fn marks_the_checks_unreadable_when_the_token_is_refused_them() {
    let (_, gh) = capture(json!({
        "data": { "search": { "issueCount": 1, "nodes": [merge_candidate_node(json!({
            "head": { "nodes": [{ "commit": { "statusCheckRollup": null } }] }
        }))] } },
        "errors": [{ "type": "FORBIDDEN", "message": "no",
            "path": ["search", "nodes", 0, "head", "nodes", 0, "commit", "statusCheckRollup"] }]
    }));
    let found = gh.search_merge_candidates("is:pr", 50).await.unwrap();
    assert_eq!(found.candidates[0].checks, Some(ChecksRollup::Unreadable));
}

#[tokio::test]
async fn reads_a_base_branchs_rules_from_rulesets_and_skips_a_forks_same_named_branch() {
    let (calls, gh) = capture(json!({ "data": { "b0": { "ref": {
        "branchProtectionRule": null,
        "rules": { "nodes": [
            { "type": "REQUIRED_SIGNATURES", "parameters": null },
            { "type": "PULL_REQUEST", "parameters": { "requireCodeOwnerReview": true } }
        ] },
        "associatedPullRequests": { "nodes": [
            { "number": 8, "headRefName": "lower", "isCrossRepository": true },
            { "number": 9, "headRefName": "lower", "isCrossRepository": false }
        ] }
    } }, "b1": { "ref": null } } }));
    let branch = |b: &str| BranchRef {
        owner: "o".into(),
        repo: "r".into(),
        branch: b.into(),
    };
    let facts = gh
        .base_branch_facts(&[branch("lower"), branch("gone")])
        .await
        .unwrap();
    assert_eq!(
        calls.all()[0].1["variables"]["b0"],
        json!("refs/heads/lower")
    );
    assert_eq!(
        facts,
        vec![
            Some(BaseBranchFacts {
                requires_signatures: true,
                requires_code_owner_review: true,
                open_pr_on_branch: Some(9),
            }),
            None,
        ]
    );
}

#[tokio::test]
async fn fails_a_mutation_github_refused() {
    let (_, gh) = capture(json!({ "errors": [{ "type": "FORBIDDEN", "message": "no" }] }));
    let error = github_error(gh.set_thread_resolved("T1", true).await.unwrap_err());
    assert_eq!(error.status, 403);
    assert_eq!(error.reason, FailureReason::Forbidden);
}
