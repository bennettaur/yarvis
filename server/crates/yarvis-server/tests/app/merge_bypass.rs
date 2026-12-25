//! Merging a PR past its branch rules, against a fake GitHub, and that no
//! other way of merging does the same.

use std::path::Path;

use axum::http::StatusCode;
use serde_json::{Value, json};
use yarvis_server::auth::Scope;

use crate::github::{Fake, Seen, json_reply, setup};

const HEAD: &str = "1111111111111111111111111111111111111111";
const BYPASS: &str = "/api/github/pr/o/r/7/merge-bypass";
const REVIEW: &str = "Missing required review";
const CHECK: &str = "Required check failing: test";

/// PR #7 waits on a review and a failing check, and the viewer may merge it
/// anyway. `extra` overrides its fields.
fn blocked_github(fake: &Fake, extra: Value) {
    fake.answer(move |seen: &Seen| {
        let query = seen.body["query"].as_str().unwrap_or("");
        let data = if query.contains("isRequired") {
            let mut pr = json!({
                "state": "OPEN", "isDraft": false, "mergeable": "MERGEABLE",
                "mergeStateStatus": "BLOCKED", "isMergeQueueEnabled": false,
                "viewerCanMergeAsAdmin": true, "headRefOid": HEAD, "baseRefName": "main",
                "reviewDecision": "REVIEW_REQUIRED",
                "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": { "nodes": [
                    { "__typename": "CheckRun", "name": "test", "status": "COMPLETED",
                      "conclusion": "FAILURE", "isRequired": true }
                ]}}}}]},
                "baseRef": { "branchProtectionRule": null, "rules": { "nodes": [] } }
            });
            for (key, value) in extra.as_object().unwrap() {
                pr[key] = value.clone();
            }
            json!({ "repository": { "squashMergeAllowed": true, "pullRequest": pr } })
        } else if query.contains("pullRequest(number:$number){ id }") {
            json!({ "repository": { "pullRequest": { "id": "PR_node" } } })
        } else {
            json!({})
        };
        json_reply(200, &json!({ "data": data }))
    });
}

/// The variables of each mutation of this name that GitHub was sent.
fn sent(fake: &Fake, mutation: &str) -> Vec<Value> {
    fake.seen()
        .into_iter()
        .filter(|s| {
            s.body["query"]
                .as_str()
                .is_some_and(|q| q.contains(mutation))
        })
        .map(|s| s.body["variables"].clone())
        .collect()
}

fn merge_body(rules: &[&str]) -> Option<Value> {
    Some(json!({ "method": "SQUASH", "headSha": HEAD, "baseRef": "main", "rules": rules }))
}

#[tokio::test]
async fn names_the_rules_then_merges_pinned_to_the_head_once_they_are_confirmed() {
    let (api, fake) = setup(Some("ghp_test")).await;
    blocked_github(&fake, json!({}));
    let (status, offer) = api.call("GET", BYPASS, None).await;
    assert_eq!(status, StatusCode::OK, "{offer}");
    assert_eq!(
        offer,
        json!({
            "headSha": HEAD, "baseRef": "main", "mergeMethods": ["SQUASH"],
            "rules": [REVIEW, CHECK]
        })
    );
    assert!(sent(&fake, "mergePullRequest").is_empty());

    let (status, body) = api.call("POST", BYPASS, merge_body(&[REVIEW, CHECK])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        sent(&fake, "mergePullRequest"),
        [json!({ "id": "PR_node", "method": "SQUASH", "head": HEAD })]
    );
    let payload: Value = sqlx::query_scalar("SELECT payload FROM events WHERE type = 'pr.merged'")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(payload["pastBranchRules"], json!(true));
}

#[tokio::test]
async fn refuses_a_merge_that_would_skip_a_rule_the_user_wasnt_shown() {
    let (api, fake) = setup(Some("ghp_test")).await;
    blocked_github(&fake, json!({}));
    let (status, body) = api.call("POST", BYPASS, merge_body(&[REVIEW])).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains(CHECK), "{body}");
    assert!(sent(&fake, "mergePullRequest").is_empty());
}

#[tokio::test]
async fn refuses_a_pr_pushed_to_since_and_one_github_doesnt_offer_a_bypass_for() {
    for extra in [
        json!({ "headRefOid": "2".repeat(40) }),
        json!({ "baseRefName": "release" }),
        json!({ "viewerCanMergeAsAdmin": false }),
        json!({ "mergeable": "CONFLICTING", "mergeStateStatus": "DIRTY" }),
        json!({ "mergeStateStatus": "CLEAN" }),
    ] {
        let (api, fake) = setup(Some("ghp_test")).await;
        blocked_github(&fake, extra.clone());
        let (status, body) = api.call("POST", BYPASS, merge_body(&[REVIEW, CHECK])).await;
        assert_eq!(status, StatusCode::CONFLICT, "{extra}: {body}");
        assert!(sent(&fake, "mergePullRequest").is_empty(), "{extra}");
    }
}

