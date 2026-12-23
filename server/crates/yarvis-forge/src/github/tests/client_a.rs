#![allow(unused_imports)]

use serde_json::{Value, json};

use crate::github::client::{GithubClient, PrNumberRef};
use crate::github::shapes::{
    summarize_check_items, summarize_checks, summarize_review_decision, to_pr_detail,
};
use crate::github::test_support::*;
use crate::types::pr::{MergeMethod, PrSummary};

fn jv<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap()
}

#[test]
fn aggregates_check_run_states() {
    let s = summarize_checks(&[
        json!({ "status": "completed", "conclusion": "success" }),
        json!({ "status": "completed", "conclusion": "failure" }),
        json!({ "status": "in_progress" }),
        json!({ "status": "completed", "conclusion": "skipped" }),
    ]);
    assert_eq!(
        jv(&s),
        json!({ "total": 4, "success": 2, "failure": 1, "pending": 1 })
    );
}

#[test]
fn counts_only_each_reviewers_latest_verdict_blocking_over_approving() {
    let review = |state: &str, login: &str| json!({ "state": state, "user": { "login": login }, "author_association": "MEMBER" });
    let reviews = vec![
        review("APPROVED", "ada"),
        review("COMMENTED", "grace"),
        review("CHANGES_REQUESTED", "grace"),
        review("APPROVED", "grace"),
    ];
    assert_eq!(jv(&summarize_review_decision(&reviews)), json!("approved"));
    assert_eq!(
        jv(&summarize_review_decision(&reviews[..3])),
        json!("changes_requested")
    );
    assert_eq!(
        jv(&summarize_review_decision(&[review("COMMENTED", "ada")])),
        json!("review_required")
    );
    // A push that dismisses the approval takes the verdict with it.
    assert_eq!(
        jv(&summarize_review_decision(&[
            review("APPROVED", "ada"),
            review("DISMISSED", "ada")
        ])),
        json!("review_required")
    );
}

// Anyone who can see a repo can approve a PR there; only someone who could
// merge it themselves should be able to turn the workspace badge green.
#[test]
fn ignores_approvals_from_outside_the_project() {
    let with = |association: &str| json!({ "state": "APPROVED", "user": { "login": "drive-by" }, "author_association": association });
    assert_eq!(
        jv(&summarize_review_decision(&[with("NONE")])),
        json!("review_required")
    );
    assert_eq!(
        jv(&summarize_review_decision(&[with("CONTRIBUTOR")])),
        json!("review_required")
    );
    assert_eq!(
        jv(&summarize_review_decision(&[with("COLLABORATOR")])),
        json!("approved")
    );
}

#[tokio::test]
async fn maps_pr_search_items_and_drops_non_pr_issues() {
    let gh = fake_fetch(vec![(
        "/search/issues",
        json!({
            "items": [
                {
                    "number": 1,
                    "title": "Fix bug",
                    "html_url": "https://github.com/o/r/pull/1",
                    "repository_url": "https://api.github.com/repos/o/r",
                    "user": { "login": "me" },
                    "state": "open",
                    "created_at": "2025-12-30",
                    "updated_at": "2026-01-01",
                    "pull_request": {},
                },
                {
                    "number": 2,
                    "title": "Just an issue",
                    "html_url": "https://github.com/o/r/issues/2",
                    "repository_url": "https://api.github.com/repos/o/r",
                    "state": "open",
                },
            ]
        }),
    )]);
    let prs = gh.search("is:pr").await.unwrap();
    assert_eq!(prs.len(), 1);
    let pr = jv(&prs[0]);
    for (k, v) in [
        ("number", json!(1)),
        ("owner", json!("o")),
        ("repo", json!("r")),
        ("author", json!("me")),
        ("createdAt", json!("2025-12-30")),
        ("updatedAt", json!("2026-01-01")),
    ] {
        assert_eq!(pr[k], v, "field {k}");
    }
}

mod lookup_branches {
    use super::*;

