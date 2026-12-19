//! The ready-to-merge queue's routes, against a fake GitHub that answers each
//! GraphQL operation by what it asks for.

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::github::{Fake, Seen, json_reply, setup};

const HEAD_1: &str = "1111111111111111111111111111111111111111";
const HEAD_4: &str = "4444444444444444444444444444444444444444";

fn pr(number: i64, base: &str, head: &str, sha: &str, extra: Value) -> Value {
    let mut node = json!({
        "number": number,
        "title": format!("pr {number}"),
        "url": format!("https://github.com/o/r/pull/{number}"),
        "isDraft": false,
        "state": "OPEN",
        "createdAt": format!("2026-01-0{number}T00:00:00Z"),
        "updatedAt": "2026-01-09T00:00:00Z",
        "author": { "login": "me" },
        "repository": {
            "name": "r", "owner": { "login": "o" }, "defaultBranchRef": { "name": "main" },
            "mergeCommitAllowed": false, "squashMergeAllowed": true, "rebaseMergeAllowed": false,
            "viewerDefaultMergeMethod": "MERGE"
        },
        "baseRefName": base,
        "headRefName": head,
        "headRefOid": sha,
        "isCrossRepository": false,
        "mergeable": "MERGEABLE",
        "reviewDecision": null,
        "reviewThreads": { "totalCount": 1, "nodes": [{ "isResolved": true }] },
        "head": { "nodes": [{ "commit": { "statusCheckRollup": { "state": "SUCCESS" } } }] },
        "signatures": { "nodes": [{ "commit": { "signature": { "isValid": true } } }] }
    });
    for (key, value) in extra.as_object().unwrap() {
        node[key] = value.clone();
    }
    node
}

/// #1 is ready, #2 is a draft, #3 is stacked on #1, and #4 has an unsigned
/// commit on a main that requires signatures.
fn queue_github(fake: &Fake, merge_state: &'static str) {
    fake.answer(move |seen: &Seen| {
        let query = seen.body["query"].as_str().unwrap_or("");
        let vars = &seen.body["variables"];
        let data = if query.contains("search(") {
            json!({ "search": { "issueCount": 4, "nodes": [
                pr(4, "main", "feat-4", HEAD_4, json!({
                    "signatures": { "nodes": [{ "commit": { "signature": null } }] }
                })),
                pr(3, "feat-1", "feat-3", &"3".repeat(40), json!({})),
                pr(2, "main", "feat-2", &"2".repeat(40), json!({ "isDraft": true })),
                pr(1, "main", "feat-1", HEAD_1, json!({})),
            ]}})
        } else if query.contains("rules(") {
            let mut data = json!({});
            for i in 0.. {
                let Some(branch) = vars[format!("b{i}")].as_str() else {
                    break;
                };
                let open = if branch == "refs/heads/feat-1" {
                    json!([{ "number": 1, "headRefName": "feat-1", "isCrossRepository": false }])
                } else {
                    json!([])
                };
                data[format!("b{i}")] = json!({ "ref": {
                    "branchProtectionRule": null,
                    "rules": { "nodes": [{ "type": "REQUIRED_SIGNATURES", "parameters": null }] },
                    "associatedPullRequests": { "nodes": open }
                }});
            }
            data
        } else if query.contains("mergeStateStatus") {
            let mut data = json!({});
            for i in 0.. {
                let Some(number) = vars[format!("n{i}")].as_i64() else {
                    break;
                };
                let sha = if number == 1 { HEAD_1 } else { HEAD_4 };
                data[format!("m{i}")] = json!({ "pullRequest": {
                    "mergeStateStatus": merge_state, "headRefOid": sha
                }});
            }
            data
        } else if query.contains("pullRequest(number:$number){ id }") {
            json!({ "repository": { "pullRequest": { "id": "PR_node" } } })
        } else {
            json!({})
        };
        json_reply(200, &json!({ "data": data }))
    });
}