#[tokio::test]
async fn rejects_a_body_without_a_full_sha_or_the_rules_with_400() {
    let (api, fake) = setup(Some("ghp_test")).await;
    for body in [
        json!({ "method": "SQUASH", "headSha": "main", "baseRef": "main", "rules": [] }),
        json!({ "method": "SQUASH", "headSha": HEAD, "baseRef": "main" }),
        json!({ "method": "SQUASH", "headSha": HEAD, "rules": [] }),
    ] {
        let (status, _) = api.call("POST", BYPASS, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    assert!(fake.seen().is_empty());
}

#[tokio::test]
async fn needs_a_device_with_the_approve_scope() {
    let (api, fake) = setup(Some("ghp_test")).await;
    blocked_github(&fake, json!({}));
    let token = api.token_with(&[Scope::Read, Scope::Chat]).await;
    let (status, _) = api
        .call_as(Some(&token), "POST", BYPASS, merge_body(&[REVIEW, CHECK]))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(fake.seen().is_empty());
}

// GitHub merges past the rules without being asked to when the viewer may, so
// the ordinary merge has to refuse by itself.
#[tokio::test]
async fn the_ordinary_merge_refuses_a_pr_its_branch_rules_block() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let merge = Some(json!({ "method": "SQUASH", "headSha": HEAD }));
    for extra in [
        json!({}),
        json!({ "mergeStateStatus": "BEHIND" }),
        // A bypass isn't offered for these, and GitHub would still skip the rules.
        json!({ "isMergeQueueEnabled": true }),
        json!({ "isMergeQueueEnabled": true, "mergeStateStatus": "CLEAN" }),
        json!({ "mergeable": "UNKNOWN" }),
        json!({ "mergeable": "UNKNOWN", "mergeStateStatus": "UNKNOWN" }),
        json!({ "mergeStateStatus": null }),
        json!({ "isMergeQueueEnabled": null, "mergeStateStatus": "CLEAN" }),
        json!({ "viewerCanMergeAsAdmin": null }),
    ] {
        blocked_github(&fake, extra.clone());
        let (status, body) = api
            .call("POST", "/api/github/pr/o/r/7/merge", merge.clone())
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{extra}: {body}");
        assert!(sent(&fake, "mergePullRequest").is_empty(), "{extra}");
    }

    blocked_github(&fake, json!({ "mergeStateStatus": "CLEAN" }));
    let (status, body) = api.call("POST", "/api/github/pr/o/r/7/merge", merge).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(sent(&fake, "mergePullRequest").len(), 1);
}

#[tokio::test]
async fn auto_merge_waits_for_the_rules_instead_of_skipping_them() {
    let (api, fake) = setup(Some("ghp_test")).await;
    blocked_github(&fake, json!({}));
    let (status, body) = api
        .call(
            "POST",
            "/api/github/pr/o/r/7/auto-merge",
            Some(json!({ "method": "SQUASH", "headSha": HEAD })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(sent(&fake, "mergePullRequest").is_empty());
    assert_eq!(sent(&fake, "enablePullRequestAutoMerge").len(), 1);
}

/// Every source file under `dir` that contains one of `names`.
fn files_naming(names: &[&str], dir: &Path, root: &Path, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_naming(names, &path, root, found);
        } else if let Ok(text) = std::fs::read_to_string(&path)
            && names.iter().any(|name| text.contains(name))
        {
            let relative = path.strip_prefix(root).unwrap();
            found.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    found.sort();
}

// "Merge all" refusing a blocked PR is covered in `merge_queue.rs`. This one
// keeps agent tools, heads-down passes and jobs away from the bypass.
#[test]
fn only_the_users_route_reaches_the_bypass() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    let names = ["merge_bypass", "merge-bypass", "merge_past_rules"];
    files_naming(&names, &root, &root, &mut found);
    assert_eq!(
        found,
        [
            "features/github/merge_bypass.rs",
            "features/github/mod.rs",
            "features/github/routes.rs",
            "features/scopes.rs",
        ]
    );
}

// Any direct merge can skip the rules, so a new caller has to check that the
// PR isn't blocked before it is added here.
#[test]
fn nothing_else_sends_github_a_merge() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    let names = [".merge_pull_request(", ".merge_pull_request_with_message("];
    files_naming(&names, &root, &root, &mut found);
    assert_eq!(
        found,
        [
            "features/factory/app_identity/approve.rs",
            // Merges only a PR GitHub reports as `CLEAN`.
            "features/factory/auto_merge.rs",
            "features/github/routes.rs",
            "features/signed_approvals/mod.rs",
        ]
    );
}