    fn summary(number: i64) -> PrSummary {
        serde_json::from_value(json!({
            "number": number,
            "title": format!("PR {number}"),
            "url": format!("https://github.com/o/r/pull/{number}"),
            "owner": "o",
            "repo": "r",
            "author": "me",
            "draft": false,
            "state": "open",
            "createdAt": "",
            "updatedAt": "",
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn adds_each_prs_base_and_head_branch_leaving_unresolved_prs_as_they_were() {
        let gh = fake_fetch(vec![(
            "/graphql",
            json!({ "data": {
                "pr0": { "pullRequest": { "baseRefName": "main", "headRefName": "one" } },
                "pr1": null,
            } }),
        )]);
        let prs = gh.lookup_branches(vec![summary(1), summary(2)]).await;
        assert_eq!(prs[0].number, 1);
        assert_eq!(prs[0].base_ref.as_deref(), Some("main"));
        assert_eq!(prs[0].head_ref.as_deref(), Some("one"));
        assert_eq!(prs[1], summary(2));
    }

    #[tokio::test]
    async fn leaves_a_fork_prs_head_branch_unset() {
        let gh = fake_fetch(vec![(
            "/graphql",
            json!({ "data": { "pr0": { "pullRequest": {
                "baseRefName": "main", "headRefName": "main", "isCrossRepository": true,
            } } } }),
        )]);
        let prs = gh.lookup_branches(vec![summary(1)]).await;
        assert_eq!(prs[0].base_ref.as_deref(), Some("main"));
        assert_eq!(prs[0].head_ref, None);
    }

    #[tokio::test]
    async fn keeps_the_branches_it_resolved_when_the_response_also_carries_errors() {
        let gh = fake_fetch(vec![(
            "/graphql",
            json!({
                "data": {
                    "pr0": { "pullRequest": { "baseRefName": "main", "headRefName": "one" } },
                    "pr1": null,
                },
                "errors": [{ "message": "Could not resolve to a Repository" }],
            }),
        )]);
        let prs = gh.lookup_branches(vec![summary(1), summary(2)]).await;
        assert_eq!(prs[0].base_ref.as_deref(), Some("main"));
        assert_eq!(prs[0].head_ref.as_deref(), Some("one"));
        assert_eq!(prs[1], summary(2));
    }

    #[tokio::test]
    async fn returns_the_prs_unchanged_when_the_lookup_fails() {
        let gh = fake_fetch(vec![]);
        assert_eq!(gh.lookup_branches(vec![summary(1)]).await, vec![summary(1)]);
    }
}

#[tokio::test]
async fn combines_mergeability_and_checks_for_pr_status() {
    let gh = fake_fetch(vec![
        (
            "/repos/o/r/pulls/1",
            json!({ "mergeable": true, "mergeable_state": "clean", "head": { "sha": "abc" } }),
        ),
        (
            "/repos/o/r/commits/abc/check-runs",
            json!({ "check_runs": [{ "status": "completed", "conclusion": "success" }] }),
        ),
    ]);
    let st = gh.pr_status("o", "r", 1).await.unwrap();
    assert_eq!(st.mergeable, Some(true));
    assert_eq!(st.mergeable_state, "clean");
    let checks = jv(&st.checks);
    assert_eq!(checks["total"], json!(1));
    assert_eq!(checks["success"], json!(1));
}

#[tokio::test]
async fn counts_legacy_commit_statuses_alongside_check_runs() {
    let gh = fake_fetch(vec![
        (
            "/repos/o/r/pulls/1",
            json!({ "state": "open", "head": { "sha": "abc" } }),
        ),
        (
            "/repos/o/r/commits/abc/check-runs",
            json!({ "check_runs": [{ "status": "completed", "conclusion": "success" }] }),
        ),
        (
            "/repos/o/r/commits/abc/status",
            json!({
                "state": "failure",
                "statuses": [
                    { "context": "ci/jenkins", "state": "failure" },
                    { "context": "ci/lint", "state": "error" },
                    { "context": "ci/deploy", "state": "pending" },
                    { "context": "ci/unit", "state": "success" },
                ],
            }),
        ),
    ]);
    let st = gh.pr_status("o", "r", 1).await.unwrap();
    assert_eq!(
        jv(&st.checks),
        json!({ "total": 5, "success": 2, "failure": 2, "pending": 1 })
    );
}

#[tokio::test]
async fn keeps_the_check_runs_when_commit_statuses_cant_be_read() {
    // fake_fetch answers 404 for the unrouted status endpoint.
    let gh = fake_fetch(vec![
        (
            "/repos/o/r/pulls/1",
            json!({ "state": "open", "head": { "sha": "abc" } }),
        ),
        (
            "/repos/o/r/commits/abc/check-runs",
            json!({ "check_runs": [{ "status": "in_progress", "conclusion": null }] }),
        ),
    ]);
    let st = gh.pr_status("o", "r", 1).await.unwrap();
    assert_eq!(
        jv(&st.checks),
        json!({ "total": 1, "success": 0, "failure": 0, "pending": 1 })
    );
}

#[test]
fn reads_the_prs_conversation_comments_and_says_when_there_are_more() {
    let base =
        json!({ "number": 5, "title": "t", "state": "OPEN", "reviewThreads": { "nodes": [] } });
    let mut with_comments = base.clone();
    with_comments["comments"] = json!({
        "totalCount": 5,
        "nodes": [
            null,
            {
                "id": "IC_1",
                "author": { "login": "rev" },
                "body": "Looks good overall",
                "createdAt": "2026-01-02T00:00:00Z",
                "url": "https://github.com/o/r/pull/5#issuecomment-1",
            },
            { "id": "IC_2", "author": null, "body": "+1", "createdAt": "2026-01-03T00:00:00Z" },
        ],
    });
    let detail = to_pr_detail(&with_comments, None, None);
    // `url: undefined` in the TypeScript expectation is an absent key here.
    assert_eq!(
        jv(&detail.conversation),
        json!([
            {
                "id": "IC_1",
                "author": "rev",
                "body": "Looks good overall",
                "createdAt": "2026-01-02T00:00:00Z",
                "url": "https://github.com/o/r/pull/5#issuecomment-1",
            },
            {
                "id": "IC_2",
                "author": "ghost",
                "body": "+1",
                "createdAt": "2026-01-03T00:00:00Z",
            },
        ])
    );
    assert_eq!(detail.conversation_truncated, Some(true));
    assert_eq!(jv(&to_pr_detail(&base, None, None).conversation), json!([]));
}

#[test]
fn marks_comments_a_bot_wrote_in_threads_and_in_the_conversation() {
    let detail = to_pr_detail(
        &json!({
            "number": 5,
            "title": "t",
            "state": "OPEN",
            "reviewThreads": { "nodes": [{
                "id": "T1",
                "path": "a.ts",
                "comments": { "nodes": [
                    { "id": "C1", "author": { "__typename": "Bot", "login": "semgrep-app" }, "body": "b" },
                    { "id": "C2", "author": { "__typename": "User", "login": "alice" }, "body": "u" },
                ] },
            }] },
            "comments": { "nodes": [
                { "id": "IC1", "author": { "__typename": "Bot", "login": "codecov" }, "body": "c" },
            ] },
        }),
        None,
        None,
    );
    let bots: Vec<Option<bool>> = detail.review_threads[0]
        .comments
        .iter()
        .map(|c| c.is_bot)
        .collect();
    assert_eq!(bots, vec![Some(true), None]);
    assert_eq!(detail.conversation.unwrap()[0].is_bot, Some(true));
}

#[tokio::test]
async fn reads_the_issues_a_pr_closes_in_any_repository_skipping_nodes_it_cant_place() {
    let queries = Recorder::<String>::default();
    let seen = queries.clone();
    let gh = client(move |request| {
        seen.push(
            body_json(&request)["query"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        );
        ok_json(
            &json!({ "data": { "repository": { "pullRequest": { "closingIssuesReferences": {
            "nodes": [
                { "number": 3, "repository": { "nameWithOwner": "o/r" } },
                { "number": 9, "repository": { "nameWithOwner": "other/repo" } },
                { "number": 4, "repository": null },
                null,
            ],
        } } } } }),
        )
    });
    let refs = gh.pr_closing_issues("o", "r", 12).await.unwrap();
    assert_eq!(
        refs,
        vec![
            PrNumberRef {
                owner: "o".into(),
                repo: "r".into(),
                number: 3
            },
            PrNumberRef {
                owner: "other".into(),
                repo: "repo".into(),
                number: 9
            },
        ]
    );
    assert!(queries.all()[0].contains("closingIssuesReferences"));
}

#[tokio::test]
async fn reads_a_commits_check_runs_their_annotations_and_the_prs_open_code_scanning_alerts() {
    let asked = Recorder::<String>::default();
    let seen = asked.clone();
    let routes: Vec<(&'static str, Value)> = vec![
        (
            "/repos/o/r/commits/abc/check-runs",
            json!({ "check_runs": [{
                "id": 7,
                "name": "tests",
                "output": { "title": "1 failed", "summary": "s", "annotations_count": 2 },
            }] }),
        ),
        (
            "/repos/o/r/check-runs/7/annotations",
            json!([
                { "path": "a.ts", "start_line": 3, "annotation_level": "failure", "title": "t", "message": "m" },
                { "path": "b.ts", "annotation_level": "bogus", "message": "n" },
            ]),
        ),
        (
            "/repos/o/r/code-scanning/alerts",
            json!([{
                "html_url": "https://github.com/o/r/security/code-scanning/4",
                "tool": { "name": "CodeQL" },
                "rule": {
                    "id": "js/xss",
                    "severity": "error",
                    "security_severity_level": "high",
                    "description": "XSS",
                },
                "most_recent_instance": {
                    "location": { "path": "src/v.ts", "start_line": 9 },
                    "message": { "text": "Cross-site scripting" },
                },
            }]),
        ),
    ];
    let gh = client(move |request| {
        let path = path_of(&request);
        seen.push(path.clone());
        match routes.iter().find(|(k, _)| path.starts_with(k)) {
            Some((_, body)) => ok_json(body),
            None => response(404, "not found"),
        }
    });

    assert_eq!(
        jv(&gh.commit_check_runs("o", "r", "abc").await.unwrap()),
        json!([{ "id": 7, "name": "tests", "title": "1 failed", "summary": "s", "annotationsCount": 2 }])
    );
    assert_eq!(
        jv(&gh.check_run_annotations("o", "r", 7).await.unwrap()),
        json!([
            { "path": "a.ts", "line": 3, "level": "failure", "title": "t", "message": "m" },
            { "path": "b.ts", "line": null, "level": "notice", "title": null, "message": "n" },
        ])
    );
    assert_eq!(
        jv(&gh.pr_code_scanning_alerts("o", "r", 12).await.unwrap()),
        json!([{
            "tool": "CodeQL",
            "rule": "js/xss",
            "severity": "high",
            "description": "XSS",
            "path": "src/v.ts",
            "line": 9,
            "message": "Cross-site scripting",
            "url": "https://github.com/o/r/security/code-scanning/4",
        }])
    );
    // Scanners analyse a PR at its merge ref.
    assert!(
        asked
            .all()
            .last()
            .unwrap()
            .contains("ref=refs%2Fpull%2F12%2Fmerge&state=open")
    );
}

#[test]
fn normalizes_check_run_and_status_context_into_a_flat_check_list() {
    let detail = to_pr_detail(
        &json!({
            "number": 5,
            "title": "Add feature",
            "body": "## Summary\nDoes a thing.",
            "state": "OPEN",
            "isDraft": false,
            "additions": 10,
            "deletions": 2,
            "mergeable": "MERGEABLE",
            "author": { "login": "me" },
            "baseRefName": "main",
            "headRefName": "feature",
            "reviewThreads": { "nodes": [{
                "isResolved": false,
                "path": "src/a.ts",
                "line": 12,
                "comments": { "nodes": [
                    { "author": { "login": "rev" }, "body": "nit", "createdAt": "2026-01-01" },
                ] },
            }] },
            "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": { "nodes": [
                {
                    "__typename": "CheckRun",
                    "databaseId": 41,
                    "name": "build",
                    "status": "COMPLETED",
                    "conclusion": "SUCCESS",
                    "detailsUrl": "https://ci/build",
                },
                {
                    "__typename": "StatusContext",
                    "context": "legacy",
                    "state": "FAILURE",
                    "targetUrl": "https://ci/legacy",
                },
            ] } } } }] },
        }),
        None,
        None,
    );