fn merges(fake: &Fake) -> Vec<Value> {
    fake.seen()
        .into_iter()
        .filter(|s| {
            s.body["query"]
                .as_str()
                .is_some_and(|q| q.contains("mergePullRequest"))
        })
        .map(|s| s.body["variables"].clone())
        .collect()
}

#[tokio::test]
async fn lists_the_ready_pr_first_and_says_what_holds_up_each_other() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github(&fake, "CLEAN");
    let (status, body) = api.call("GET", "/api/github/merge-queue", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entries = body["entries"].as_array().unwrap();
    let numbers: Vec<i64> = entries
        .iter()
        .map(|e| e["number"].as_i64().unwrap())
        .collect();
    assert_eq!(numbers, vec![1, 4, 3, 2]);
    assert_eq!(entries[0]["ready"], json!(true));
    assert_eq!(entries[0]["headSha"], json!(HEAD_1));
    // The viewer's default isn't allowed on the repo, so the allowed one is used.
    assert_eq!(entries[0]["mergeMethod"], json!("SQUASH"));
    let labels = |i: usize| -> Vec<String> {
        entries[i]["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["label"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        labels(1),
        vec!["1 unsigned commit on a branch that requires signed commits"]
    );
    assert_eq!(labels(2), vec!["Stacked on #1, which hasn't merged"]);
    assert_eq!(entries[2]["stackedOn"], json!(1));
    assert_eq!(labels(3), vec!["Draft"]);
    assert_eq!(body["truncated"], json!(false));
}

#[tokio::test]
async fn holds_back_a_pr_github_says_is_blocked() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github(&fake, "BLOCKED");
    let (_, body) = api.call("GET", "/api/github/merge-queue", None).await;
    let entries = body["entries"].as_array().unwrap();
    assert!(entries.iter().all(|e| e["ready"] == json!(false)));
    let first = entries.iter().find(|e| e["number"] == json!(1)).unwrap();
    assert_eq!(first["blockers"][0]["kind"], json!("blocked_by_rule"));
}

#[tokio::test]
async fn merges_the_ready_pr_pinned_to_its_head_and_stops_at_one_that_isnt_ready() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github(&fake, "CLEAN");
    let (status, body) = api
        .call(
            "POST",
            "/api/github/merge-queue/merge",
            Some(json!({ "prs": [
                { "owner": "o", "repo": "r", "number": 1, "headSha": HEAD_1 },
                { "owner": "o", "repo": "r", "number": 4, "headSha": HEAD_4 },
            ]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["merged"],
        json!([{ "owner": "o", "repo": "r", "number": 1 }])
    );
    assert_eq!(body["stopped"]["number"], json!(4));
    assert_eq!(
        body["stopped"]["reason"],
        json!("1 unsigned commit on a branch that requires signed commits")
    );
    assert_eq!(
        merges(&fake),
        vec![json!({ "id": "PR_node", "method": "SQUASH", "head": HEAD_1 })]
    );
}

#[tokio::test]
async fn refuses_to_merge_a_pr_pushed_to_since_the_page_loaded() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github(&fake, "CLEAN");
    let (status, body) = api
        .call(
            "POST",
            "/api/github/merge-queue/merge",
            Some(json!({ "prs": [
                { "owner": "o", "repo": "r", "number": 1, "headSha": "f".repeat(40) },
            ]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["merged"], json!([]));
    assert_eq!(
        body["stopped"]["reason"],
        json!("It was pushed to since the queue loaded")
    );
    assert!(merges(&fake).is_empty());
}

#[tokio::test]
async fn rejects_an_empty_merge_list_and_a_short_sha_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let (status, _) = api
        .call(
            "POST",
            "/api/github/merge-queue/merge",
            Some(json!({ "prs": [] })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = api
        .call(
            "POST",
            "/api/github/merge-queue/merge",
            Some(json!({ "prs": [{ "owner": "o", "repo": "r", "number": 1, "headSha": "abc" }] })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}
