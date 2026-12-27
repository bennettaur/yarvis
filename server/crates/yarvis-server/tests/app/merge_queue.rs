//! The ready-to-merge queue's routes, against a fake GitHub that answers each
//! GraphQL operation by what it asks for.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::StatusCode;
use serde_json::{Value, json};
use yarvis_server::auth::Scope;

use crate::common::features::{Api, clone_path};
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
/// commit, which holds it back where main requires signatures. GitHub's
/// verdict is `merge_state` until something merges, then `after_merge`.
fn queue_github_with(
    fake: &Fake,
    merge_state: &'static str,
    after_merge: &'static str,
    signed_main: bool,
) {
    queue_github_then(fake, merge_state, after_merge, signed_main, || {});
}

/// [`queue_github_with`], running `on_merge` before GitHub answers a merge.
fn queue_github_then(
    fake: &Fake,
    merge_state: &'static str,
    after_merge: &'static str,
    signed_main: bool,
    on_merge: impl Fn() + Send + Sync + 'static,
) {
    let merged = Arc::new(AtomicBool::new(false));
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
            let rules = if signed_main {
                json!([{ "type": "REQUIRED_SIGNATURES", "parameters": null }])
            } else {
                json!([])
            };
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
                    "rules": { "nodes": rules.clone() },
                    "associatedPullRequests": { "nodes": open }
                }});
            }
            data
        } else if query.contains("mergeStateStatus") {
            let status = if merged.load(Ordering::SeqCst) {
                after_merge
            } else {
                merge_state
            };
            let mut data = json!({});
            for i in 0.. {
                let Some(number) = vars[format!("n{i}")].as_i64() else {
                    break;
                };
                let sha = if number == 1 { HEAD_1 } else { HEAD_4 };
                data[format!("m{i}")] = json!({ "pullRequest": {
                    "mergeStateStatus": status, "headRefOid": sha,
                    "isMergeQueueEnabled": false
                }});
            }
            data
        } else if query.contains("mergePullRequest") {
            merged.store(true, Ordering::SeqCst);
            on_merge();
            json!({})
        } else if query.contains("pullRequest(number:$number){ id }") {
            json!({ "repository": { "pullRequest": { "id": "PR_node" } } })
        } else {
            json!({})
        };
        json_reply(200, &json!({ "data": data }))
    });
}