    let d = jv(&detail);
    for (k, v) in [
        ("number", json!(5)),
        ("author", json!("me")),
        ("baseRef", json!("main")),
        ("headRef", json!("feature")),
        ("mergeable", json!("MERGEABLE")),
    ] {
        assert_eq!(d[k], v, "field {k}");
    }
    assert_eq!(
        jv(&detail.checks),
        json!([
            {
                "name": "build",
                "status": "COMPLETED",
                "conclusion": "SUCCESS",
                "url": "https://ci/build",
                "checkRunId": 41,
            },
            { "name": "legacy", "status": "COMPLETED", "conclusion": "FAILURE", "url": "https://ci/legacy" },
        ])
    );
    let thread = jv(&detail.review_threads[0]);
    assert_eq!(thread["path"], json!("src/a.ts"));
    assert_eq!(thread["line"], json!(12));
    assert_eq!(thread["isResolved"], json!(false));
    let comment = &detail.review_threads[0].comments[0];
    assert_eq!(comment.author, "rev");
    assert_eq!(comment.body, "nit");
}

#[tokio::test]
async fn fetches_pr_detail_over_graphql() {
    let gh = fake_fetch(vec![(
        "/graphql",
        json!({ "data": {
            "repository": { "pullRequest": {
                "number": 9,
                "title": "T",
                "body": "b",
                "state": "OPEN",
                "isDraft": true,
                "additions": 1,
                "deletions": 0,
                "mergeable": "UNKNOWN",
                "author": { "login": "me" },
                "baseRefName": "main",
                "headRefName": "f",
                "reviewThreads": { "nodes": [] },
                "commits": { "nodes": [] },
                "latestOpinionatedReviews": { "nodes": [{ "author": { "login": "me" }, "state": "APPROVED" }] },
            } },
            "viewer": { "login": "me" },
        } }),
    )]);
    let detail = gh.pr_detail("o", "r", 9).await.unwrap();
    assert_eq!(detail.number, 9);
    assert!(detail.draft);
    assert!(detail.checks.is_empty());
    assert_eq!(jv(&detail.viewer_review), json!("approved"));
    assert_eq!(detail.checks_unavailable, None);
}

// A fine-grained PAT cannot be granted the Checks permission, so GitHub nulls
// every CheckRun in the rollup and reports each one as FORBIDDEN.
fn forbidden_check(i: i64) -> Value {
    json!({
        "type": "FORBIDDEN",
        "path": [
            "repository", "pullRequest", "commits", "nodes", 0, "commit",
            "statusCheckRollup", "contexts", "nodes", i,
        ],
        "message": "Resource not accessible by personal access token",
    })
}

fn detail_payload(contexts: Vec<Value>) -> Value {
    json!({ "repository": { "pullRequest": {
        "number": 9,
        "title": "T",
        "state": "OPEN",
        "isDraft": false,
        "mergeable": "MERGEABLE",
        "author": { "login": "me" },
        "reviewThreads": { "nodes": [] },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": { "nodes": contexts } } } }] },
    } } })
}

#[tokio::test]
async fn loads_pr_detail_when_the_token_may_not_read_its_checks_and_says_so() {
    let gh = fake_fetch(vec![(
        "/graphql",
        json!({
            "data": detail_payload(vec![
                Value::Null,
                json!({ "__typename": "StatusContext", "context": "ci/legacy", "state": "SUCCESS", "targetUrl": null }),
                Value::Null,
            ]),
            "errors": [forbidden_check(0), forbidden_check(2)],
        }),
    )]);
    let detail = gh.pr_detail("o", "r", 9).await.unwrap();
    assert_eq!(detail.title, "T");
    assert_eq!(detail.checks_unavailable, Some(true));
    // What the token could read is still shown.
    assert_eq!(
        jv(&detail.checks),
        json!([{ "name": "ci/legacy", "status": "COMPLETED", "conclusion": "SUCCESS", "url": null }])
    );
}