fn queue_github(fake: &Fake, merge_state: &'static str) {
    queue_github_with(fake, merge_state, merge_state, true);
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

// The user may be allowed to merge past the rules, but not from here.
#[tokio::test]
async fn merge_all_doesnt_merge_a_pr_its_branch_rules_block() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github(&fake, "BLOCKED");
    let body = merge_all(
        &api,
        json!([{ "owner": "o", "repo": "r", "number": 1, "headSha": HEAD_1 }]),
    )
    .await;
    assert_eq!(body["merged"], json!([]));
    assert_eq!(body["stopped"]["reason"], json!("Blocked by a branch rule"));
    assert!(merges(&fake).is_empty());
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

async fn merge_all(api: &Api, prs: Value) -> Value {
    let (status, body) = api
        .call(
            "POST",
            "/api/github/merge-queue/merge",
            Some(json!({ "prs": prs })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn merges_every_ready_pr_in_the_order_given() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github_with(&fake, "CLEAN", "CLEAN", false);
    let body = merge_all(
        &api,
        json!([
            { "owner": "o", "repo": "r", "number": 1, "headSha": HEAD_1 },
            { "owner": "o", "repo": "r", "number": 4, "headSha": HEAD_4 },
        ]),
    )
    .await;
    assert_eq!(body["stopped"], Value::Null);
    let heads: Vec<Value> = merges(&fake).iter().map(|v| v["head"].clone()).collect();
    assert_eq!(heads, vec![json!(HEAD_1), json!(HEAD_4)]);
}

// Landing #1 moves main, so #4 is behind it now. An admin's merge would go
// through anyway, so the run has to ask GitHub again rather than trust the
// verdict it started with.
#[tokio::test]
async fn asks_github_again_after_each_merge_and_stops_at_a_pr_now_behind() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github_with(&fake, "CLEAN", "BEHIND", false);
    let body = merge_all(
        &api,
        json!([
            { "owner": "o", "repo": "r", "number": 1, "headSha": HEAD_1 },
            { "owner": "o", "repo": "r", "number": 4, "headSha": HEAD_4 },
        ]),
    )
    .await;
    assert_eq!(
        body["merged"],
        json!([{ "owner": "o", "repo": "r", "number": 1 }])
    );
    assert_eq!(body["stopped"]["number"], json!(4));
    assert_eq!(
        body["stopped"]["reason"],
        json!("Behind main; update the branch")
    );
    assert_eq!(merges(&fake).len(), 1);
}

#[tokio::test]
async fn refuses_a_pr_that_isnt_one_of_the_users_open_prs() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github(&fake, "CLEAN");
    let body = merge_all(
        &api,
        json!([{ "owner": "someone", "repo": "else", "number": 1, "headSha": HEAD_1 }]),
    )
    .await;
    assert_eq!(
        body["stopped"]["reason"],
        json!("It's no longer one of your open pull requests")
    );
    assert!(merges(&fake).is_empty());
}

#[tokio::test]
async fn rejects_a_pr_named_twice_with_400() {
    let (api, _) = setup(Some("ghp_test")).await;
    let pr = json!({ "owner": "o", "repo": "r", "number": 1, "headSha": HEAD_1 });
    let (status, _) = api
        .call(
            "POST",
            "/api/github/merge-queue/merge",
            Some(json!({ "prs": [pr.clone(), pr] })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// A factory run whose ticket opened `owner/repo#number` and ships it at
/// `shipped`.
pub(crate) async fn add_factory_pr(
    api: &Api,
    (owner, repo, number): (&str, &str, i32),
    status: &str,
    shipped: &str,
) {
    sqlx::query(
        "WITH repo AS (
            INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
            VALUES ($6, $5, $6, 'git@github.com:' || $5 || '/' || $6 || '.git', $4)
            RETURNING id),
         run AS (
            INSERT INTO factory_runs
                (repo_id, source_kind, source_number, source_title, source_body,
                 source_url, status, position)
            SELECT id, 'github_issue', 9, 'Ticket', 'Do it.',
                'https://github.com/' || $5 || '/' || $6 || '/issues/9',
                CASE WHEN $2 = 'pr_open' THEN 'pr_open' ELSE 'building' END, 1
            FROM repo
            RETURNING id, repo_id)
         INSERT INTO factory_tickets (run_id, repo_id, pr_number, status, shipped_head_sha)
         SELECT id, repo_id, $1, $2, $3 FROM run",
    )
    .bind(number)
    .bind(status)
    .bind(shipped)
    .bind(clone_path(api.db(), repo))
    .bind(owner)
    .bind(repo)
    .execute(api.db())
    .await
    .unwrap();
}

/// Puts the ticket [`add_factory_pr`] made back in its first build: its PR is
/// linked to its workspace, but the ticket has no PR number yet.
pub(crate) async fn return_to_first_build(api: &Api) {
    sqlx::query(
        "WITH workspace AS (
            INSERT INTO workspaces (name, slug, root_path)
            VALUES ('Build', 'build', '/tmp/w') RETURNING id),
         linked AS (
            INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path)
            SELECT w.id, t.repo_id, 'b', 'main', '/tmp/w/r'
            FROM workspace w, factory_tickets t
            RETURNING id),
         pr AS (
            INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number)
            SELECT l.id, t.pr_number FROM linked l, factory_tickets t)
         UPDATE factory_tickets
         SET status = 'build', pr_number = NULL, shipped_head_sha = NULL,
             workspace_id = (SELECT id FROM workspace)",
    )
    .execute(api.db())
    .await
    .unwrap();
}

/// Runs `sql` from inside a fake GitHub's answer, which isn't async. Needs a
/// multi-threaded test.
pub(crate) fn run_blocking(db: &sqlx::PgPool, sql: &'static str) {
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current()
            .block_on(sqlx::raw_sql(sql).execute(db))
            .unwrap()
    });
}

fn both_prs() -> Value {
    json!([
        { "owner": "o", "repo": "r", "number": 1, "headSha": HEAD_1 },
        { "owner": "o", "repo": "r", "number": 4, "headSha": HEAD_4 },
    ])
}

#[tokio::test]
async fn stops_at_a_factory_pr_still_in_the_works_or_changed_after_its_review() {
    let other = "f".repeat(40);
    for (status, shipped, why) in [
        ("build", HEAD_1, "still building or reviewing"),
        ("pr_review", HEAD_1, "still building or reviewing"),
        ("pr_open", other.as_str(), "changed after its review"),
    ] {
        let (api, fake) = setup(Some("ghp_test")).await;
        queue_github_with(&fake, "CLEAN", "CLEAN", false);
        add_factory_pr(&api, ("o", "r", 1), status, shipped).await;
        let body = merge_all(&api, both_prs()).await;
        assert_eq!(body["merged"], json!([]), "{status}");
        assert_eq!(body["stopped"]["number"], json!(1), "{status}");
        let reason = body["stopped"]["reason"].as_str().unwrap();
        assert!(reason.contains(why), "{status}: {reason}");
        assert!(merges(&fake).is_empty(), "{status}");
    }
}