#[tokio::test]
async fn still_fails_pr_detail_on_an_error_outside_the_checks() {
    let gh = fake_fetch(vec![(
        "/graphql",
        json!({
            "data": detail_payload(vec![Value::Null]),
            "errors": [
                forbidden_check(0),
                { "type": "FORBIDDEN", "path": ["repository", "pullRequest", "reviewThreads"], "message": "no" },
            ],
        }),
    )]);
    let err = gh.pr_detail("o", "r", 9).await.unwrap_err();
    assert!(err.to_string().contains("github graphql"), "{err}");
}

#[test]
fn reads_merge_methods_and_auto_merge_state_from_the_detail_payload() {
    let detail = to_pr_detail(
        &json!({
            "number": 5,
            "title": "t",
            "state": "OPEN",
            "isDraft": false,
            "mergeable": "MERGEABLE",
            "autoMergeRequest": { "enabledAt": "2026-01-01" },
            "viewerCanEnableAutoMerge": false,
            "viewerCanDisableAutoMerge": true,
            "author": { "login": "me" },
            "reviewThreads": { "nodes": [] },
            "commits": { "nodes": [] },
        }),
        Some(
            &json!({ "mergeCommitAllowed": false, "squashMergeAllowed": true, "rebaseMergeAllowed": true }),
        ),
        None,
    );
    assert_eq!(jv(&detail.merge_methods), json!(["SQUASH", "REBASE"]));
    assert!(detail.auto_merge_enabled);
    assert!(!detail.can_enable_auto_merge);
    assert!(detail.can_disable_auto_merge);
}

#[test]
fn merges_review_requests_and_latest_reviews_into_one_reviewer_list() {
    let detail = to_pr_detail(
        &json!({
            "number": 1,
            "state": "OPEN",
            "author": { "login": "me" },
            "reviewThreads": { "nodes": [] },
            "commits": { "nodes": [] },
            "reviewRequests": { "nodes": [
                { "requestedReviewer": { "__typename": "User", "login": "alice" } },
                { "requestedReviewer": { "__typename": "Team", "combinedSlug": "org/frontend" } },
            ] },
            "latestReviews": { "nodes": [
                { "author": { "login": "bob" }, "state": "APPROVED", "authorAssociation": "NONE" },
                { "author": { "login": "carol" }, "state": "CHANGES_REQUESTED", "authorAssociation": "COLLABORATOR" },
                // A re-requested user who previously commented should surface as
                // pending: the outstanding request wins over the historical review.
                { "author": { "login": "alice" }, "state": "COMMENTED" },
            ] },
        }),
        None,
        None,
    );

    assert_eq!(
        jv(&detail.reviewers),
        json!([
            { "login": "bob", "state": "approved", "isRequested": false, "isTeam": false, "trusted": false },
            { "login": "carol", "state": "changes_requested", "isRequested": false, "isTeam": false, "trusted": true },
            // The earlier review is kept, so a standing request for changes isn't lost.
            {
                "login": "alice",
                "state": "pending",
                "isRequested": true,
                "isTeam": false,
                "previousState": "commented",
                "trusted": false,
            },
            { "login": "org/frontend", "state": "pending", "isRequested": true, "isTeam": true },
        ])
    );
}

#[test]
fn keeps_a_reviewers_changes_request_when_their_latest_review_is_only_a_comment() {
    let detail = to_pr_detail(
        &json!({
            "number": 1,
            "state": "OPEN",
            "author": { "login": "me" },
            "reviewThreads": { "nodes": [] },
            "commits": { "nodes": [] },
            // Carol asked for changes, then replied in a thread; Bob only commented.
            "latestReviews": { "nodes": [
                { "author": { "login": "carol" }, "state": "COMMENTED", "authorAssociation": "MEMBER" },
                { "author": { "login": "bob" }, "state": "COMMENTED", "authorAssociation": "NONE" },
            ] },
            "latestOpinionatedReviews": { "nodes": [
                { "author": { "login": "carol" }, "state": "CHANGES_REQUESTED", "authorAssociation": "MEMBER" },
            ] },
        }),
        None,
        None,
    );
    assert_eq!(
        jv(&detail.reviewers),
        json!([
            { "login": "carol", "state": "changes_requested", "isRequested": false, "isTeam": false, "trusted": true },
            { "login": "bob", "state": "commented", "isRequested": false, "isTeam": false, "trusted": false },
        ])
    );
}

#[test]
fn reads_the_viewers_own_standing_verdict() {
    let pr = json!({
        "number": 1,
        "state": "OPEN",
        "author": { "login": "author" },
        "reviewThreads": { "nodes": [] },
        "commits": { "nodes": [] },
        "reviewRequests": { "nodes": [{ "requestedReviewer": { "__typename": "User", "login": "alice" } }] },
        // Bob approved, then replied to a thread: his latest review is a comment.
        "latestReviews": { "nodes": [{ "author": { "login": "bob" }, "state": "COMMENTED" }] },
        "latestOpinionatedReviews": { "nodes": [
            { "author": { "login": "bob" }, "state": "APPROVED" },
            { "author": { "login": "alice" }, "state": "APPROVED" },
            { "author": { "login": "carol" }, "state": "CHANGES_REQUESTED" },
        ] },
    });
    let verdict = |viewer: Option<&str>| jv(&to_pr_detail(&pr, None, viewer).viewer_review);
    assert_eq!(verdict(Some("bob")), json!("approved"));
    assert_eq!(verdict(Some("carol")), json!("changes_requested"));
    // Re-requested after approving: a fresh look is expected, so Approve is offered again.
    assert_eq!(verdict(Some("alice")), json!("pending"));
    assert_eq!(verdict(Some("zed")), json!("pending"));
    assert_eq!(verdict(None), Value::Null);
}

#[test]
fn defaults_merge_fields_off_when_no_repository_node_is_supplied() {
    let detail = to_pr_detail(
        &json!({
            "number": 5,
            "state": "OPEN",
            "author": { "login": "me" },
            "reviewThreads": { "nodes": [] },
            "commits": { "nodes": [] },
        }),
        None,
        None,
    );
    assert!(detail.merge_methods.is_empty());
    assert!(!detail.auto_merge_enabled);
    assert!(!detail.can_enable_auto_merge);
    assert!(!detail.can_disable_auto_merge);
}

fn capturing_client(node_id: &'static str) -> (GithubClient, Recorder<Value>) {
    let bodies = Recorder::<Value>::default();
    let seen = bodies.clone();
    let gh = client(move |request| {
        seen.push(body_json(&request));
        ok_json(&json!({ "data": { "repository": { "pullRequest": { "id": node_id } } } }))
    });
    (gh, bodies)
}

#[tokio::test]
async fn merges_a_pr_pinned_to_the_reviewed_head_after_resolving_its_node_id() {
    let (gh, bodies) = capturing_client("PR_node1");
    let head = "a".repeat(40);
    gh.merge_pull_request("o", "r", 3, MergeMethod::Squash, &head)
        .await
        .unwrap();
    // First call resolves the node id; second runs the merge mutation.
    let bodies = bodies.all();
    assert_eq!(bodies.len(), 2);
    let query = bodies[1]["query"].as_str().unwrap();
    assert!(query.contains("mergePullRequest"));
    assert!(query.contains("expectedHeadOid:$head"));
    assert_eq!(
        bodies[1]["variables"],
        json!({ "id": "PR_node1", "method": "SQUASH", "head": head })
    );
}

#[tokio::test]
async fn enables_auto_merge_pinned_to_the_reviewed_head() {
    let (gh, bodies) = capturing_client("PR_node2");
    let head = "e".repeat(40);
    gh.enable_auto_merge("o", "r", 4, MergeMethod::Merge, &head)
        .await
        .unwrap();
    let bodies = bodies.all();
    let query = bodies[1]["query"].as_str().unwrap();
    assert!(query.contains("enablePullRequestAutoMerge"));
    assert!(query.contains("expectedHeadOid:$head"));
    assert_eq!(
        bodies[1]["variables"],
        json!({ "id": "PR_node2", "method": "MERGE", "head": head })
    );
}

fn blocked_pr(extra: Value) -> Value {
    let mut pr = json!({
        "state": "OPEN", "isDraft": false, "mergeable": "MERGEABLE",
        "mergeStateStatus": "BLOCKED", "isMergeQueueEnabled": false,
        "viewerCanMergeAsAdmin": true, "headRefOid": "a".repeat(40), "baseRefName": "main",
    });
    for (key, value) in extra.as_object().unwrap() {
        pr[key] = value.clone();
    }
    pr
}