#[tokio::test]
async fn says_what_merged_before_a_refused_factory_pr() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github_with(&fake, "CLEAN", "CLEAN", false);
    add_factory_pr(&api, ("o", "r", 4), "pr_review", HEAD_4).await;
    let body = merge_all(&api, both_prs()).await;
    assert_eq!(
        body["merged"],
        json!([{ "owner": "o", "repo": "r", "number": 1 }])
    );
    assert_eq!(body["stopped"]["number"], json!(4));
    assert_eq!(merges(&fake).len(), 1);
}

#[tokio::test]
async fn stops_only_at_the_linked_factory_pr_whose_first_build_isnt_done() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github_with(&fake, "CLEAN", "CLEAN", false);
    add_factory_pr(&api, ("o", "r", 4), "build", HEAD_4).await;
    return_to_first_build(&api).await;
    let body = merge_all(&api, both_prs()).await;
    // The repo's other PR isn't the factory's, so it merges.
    assert_eq!(
        body["merged"],
        json!([{ "owner": "o", "repo": "r", "number": 1 }])
    );
    let reason = body["stopped"]["reason"].as_str().unwrap();
    assert!(reason.contains("still building or reviewing"), "{reason}");
    assert_eq!(merges(&fake).len(), 1);
}

#[tokio::test]
async fn a_pr_from_a_cancelled_first_build_still_needs_the_approve_scope() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github_with(&fake, "CLEAN", "CLEAN", false);
    add_factory_pr(&api, ("o", "r", 1), "build", HEAD_1).await;
    return_to_first_build(&api).await;
    sqlx::query("UPDATE factory_tickets SET status = 'cancelled'")
        .execute(api.db())
        .await
        .unwrap();
    let chat = api.token_with(&[Scope::Read, Scope::Chat]).await;
    let body = json!({ "prs": both_prs() });
    let (_, refused) = api
        .call_as(
            Some(&chat),
            "POST",
            "/api/github/merge-queue/merge",
            Some(body),
        )
        .await;
    assert_eq!(
        refused["stopped"]["reason"],
        json!("merging a factory PR needs a device with the approve scope")
    );
    assert!(merges(&fake).is_empty());
    let merged = merge_all(&api, both_prs()).await;
    assert_eq!(merged["stopped"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn checks_each_factory_pr_right_before_its_merge() {
    for (during_first_merge, why) in [
        (
            "UPDATE factory_tickets SET status = 'pr_review'",
            "still building or reviewing",
        ),
        (
            "ALTER TABLE factory_tickets RENAME TO unreadable",
            "couldn't check whether the factory is done with it",
        ),
    ] {
        let (api, fake) = setup(Some("ghp_test")).await;
        add_factory_pr(&api, ("o", "r", 4), "pr_open", HEAD_4).await;
        let db = api.db().clone();
        queue_github_then(&fake, "CLEAN", "CLEAN", false, move || {
            run_blocking(&db, during_first_merge)
        });
        let body = merge_all(&api, both_prs()).await;
        assert_eq!(
            body["merged"],
            json!([{ "owner": "o", "repo": "r", "number": 1 }])
        );
        let reason = body["stopped"]["reason"].as_str().unwrap();
        assert!(reason.contains(why), "{reason}");
        assert_eq!(merges(&fake).len(), 1);
    }
}

#[tokio::test]
async fn merges_a_factory_pr_at_the_commit_its_review_read() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github_with(&fake, "CLEAN", "CLEAN", false);
    add_factory_pr(&api, ("o", "r", 1), "pr_open", HEAD_1).await;
    let body = merge_all(&api, both_prs()).await;
    assert_eq!(body["stopped"], Value::Null);
    assert_eq!(merges(&fake).len(), 2);
}

#[tokio::test]
async fn merging_a_queued_factory_pr_needs_the_approve_scope() {
    let (api, fake) = setup(Some("ghp_test")).await;
    queue_github_with(&fake, "CLEAN", "CLEAN", false);
    add_factory_pr(&api, ("o", "r", 4), "pr_open", HEAD_4).await;
    let chat = api.token_with(&[Scope::Read, Scope::Chat]).await;
    let (status, body) = api
        .call_as(
            Some(&chat),
            "POST",
            "/api/github/merge-queue/merge",
            Some(json!({ "prs": both_prs() })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // A PR no factory run opened is the chat device's to merge.
    assert_eq!(
        body["merged"],
        json!([{ "owner": "o", "repo": "r", "number": 1 }])
    );
    assert_eq!(
        body["stopped"]["reason"],
        json!("merging a factory PR needs a device with the approve scope")
    );
    assert_eq!(merges(&fake).len(), 1);
}