#[test]
fn offers_a_bypass_only_when_rules_block_the_pr_and_github_says_the_viewer_may_skip_them() {
    let repo = json!({ "squashMergeAllowed": true });
    let offered =
        |extra: Value| to_pr_detail(&blocked_pr(extra), Some(&repo), None).can_bypass_rules;
    assert!(offered(json!({})));
    assert!(offered(json!({ "mergeStateStatus": "BEHIND" })));
    for (why, extra) in [
        (
            "the viewer may not",
            json!({ "viewerCanMergeAsAdmin": false }),
        ),
        (
            "GitHub didn't say",
            json!({ "viewerCanMergeAsAdmin": null }),
        ),
        ("nothing blocks it", json!({ "mergeStateStatus": "CLEAN" })),
        (
            "only an optional check fails",
            json!({ "mergeStateStatus": "UNSTABLE" }),
        ),
        (
            "the state is unknown",
            json!({ "mergeStateStatus": "UNKNOWN" }),
        ),
        ("it conflicts", json!({ "mergeable": "CONFLICTING" })),
        ("it conflicts", json!({ "mergeStateStatus": "DIRTY" })),
        (
            "conflicts are still being checked",
            json!({ "mergeable": "UNKNOWN" }),
        ),
        ("it is a draft", json!({ "isDraft": true })),
        ("it is merged", json!({ "state": "MERGED" })),
        (
            "the base has a merge queue",
            json!({ "isMergeQueueEnabled": true }),
        ),
    ] {
        assert!(!offered(extra), "{why}");
    }
    assert!(!to_pr_detail(&blocked_pr(json!({})), None, None).can_bypass_rules);
}

async fn read_bypass(reply: Value) -> crate::github::MergeBypass {
    client(move |_| ok_json(&reply))
        .merge_bypass("o", "r", 7)
        .await
        .unwrap()
}

#[tokio::test]
async fn reads_the_rules_a_bypass_would_skip_from_rulesets_and_branch_protection() {
    use crate::github::{RequiredCheck, RequiredCheckState::*};
    let run = |name: &str, status: &str, conclusion: Value, required: bool| {
        json!({ "__typename": "CheckRun", "name": name, "status": status,
                "conclusion": conclusion, "isRequired": required })
    };
    let pr = blocked_pr(json!({
        "reviewDecision": "REVIEW_REQUIRED",
        "reviewThreads": { "totalCount": 2, "nodes": [{ "isResolved": true }, { "isResolved": false }] },
        "signatures": { "nodes": [{ "commit": { "signature": null } }] },
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": {
            "pageInfo": { "hasNextPage": false },
            "nodes": [
                run("test", "COMPLETED", json!("SUCCESS"), true),
                run("test", "COMPLETED", json!("FAILURE"), true),
                run("lint", "IN_PROGRESS", Value::Null, true),
                run("optional", "COMPLETED", json!("FAILURE"), false),
                { "__typename": "StatusContext", "context": "deploy", "state": "SUCCESS", "isRequired": true },
            ]
        }}}}]},
        "baseRef": {
            "branchProtectionRule": {
                "requiresStatusChecks": true, "requiredStatusCheckContexts": ["legacy"],
                "requiresCommitSignatures": true
            },
            "rules": { "pageInfo": { "hasNextPage": false }, "nodes": [
                { "type": "PULL_REQUEST", "parameters": {
                    "requireCodeOwnerReview": true, "requiredReviewThreadResolution": true } },
                { "type": "REQUIRED_STATUS_CHECKS", "parameters": {
                    "strictRequiredStatusChecksPolicy": true,
                    "requiredStatusChecks": [{ "context": "test" }, { "context": "audit" }] } },
                { "type": "CODE_SCANNING", "parameters": {} },
                { "type": "DELETION", "parameters": null },
            ]}
        },
    }));
    let bypass = read_bypass(json!({ "data": { "repository": {
        "squashMergeAllowed": true, "pullRequest": pr
    }}}))
    .await;
    assert!(bypass.allowed);
    assert_eq!(bypass.head_sha, "a".repeat(40));
    assert_eq!(bypass.merge_methods, [MergeMethod::Squash]);
    let check = |name: &str, state| RequiredCheck {
        name: name.into(),
        state,
    };
    assert_eq!(
        bypass.required_checks,
        [
            check("audit", Missing),
            check("deploy", Passing),
            check("legacy", Missing),
            check("lint", Pending),
            check("test", Failing),
        ]
    );
    assert!(bypass.requires_code_owner_review && bypass.requires_resolved_threads);
    assert_eq!(bypass.unresolved_threads, 1);
    assert!(bypass.requires_signatures);
    assert_eq!(bypass.unsigned_commits, 1);
    assert_eq!(
        bypass.unjudged_rules,
        ["UP_TO_DATE_BRANCH", "CODE_SCANNING"]
    );
    assert!(!bypass.checks_incomplete && !bypass.rules_incomplete);
}

/// A bypass read with a readable, empty set of checks and rules, `extra`
/// replacing parts of the PR.
async fn read_bypass_with(extra: Value, errors: Value) -> crate::github::MergeBypass {
    let mut pr = blocked_pr(json!({
        "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "contexts": { "nodes": [] } } } }] },
        "baseRef": { "branchProtectionRule": null, "rules": { "nodes": [] } },
    }));
    for (key, value) in extra.as_object().unwrap() {
        pr[key] = value.clone();
    }
    let repo = json!({ "mergeCommitAllowed": true, "squashMergeAllowed": true, "pullRequest": pr });
    read_bypass(json!({ "data": { "repository": repo }, "errors": errors })).await
}

#[tokio::test]
async fn marks_checks_and_rules_it_couldnt_read_in_full_as_incomplete() {
    let checks = |contexts: Value| {
        json!({ "commits": { "nodes": [
            { "commit": { "statusCheckRollup": { "contexts": contexts } } }
        ] } })
    };
    let rules = |rules: Value| json!({ "baseRef": { "rules": rules } });
    let refused = |path: Value| json!([{ "type": "FORBIDDEN", "path": path, "message": "no" }]);
    let rollup = [
        "repository",
        "pullRequest",
        "commits",
        "nodes",
        "0",
        "commit",
        "statusCheckRollup",
    ];
    let protection = [
        "repository",
        "pullRequest",
        "baseRef",
        "branchProtectionRule",
    ];
    let more = json!({ "pageInfo": { "hasNextPage": true }, "nodes": [] });
    for (why, extra, errors, expected) in [
        ("all of it read", json!({}), json!([]), (false, false)),
        (
            "checks refused",
            json!({}),
            refused(json!(rollup)),
            (true, false),
        ),
        (
            "a check left out",
            checks(json!({ "nodes": [null] })),
            json!([]),
            (true, false),
        ),
        (
            "more checks",
            checks(more.clone()),
            json!([]),
            (true, false),
        ),
        (
            "protection refused",
            json!({}),
            refused(json!(protection)),
            (false, true),
        ),
        ("no rules", rules(Value::Null), json!([]), (false, true)),
        (
            "a rule left out",
            rules(json!({ "nodes": [null] })),
            json!([]),
            (false, true),
        ),
        ("more rules", rules(more), json!([]), (false, true)),
    ] {
        let bypass = read_bypass_with(extra, errors).await;
        assert!(bypass.allowed, "{why}");
        assert_eq!(
            (bypass.checks_incomplete, bypass.rules_incomplete),
            expected,
            "{why}"
        );
    }

    let bypass = read_bypass_with(
        json!({
            "reviewThreads": { "totalCount": 101, "nodes": [] },
            "signatures": { "totalCount": 101, "nodes": [] },
        }),
        json!([]),
    )
    .await;
    assert!(bypass.threads_truncated && bypass.commits_truncated);
}

#[tokio::test]
async fn reads_every_classic_branch_protection_setting() {
    let bypass = read_bypass_with(
        json!({ "baseRef": { "rules": { "nodes": [] }, "branchProtectionRule": {
            "requiresCodeOwnerReviews": true, "requiresConversationResolution": true,
            "requiresStatusChecks": true, "requiresStrictStatusChecks": true,
            "requireLastPushApproval": true, "requiresLinearHistory": true,
            "requiresDeployments": true, "lockBranch": true, "restrictsPushes": true,
        } } }),
        json!([]),
    )
    .await;
    assert!(bypass.requires_code_owner_review && bypass.requires_resolved_threads);
    assert_eq!(
        bypass.unjudged_rules,
        [
            "UP_TO_DATE_BRANCH",
            "LAST_PUSH_APPROVAL",
            "REQUIRED_LINEAR_HISTORY",
            "REQUIRED_DEPLOYMENTS",
            "LOCK_BRANCH",
            "UPDATE",
        ]
    );
}

#[tokio::test]
async fn takes_merge_methods_and_named_reviewers_from_a_ruleset() {
    let with = |parameters: Value| {
        read_bypass_with(
            json!({ "baseRef": { "rules": { "nodes": [
                { "type": "PULL_REQUEST", "parameters": parameters }
            ] } } }),
            json!([]),
        )
    };
    let bypass = with(json!({
        "allowedMergeMethods": ["SQUASH", "REBASE"], "requireLastPushApproval": true,
        "requiredReviewers": [{ "__typename": "RequiredReviewerConfiguration" }],
    }))
    .await;
    assert_eq!(bypass.merge_methods, [MergeMethod::Squash]);
    assert_eq!(
        bypass.unjudged_rules,
        ["LAST_PUSH_APPROVAL", "REQUIRED_REVIEWERS"]
    );
    // The rules and the repo leave no way to merge, so there is nothing to offer.
    assert!(
        !with(json!({ "allowedMergeMethods": ["REBASE"] }))
            .await
            .allowed
    );
}

#[tokio::test]
async fn a_branch_known_to_be_behind_isnt_also_listed_as_maybe_behind() {
    let bypass = read_bypass_with(
        json!({ "mergeStateStatus": "BEHIND", "baseRef": { "rules": { "nodes": [
            { "type": "REQUIRED_STATUS_CHECKS",
              "parameters": { "strictRequiredStatusChecksPolicy": true } }
        ] } } }),
        json!([]),
    )
    .await;
    assert!(bypass.behind);
    assert!(bypass.unjudged_rules.is_empty());
}
