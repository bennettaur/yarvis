use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use reqwest::Method;
use serde_json::{Value, json};

use super::*;
use crate::rest::testing::{Fake, fake};

const ORG: &str = "https://dev.azure.com/acme";

type Matcher = Box<dyn Fn(&str) -> bool + Send + Sync>;

struct Route {
    matches: Matcher,
    status: u16,
    body: Value,
}

fn on(matches: impl Fn(&str) -> bool + Send + Sync + 'static, body: Value) -> Route {
    Route {
        matches: Box::new(matches),
        status: 200,
        body,
    }
}

fn containing(part: &'static str, body: Value) -> Route {
    on(move |u| u.contains(part), body)
}

/// A route for the URL whose path ends in `suffix`.
fn ending(suffix: &'static str, body: Value) -> Route {
    on(
        move |u| u.split('?').next().unwrap().ends_with(suffix),
        body,
    )
}

fn any(body: Value) -> Route {
    on(|_| true, body)
}

impl Route {
    fn status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }
}

/// Answers each request with the first matching route.
fn routes(routes: Vec<Route>) -> Arc<Fake> {
    fake(
        move |request| match routes.iter().find(|r| (r.matches)(&request.url)) {
            Some(route) => (route.status, route.body.clone()),
            None => (404, json!("not found")),
        },
    )
}

// A token of its own per client keeps the process-wide viewer cache from
// carrying one test's answer into another.
fn token() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("pat-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn client_at(org: &str, transport: Arc<Fake>) -> AzureDevOpsClient {
    AzureDevOpsClient::with_transport(token(), org, transport).unwrap()
}

fn client(transport: Arc<Fake>) -> AzureDevOpsClient {
    client_at(ORG, transport)
}

fn pr_ref(pr_id: i64) -> AzureRef {
    AzureRef {
        project: "Shop".into(),
        repo: "web".into(),
        pr_id,
    }
}

fn viewer_route(id: &str) -> Route {
    containing(
        "connectionData",
        json!({ "authenticatedUser": { "id": id, "providerDisplayName": "Me" } }),
    )
}

fn reviewer(vote: Option<i64>) -> AzureReviewer {
    AzureReviewer {
        display_name: Some("Alex".into()),
        vote,
        ..Default::default()
    }
}

#[test]
fn maps_each_policy_status() {
    let cases = [
        ("approved", Some(("COMPLETED", Some("SUCCESS")))),
        ("rejected", Some(("COMPLETED", Some("FAILURE")))),
        ("queued", Some(("IN_PROGRESS", None))),
        ("running", Some(("IN_PROGRESS", None))),
        ("notApplicable", None),
    ];
    for (status, expected) in cases {
        let evaluation = serde_json::from_value(json!({
            "status": status,
            "configuration": { "type": { "displayName": "Build" } },
        }))
        .unwrap();
        let item = map_policy_evaluation(&evaluation);
        let got = item
            .as_ref()
            .map(|i| (i.name.as_str(), i.status.as_str(), i.conclusion.as_deref()));
        assert_eq!(got, expected.map(|(s, c)| ("Build", s, c)), "maps {status}");
    }
}

#[test]
fn maps_each_vote_to_a_reviewer_state() {
    use ReviewerState::*;
    for (vote, state, requested) in [
        (Some(10), Approved, false),
        (Some(5), Approved, false),
        (Some(-10), ChangesRequested, false),
        (Some(-5), ChangesRequested, false),
        (Some(0), Pending, true),
        (None, Pending, true),
    ] {
        let mapped = map_reviewer(&reviewer(vote));
        assert_eq!(mapped.state, state, "{vote:?}");
        assert_eq!(mapped.is_requested, requested, "{vote:?}");
        assert_eq!(mapped.login, "Alex");
    }
}

#[test]
fn marks_a_group_reviewer_as_a_team() {
    let group = AzureReviewer {
        display_name: Some("[Shop]\\Web Team".into()),
        is_container: Some(true),
        ..Default::default()
    };
    assert!(map_reviewer(&group).is_team);
    assert!(!map_reviewer(&reviewer(None)).is_team);
}

#[test]
fn trusts_every_reviewer_since_only_project_members_can_review() {
    assert_eq!(map_reviewer(&reviewer(Some(-10))).trusted, Some(true));
}

#[test]
fn lets_one_blocking_vote_outrank_any_number_of_approvals() {
    let votes = [reviewer(Some(10)), reviewer(Some(5)), reviewer(Some(-10))];
    assert_eq!(
        summarize_review_decision(&votes),
        ReviewDecision::ChangesRequested
    );
}

#[test]
fn treats_waiting_for_author_as_blocking() {
    assert_eq!(
        summarize_review_decision(&[reviewer(Some(-5))]),
        ReviewDecision::ChangesRequested
    );
}

#[test]
fn counts_approved_with_suggestions_as_an_approval() {
    assert_eq!(
        summarize_review_decision(&[reviewer(Some(5))]),
        ReviewDecision::Approved
    );
}

#[test]
fn reports_no_votes_as_awaiting_review() {
    assert_eq!(
        summarize_review_decision(&[reviewer(Some(0)), reviewer(None)]),
        ReviewDecision::ReviewRequired
    );
    assert_eq!(
        summarize_review_decision(&[]),
        ReviewDecision::ReviewRequired
    );
}

#[tokio::test]
async fn keeps_build_and_status_policies_and_drops_reviewer_ones() {
    let fake = routes(vec![containing(
        "/policy/evaluations",
        json!({ "value": [
            { "status": "rejected", "configuration": { "type": {
                "id": "0609b952-1397-4640-95ec-e00a01b2c241", "displayName": "Build" } } },
            { "status": "running", "configuration": {
                "type": { "id": "status-type", "displayName": "Status" },
                "settings": { "statusName": "sonar" } } },
            { "status": "rejected", "configuration": { "type": {
                "id": "reviewers-type", "displayName": "Minimum number of reviewers" } } },
        ] }),
    )]);
    let checks = client(fake.clone())
        .pr_ci_checks("Shop", "proj-1", 7)
        .await
        .unwrap();
    assert!(
        fake.requests()[0]
            .url
            .contains("vstfs%3A%2F%2F%2FCodeReview%2FCodeReviewId%2Fproj-1%2F7")
    );
    assert_eq!(
        serde_json::to_value(checks).unwrap(),
        json!([
            { "name": "Build", "status": "COMPLETED", "conclusion": "FAILURE", "url": null },
            { "name": "Status", "status": "IN_PROGRESS", "conclusion": null, "url": null },
        ])
    );
}

#[tokio::test]
async fn asks_nothing_without_a_project_id() {
    let fake = routes(vec![any(json!({ "value": [] }))]);
    let checks = client(fake.clone())
        .pr_ci_checks("Shop", "", 7)
        .await
        .unwrap();
    assert!(checks.is_empty());
    assert_eq!(fake.count(), 0);
}

#[tokio::test]
async fn reads_one_pr_as_a_summary() {
    let fake = routes(vec![containing(
        "/repositories/web/pullRequests/7",
        json!({
            "pullRequestId": 7, "title": "Fix bug", "status": "active", "isDraft": true,
            "creationDate": "2026-06-01", "createdBy": { "displayName": "Them" },
            "repository": { "name": "web", "project": { "name": "Shop", "id": "p1" } },
        }),
    )]);
    let summary = client(fake).pr_summary(&pr_ref(7)).await.unwrap();
    assert_eq!(
        serde_json::to_value(summary).unwrap(),
        json!({
            "prId": 7, "title": "Fix bug", "org": "acme", "project": "Shop", "repo": "web",
            "author": "Them", "draft": true, "status": "active", "createdAt": "2026-06-01",
            "url": format!("{ORG}/Shop/_git/web/pullrequest/7"),
        })
    );
}

#[tokio::test]
async fn maps_pr_search_items_to_summaries() {
    let fake = routes(vec![
        viewer_route("user-1"),
        containing(
            "/_apis/git/pullrequests",
            json!({ "value": [{
                "pullRequestId": 42, "title": "Add feature", "status": "active", "isDraft": false,
                "creationDate": "2026-06-01", "createdBy": { "displayName": "Me" },
                "repository": { "name": "web", "webUrl": "https://dev.azure.com/acme/Shop/_git/web",
                    "project": { "name": "Shop", "id": "p1" } },
            }] }),
        ),
    ]);
    let prs = client(fake).search("mine", None).await.unwrap();
    assert_eq!(prs.len(), 1);
    let pr = &prs[0];
    assert_eq!(
        (pr.pr_id, pr.title.as_str(), pr.org.as_str()),
        (42, "Add feature", "acme")
    );
    assert_eq!(
        (pr.project.as_str(), pr.repo.as_str(), pr.author.as_str()),
        ("Shop", "web", "Me")
    );
    assert!(!pr.draft);
}

#[tokio::test]
async fn derives_the_org_from_a_legacy_org_urls_subdomain() {
    let fake = routes(vec![
        viewer_route("user-1"),
        containing(
            "/_apis/git/pullrequests",
            json!({ "value": [{ "pullRequestId": 1, "status": "active", "repository": { "name": "web" } }] }),
        ),
    ]);
    let prs = client_at("https://myorg.visualstudio.com", fake)
        .search("mine", None)
        .await
        .unwrap();
    assert_eq!(prs[0].org, "myorg");
}

#[tokio::test]
async fn finds_a_pr_by_its_source_branch_scoped_to_the_repo() {
    let fake = routes(vec![containing(
        "/repositories/web/pullrequests",
        json!({ "value": [{
            "pullRequestId": 42, "status": "active", "isDraft": true, "mergeStatus": "succeeded",
            "sourceRefName": "refs/heads/feature/x",
            "repository": { "name": "web", "webUrl": "https://dev.azure.com/acme/Shop/_git/web",
                "project": { "name": "Shop" } },
        }] }),
    )]);
    let prs = client(fake.clone())
        .find_prs_by_branch("Shop", "web", "feature/x", None)
        .await
        .unwrap();
    let url = &fake.requests()[0].url;
    assert!(url.contains("searchCriteria.sourceRefName=refs%2Fheads%2Ffeature%2Fx"));
    assert!(url.contains("searchCriteria.status=all"));
    assert_eq!(
        serde_json::to_value(&prs[0]).unwrap(),
        json!({
            "number": 42, "url": "https://dev.azure.com/acme/Shop/_git/web/pullrequest/42",
            "draft": true, "headBranch": "feature/x", "closedAt": null, "state": "open",
            "headSha": null, "mergeable": "MERGEABLE", "reviewDecision": "review_required",
            "projectId": "",
        })
    );
}

#[tokio::test]
async fn returns_nothing_when_no_pr_exists_for_the_branch() {
    let fake = routes(vec![containing(
        "/repositories/web/pullrequests",
        json!({ "value": [] }),
    )]);
    let prs = client(fake)
        .find_prs_by_branch("Shop", "web", "feature/x", None)
        .await
        .unwrap();
    assert!(prs.is_empty());
}

#[tokio::test]
async fn maps_a_completed_pr_to_merged_state() {
    let fake = routes(vec![containing(
        "/repositories/web/pullrequests",
        json!({ "value": [{ "pullRequestId": 9, "status": "completed",
            "repository": { "name": "web", "project": { "name": "Shop" } } }] }),
    )]);
    let prs = client(fake)
        .find_prs_by_branch("Shop", "web", "b", None)
        .await
        .unwrap();
    assert_eq!(prs[0].state, "merged");
}

#[tokio::test]
async fn qualifies_a_forks_head_branch_with_the_forks_name() {
    let fake = routes(vec![any(json!({ "value": [{ "pullRequestId": 9,
        "sourceRefName": "refs/heads/main", "forkSource": { "repository": { "name": "web-fork" } } }] }))]);
    let prs = client(fake)
        .find_prs_by_branch("Shop", "web", "main", None)
        .await
        .unwrap();
    assert_eq!(prs[0].head_branch, "web-fork:main");
}

#[tokio::test]
async fn searches_by_reviewer_for_the_review_scope() {
    let fake = routes(vec![
        viewer_route("user-1"),
        containing("/_apis/git/pullrequests", json!({ "value": [] })),
    ]);
    client(fake.clone()).search("review", None).await.unwrap();
    assert!(fake.requests()[1].url.contains("reviewerId=user-1"));
}

#[tokio::test]
async fn review_requests_leave_out_the_users_own_prs_and_ones_they_voted_on() {
    let pr = |id: i64, author: &str, vote: i64| {
        json!({ "pullRequestId": id, "createdBy": { "id": author },
            "reviewers": [{ "id": "USER-1", "vote": vote }, { "id": "other", "vote": 10 }] })
    };
    let fake = routes(vec![
        viewer_route("user-1"),
        containing(
            "reviewerId=user-1",
            json!({ "value": [pr(1, "them", 0), pr(2, "them", -5), pr(3, "user-1", 0)] }),
        ),
    ]);
    let prs = client(fake).review_requests().await.unwrap();
    assert_eq!(prs.iter().map(|p| p.pr_id).collect::<Vec<_>>(), [1]);
}

#[tokio::test]
async fn resolves_the_viewer_from_connection_data_without_an_api_version() {
    let fake = routes(vec![viewer_route("user-1")]);
    let viewer = client(fake.clone()).viewer().await.unwrap();
    assert_eq!(
        (viewer.login.as_str(), viewer.id.as_deref()),
        ("Me", Some("user-1"))
    );
    assert!(!fake.requests()[0].url.contains("api-version"));
}

#[tokio::test]
async fn caches_the_viewer_id_across_client_instances_for_the_same_pat() {
    let fake = routes(vec![
        viewer_route("user-1"),
        containing("/_apis/git/pullrequests", json!({ "value": [] })),
    ]);
    let pat = token();
    for scope in ["mine", "review"] {
        AzureDevOpsClient::with_transport(pat.clone(), ORG, fake.clone())
            .unwrap()
            .search(scope, None)
            .await
            .unwrap();
    }
    let lookups = fake
        .requests()
        .iter()
        .filter(|r| r.url.contains("connectionData"))
        .count();
    assert_eq!(lookups, 1);
}

#[tokio::test]
async fn reads_linked_work_item_ids_and_drops_what_isnt_one() {
    let fake = routes(vec![containing(
        "/workitems",
        json!({ "value": [{ "id": "12" }, { "id": 7 }, { "id": "x" }, {}, { "id": "-3" }] }),
    )]);
    let ids = client(fake.clone())
        .pr_work_item_ids(&pr_ref(7))
        .await
        .unwrap();
    assert_eq!(ids, [12, 7]);
    assert!(
        fake.requests()[0]
            .url
            .contains("/repositories/web/pullRequests/7/workitems")
    );
}

#[tokio::test]
async fn builds_pr_detail_with_mapped_checks_and_threads() {
    let fake = routes(vec![
        ending(
            "/pullRequests/7",
            json!({
                "pullRequestId": 7, "title": "Fix", "description": "body", "status": "active",
                "isDraft": false, "createdBy": { "displayName": "Me" },
                "sourceRefName": "refs/heads/feature", "targetRefName": "refs/heads/main",
                "mergeStatus": "succeeded",
                "repository": { "name": "web", "project": { "name": "Shop", "id": "p1" } },
            }),
        ),
        containing(
            "/policy/evaluations",
            json!({ "value": [{ "status": "approved", "configuration": { "type": { "displayName": "Build" } } }] }),
        ),
        containing(
            "/threads",
            json!({ "value": [
                { "status": "active",
                  "threadContext": { "filePath": "/src/app.ts", "rightFileStart": { "line": 12 } },
                  "comments": [{ "author": { "displayName": "Rev" }, "content": "nit",
                      "publishedDate": "2026-06-02", "commentType": "text" }] },
                { "status": "closed", "comments": [{ "commentType": "system", "content": "voted" }] },
            ] }),
        ),
    ]);
    let detail = client(fake.clone()).pr_detail(&pr_ref(7)).await.unwrap();
    assert_eq!(detail.number, 7);
    assert_eq!(
        (detail.base_ref.as_str(), detail.head_ref.as_str()),
        ("main", "feature")
    );
    assert!(!detail.from_fork);
    assert_eq!(detail.mergeable, "MERGEABLE");
    assert!(detail.merge_methods.is_empty());
    assert!(!detail.auto_merge_enabled);
    assert!(!detail.can_enable_auto_merge && !detail.can_disable_auto_merge);
    assert_eq!(
        serde_json::to_value(&detail.checks).unwrap(),
        json!([{ "name": "Build", "status": "COMPLETED", "conclusion": "SUCCESS", "url": null }])
    );
    let policy = fake
        .requests()
        .into_iter()
        .find(|r| r.url.contains("/policy/evaluations"))
        .unwrap();
    assert!(policy.url.contains("api-version=7.1-preview.1"));
    assert_eq!(detail.review_threads.len(), 1);
    let thread = &detail.review_threads[0];
    assert_eq!(thread.path.as_deref(), Some("src/app.ts"));
    assert_eq!(thread.line, Some(12));
    assert!(!thread.is_resolved);
}

#[tokio::test]
async fn reports_the_viewers_own_vote_and_leaves_it_out_when_unresolved() {
    let pr = || {
        ending(
            "/pullRequests/9",
            json!({
                "pullRequestId": 9,
                "repository": { "name": "web", "project": { "name": "Shop", "id": "p1" } },
                "reviewers": [
                    { "id": "user-1", "displayName": "Me", "vote": 10 },
                    { "id": "user-2", "displayName": "Other", "vote": -10 },
                ],
            }),
        )
    };
    let empty = || any(json!({ "value": [] }));
    let resolved = client(routes(vec![viewer_route("user-1"), pr(), empty()]));
    let detail = resolved.pr_detail(&pr_ref(9)).await.unwrap();
    assert_eq!(detail.viewer_review, Some(ReviewerState::Approved));

    let not_reviewer = client(routes(vec![viewer_route("user-3"), pr(), empty()]));
    let detail = not_reviewer.pr_detail(&pr_ref(9)).await.unwrap();
    assert_eq!(detail.viewer_review, Some(ReviewerState::Pending));

    let unresolved = client(routes(vec![
        containing("connectionData", json!({})).status(500),
        pr(),
        empty(),
    ]));
    let detail = unresolved.pr_detail(&pr_ref(9)).await.unwrap();
    assert_eq!(detail.viewer_review, None);
    assert_eq!(detail.reviewers.len(), 2);
}

/// Detail of PR 7 with these fields added, and no checks or threads.
async fn detail_of(mut pr: Value) -> PrDetail {
    pr["pullRequestId"] = json!(7);
    if pr["repository"].is_null() {
        pr["repository"] = json!({ "name": "web", "project": { "name": "Shop", "id": "p1" } });
    }
    let fake = routes(vec![
        ending("/pullRequests/7", pr),
        any(json!({ "value": [] })),
    ]);
    client(fake).pr_detail(&pr_ref(7)).await.unwrap()
}

#[tokio::test]
async fn reports_a_pull_request_raised_from_a_fork() {
    let detail = detail_of(json!({ "forkSource": { "repository": { "name": "web-fork" } } })).await;
    assert!(detail.from_fork);
}

#[tokio::test]
async fn carries_the_head_commit_onto_the_pr_detail() {
    let detail = detail_of(json!({
        "lastMergeSourceCommit": { "commitId": "abc" },
        "lastMergeTargetCommit": { "commitId": "def" },
    }))
    .await;
    assert_eq!(detail.head_sha, "abc");
}

#[tokio::test]
async fn reports_conflicts_on_the_pr_detail() {
    let conflicts = detail_of(json!({ "mergeStatus": "conflicts" })).await;
    assert_eq!(conflicts.mergeable, "CONFLICTING");
    assert!(conflicts.has_conflicts);
    assert!(
        !detail_of(json!({ "mergeStatus": "succeeded" }))
            .await
            .has_conflicts
    );
    assert_eq!(
        detail_of(json!({ "mergeStatus": "queued" }))
            .await
            .mergeable,
        "UNKNOWN"
    );
    let rejected = detail_of(json!({ "mergeStatus": "rejectedByPolicy" })).await;
    assert_eq!(rejected.mergeable, "CONFLICTING");
    assert!(!rejected.has_conflicts);
}

#[tokio::test]
async fn lists_changed_files_without_patches() {
    let fake = routes(vec![
        containing(
            "/iterations/3/changes",
            json!({ "changeEntries": [
                { "item": { "path": "/a.ts" }, "changeType": "edit" },
                { "item": { "path": "/b.ts" }, "changeType": "add" },
                { "item": { "path": "/dir", "isFolder": true }, "changeType": "add" },
            ] }),
        ),
        containing(
            "/iterations",
            json!({ "value": [{ "id": 1 }, { "id": 3 }] }),
        ),
    ]);
    let files = client(fake).pr_files(&pr_ref(7)).await.unwrap();
    assert_eq!(
        serde_json::to_value(files.files).unwrap(),
        json!([
            { "filename": "a.ts", "status": "modified", "additions": 0, "deletions": 0, "patch": null },
            { "filename": "b.ts", "status": "added", "additions": 0, "deletions": 0, "patch": null },
        ])
    );
}

#[tokio::test]
async fn names_the_commit_of_the_push_it_listed_the_files_of() {
    let fake = routes(vec![
        containing("/iterations/3/changes", changes_page("/a.ts", 0)),
        containing(
            "/iterations",
            json!({ "value": [
                { "id": 1, "sourceRefCommit": { "commitId": "first" } },
                { "id": 3, "sourceRefCommit": { "commitId": "third" } },
            ] }),
        ),
    ]);
    let listed = client(fake).pr_files_at_head(&pr_ref(7)).await.unwrap();
    assert_eq!(listed.head_sha.as_deref(), Some("third"));
    assert_eq!(listed.files.len(), 1);
}

#[tokio::test]
async fn names_no_commit_when_azure_leaves_it_out() {
    let fake = routes(vec![
        containing("/changes", changes_page("/a.ts", 0)),
        containing("/iterations", json!({ "value": [{ "id": 1 }] })),
    ]);
    let listed = client(fake).pr_files_at_head(&pr_ref(7)).await.unwrap();
    assert_eq!(listed.head_sha, None);
}

fn changes_page(path: &str, next_skip: u64) -> Value {
    json!({
        "changeEntries": [{ "item": { "path": path }, "changeType": "edit" }],
        "nextSkip": next_skip,
    })
}

#[tokio::test]
async fn follows_the_changed_file_pages_to_the_end() {
    let fake = routes(vec![
        containing("$skip=0&", changes_page("/a.ts", 1)),
        containing("$skip=1&", changes_page("/b.ts", 0)),
        containing("/iterations", json!({ "value": [{ "id": 1 }] })),
    ]);
    let listed = client(fake).pr_files(&pr_ref(7)).await.unwrap();
    let names: Vec<_> = listed.files.iter().map(|f| f.filename.as_str()).collect();
    assert_eq!(names, ["a.ts", "b.ts"]);
    assert!(!listed.incomplete);
}

#[tokio::test]
async fn flags_a_changed_file_list_it_stopped_reading() {
    let endless = fake(|request| {
        let url = &request.url;
        if !url.contains("/changes") {
            return (200, json!({ "value": [{ "id": 1 }] }));
        }
        let skip = url.split("$skip=").nth(1).unwrap();
        let skip: u64 = skip.split('&').next().unwrap().parse().unwrap();
        (200, changes_page("/a.ts", skip + 1))
    });
    let listed = client(endless).pr_files(&pr_ref(7)).await.unwrap();
    assert_eq!(listed.files.len(), MAX_CHANGE_PAGES);
    assert!(listed.incomplete);
}

#[tokio::test]
async fn maps_delete_and_rename_change_types() {
    let fake = routes(vec![
        containing(
            "/iterations/1/changes",
            json!({ "changeEntries": [
                { "item": { "path": "/gone.ts" }, "changeType": "delete" },
                { "item": { "path": "/moved.ts" }, "changeType": "rename" },
            ] }),
        ),
        containing("/iterations", json!({ "value": [{ "id": 1 }] })),
    ]);
    let files = client(fake).pr_files(&pr_ref(8)).await.unwrap();
    let got: Vec<_> = files
        .files
        .iter()
        .map(|f| (f.filename.as_str(), f.status.as_str()))
        .collect();
    assert_eq!(got, [("gone.ts", "removed"), ("moved.ts", "renamed")]);
}

#[tokio::test]
async fn builds_a_single_files_diff_from_base_and_head_content() {
    let fake = routes(vec![
        ending(
            "/pullRequests/7",
            json!({ "pullRequestId": 7, "lastMergeSourceCommit": { "commitId": "head" },
                "lastMergeTargetCommit": { "commitId": "base" } }),
        ),
        on(
            |u| u.contains("/items") && u.contains("version=base"),
            json!({ "content": "a\nb\nc\n" }),
        ),
        on(
            |u| u.contains("/items") && u.contains("version=head"),
            json!({ "content": "a\nB\nc\n" }),
        ),
    ]);
    let file = client(fake)
        .pr_file_diff(&pr_ref(7), "/src/app.ts", None)
        .await
        .unwrap();
    assert_eq!(file.filename, "src/app.ts");
    assert_eq!(file.status, "modified");
    assert_eq!((file.additions, file.deletions), (1, 1));
    assert!(file.patch.unwrap().starts_with("@@"));
}

#[tokio::test]
async fn builds_a_diff_at_the_commit_the_caller_is_reading_from_its_own_merge_base() {
    let fake = routes(vec![
        ending(
            "/pullRequests/9",
            json!({ "pullRequestId": 9, "lastMergeSourceCommit": { "commitId": "newest" },
                "lastMergeTargetCommit": { "commitId": "main-now" } }),
        ),
        containing("/iterations", two_pushes()),
        containing("version=common-1", json!({ "content": "a\n" })),
        containing("version=read", json!({ "content": "b\n" })),
        containing(
            "version=main-now",
            json!({ "content": "landed since\na\n" }),
        ),
        containing("version=newest", json!({ "content": "c\n" })),
    ]);
    let client = client(fake);
    let file = client
        .pr_file_diff(&pr_ref(9), "a.ts", Some("read"))
        .await
        .unwrap();
    let patch = file.patch.unwrap();
    assert!(patch.contains("-a") && patch.contains("+b"), "{patch}");
    assert!(!patch.contains("landed since"), "{patch}");

    let gone = client
        .pr_file_diff(&pr_ref(9), "a.ts", Some("elsewhere"))
        .await;
    assert!(matches!(gone, Err(ClientError::Refused(_))));
}

#[tokio::test]
async fn falls_back_to_the_target_branch_when_a_push_names_no_merge_base() {
    let fake = routes(vec![
        ending(
            "/pullRequests/10",
            json!({ "pullRequestId": 10, "lastMergeSourceCommit": { "commitId": "newest" },
                "lastMergeTargetCommit": { "commitId": "main-now" } }),
        ),
        containing(
            "/iterations",
            json!({ "value": [{ "id": 1, "sourceRefCommit": { "commitId": "read" } }] }),
        ),
        containing("version=main-now", json!({ "content": "a\n" })),
        containing("version=read", json!({ "content": "b\n" })),
    ]);
    let file = client(fake)
        .pr_file_diff(&pr_ref(10), "a.ts", Some("read"))
        .await
        .unwrap();
    assert!(file.patch.unwrap().contains("+b"));
}

#[tokio::test]
async fn reads_a_files_full_text_at_a_commit() {
    let fake = routes(vec![any(json!({ "content": "a\nb\n" }))]);
    let commit = "f".repeat(40);
    let content = client(fake.clone())
        .file_content(&pr_ref(7), "src/app.ts", &commit)
        .await
        .unwrap();
    assert_eq!(content, "a\nb\n");
    let url = &fake.requests()[0].url;
    assert!(url.contains("path=%2Fsrc%2Fapp.ts"));
    assert!(url.contains(&format!("version={commit}")));
}

#[tokio::test]
async fn resolves_a_missing_file_to_empty_content() {
    let fake = routes(vec![any(json!({})).status(404)]);
    let content = client(fake)
        .file_content(&pr_ref(7), "gone.ts", &"a".repeat(40))
        .await
        .unwrap();
    assert_eq!(content, "");
}

#[tokio::test]
async fn lists_a_directory_without_echoing_the_directory_itself() {
    let fake = routes(vec![on(
        |u| u.contains("/items") && u.contains("recursionLevel=OneLevel"),
        json!({ "value": [
            { "path": "/src", "isFolder": true },
            { "path": "/src/app.ts", "isFolder": false },
            { "path": "/src/lib", "isFolder": true },
        ] }),
    )]);
    let entries = client(fake)
        .list_dir(&pr_ref(7), "src", &"a".repeat(40))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(entries).unwrap(),
        json!([{ "path": "src/app.ts", "type": "file" }, { "path": "src/lib", "type": "dir" }])
    );
}

#[tokio::test]
async fn treats_a_missing_directory_as_having_no_entries() {
    let fake = routes(vec![any(json!({})).status(404)]);
    let entries = client(fake)
        .list_dir(&pr_ref(7), "gone", &"a".repeat(40))
        .await
        .unwrap();
    assert!(entries.is_empty());
}

#[tokio::test]
async fn posts_a_code_search_to_the_search_host_filtered_to_the_repository() {
    let fake = routes(vec![any(json!({ "results": [{ "path": "/src/app.ts" }] }))]);
    let hits = client(fake.clone())
        .search_code(&pr_ref(7), "callSite", None)
        .await
        .unwrap();
    assert_eq!(
        hits,
        Some(vec![CodeHit {
            path: "src/app.ts".into()
        }])
    );
    let request = &fake.requests()[0];
    assert!(request.url.contains("almsearch.dev.azure.com/acme/Shop"));
    assert_eq!(request.json()["filters"], json!({ "Repository": ["web"] }));
}

#[tokio::test]
async fn resolves_code_search_to_none_when_the_service_is_unavailable() {
    let fake = routes(vec![any(json!({})).status(404)]);
    let hits = client(fake)
        .search_code(&pr_ref(7), "q", None)
        .await
        .unwrap();
    assert_eq!(hits, None);
}

fn recording() -> Arc<Fake> {
    routes(vec![any(json!({}))])
}

#[tokio::test]
async fn posts_a_right_side_line_comment_thread() {
    let fake = recording();
    let comment = serde_json::from_value(json!({ "path": "src/app.ts", "line": 12, "body": "hi" }));
    client(fake.clone())
        .post_comment(&pr_ref(7), &comment.unwrap(), None)
        .await
        .unwrap();
    let request = &fake.requests()[0];
    assert_eq!(request.method, Method::POST);
    assert_eq!(
        request.json(),
        json!({
            "status": 1,
            "comments": [{ "content": "hi", "commentType": 1 }],
            "threadContext": { "filePath": "/src/app.ts",
                "rightFileStart": { "line": 12, "offset": 1 },
                "rightFileEnd": { "line": 12, "offset": 1 } },
        })
    );
}

/// Two pushes, `read` and then `newest`, each with its own merge base.
fn two_pushes() -> Value {
    json!({ "value": [
        { "id": 1, "sourceRefCommit": { "commitId": "read" },
          "commonRefCommit": { "commitId": "common-1" } },
        { "id": 2, "sourceRefCommit": { "commitId": "newest" },
          "commonRefCommit": { "commitId": "common-2" } },
    ] })
}

fn line_12(path: &str) -> NewComment {
    serde_json::from_value(json!({ "path": path, "line": 12, "body": "hi" })).unwrap()
}

#[tokio::test]
async fn pins_a_comment_to_the_push_the_reviewer_was_reading() {
    let fake = routes(vec![
        containing(
            "/iterations/1/changes",
            json!({ "changeEntries": [
                { "changeTrackingId": 3, "changeType": "edit", "item": { "path": "/other.ts" } },
                { "changeTrackingId": 4, "changeType": "edit", "item": { "path": "/src/app.ts" } },
            ] }),
        ),
        ending("/iterations", two_pushes()),
        ending("/threads", json!({})),
    ]);
    client(fake.clone())
        .post_comment(&pr_ref(7), &line_12("src/app.ts"), Some("read"))
        .await
        .unwrap();
    let requests = fake.requests();
    assert_eq!(
        requests.last().unwrap().json()["pullRequestThreadContext"],
        json!({ "changeTrackingId": 4, "iterationContext": {
            "firstComparingIteration": 1, "secondComparingIteration": 1 } })
    );
}

#[tokio::test]
async fn never_posts_a_comment_it_cant_pin() {
    let fake = routes(vec![
        containing(
            "/iterations/1/changes",
            json!({ "changeEntries": [
                { "changeTrackingId": 3, "item": { "path": "/other.ts" } },
                { "item": { "path": "/untracked.ts" } },
            ] }),
        ),
        ending("/iterations", two_pushes()),
        ending("/threads", json!({})),
    ]);
    let client = client(fake.clone());
    for (path, head) in [
        ("other.ts", "forced-away"),
        ("src/app.ts", "read"),
        ("untracked.ts", "read"),
    ] {
        let refused = client
            .post_comment(&pr_ref(7), &line_12(path), Some(head))
            .await;
        let Err(ClientError::Refused(message)) = refused else {
            panic!("{path} at {head}: {refused:?}");
        };
        assert!(message.contains("Reload"), "{message}");
    }
    assert!(fake.requests().iter().all(|r| r.method == Method::GET));
}

#[tokio::test]
async fn posts_a_left_side_range() {
    let fake = recording();
    let comment = serde_json::from_value(
        json!({ "path": "a.ts", "line": 8, "startLine": 6, "side": "LEFT", "body": "x" }),
    );
    client(fake.clone())
        .post_comment(&pr_ref(7), &comment.unwrap(), None)
        .await
        .unwrap();
    assert_eq!(
        fake.requests()[0].json()["threadContext"],
        json!({ "filePath": "/a.ts",
            "leftFileStart": { "line": 6, "offset": 1 },
            "leftFileEnd": { "line": 8, "offset": 1 } })
    );
}

#[tokio::test]
async fn maps_merge_status_to_the_shared_mergeable_flag() {
    for (merge_status, expected) in [
        (json!("succeeded"), Some(true)),
        (json!("conflicts"), Some(false)),
        (Value::Null, None),
    ] {
        let fake = routes(vec![any(
            json!({ "pullRequestId": 20, "mergeStatus": merge_status }),
        )]);
        let status = client(fake).pr_status(&pr_ref(20)).await.unwrap();
        assert_eq!(status.mergeable, expected);
    }
}

#[tokio::test]
async fn maps_a_resolved_thread_and_falls_back_to_the_left_file_line() {
    let fake = routes(vec![
        ending(
            "/pullRequests/30",
            json!({ "pullRequestId": 30, "mergeStatus": "succeeded", "repository": {
                "project": { "id": "p1" }, "webUrl": "https://dev.azure.com/acme/Shop/_git/web" } }),
        ),
        containing("/policy/evaluations", json!({ "value": [] })),
        containing(
            "/threads",
            json!({ "value": [{ "id": 3, "status": "fixed",
                "threadContext": { "filePath": "/src/old.ts", "leftFileStart": { "line": 5 } },
                "comments": [{ "id": 1, "author": { "displayName": "Rev" },
                    "content": "removed here", "commentType": "text" }] }] }),
        ),
    ]);
    let detail = client(fake).pr_detail(&pr_ref(30)).await.unwrap();
    assert_eq!(
        serde_json::to_value(detail.review_threads).unwrap(),
        json!([{
            "id": "3", "path": "src/old.ts", "line": 5, "side": "LEFT", "isResolved": true,
            "isOutdated": false, "canReply": true, "canResolve": true, "canUnresolve": true,
            "comments": [{ "id": "1", "author": "Rev", "trusted": true, "body": "removed here",
                "createdAt": "",
                "url": "https://dev.azure.com/acme/Shop/_git/web/pullrequest/30?discussionId=3" }],
        }])
    );
}

async fn threads_of(threads: Value) -> Vec<ReviewThread> {
    let fake = routes(vec![
        ending(
            "/pullRequests/7",
            json!({ "pullRequestId": 7, "repository": { "project": { "id": "p1" } } }),
        ),
        containing("/policy/evaluations", json!({ "value": [] })),
        containing("/threads", json!({ "value": threads })),
    ]);
    client(fake)
        .pr_detail(&pr_ref(7))
        .await
        .unwrap()
        .review_threads
}

fn comment() -> Value {
    json!({ "id": 1, "author": { "displayName": "Rev" }, "content": "hm", "commentType": "text" })
}

#[tokio::test]
async fn maps_a_range_to_its_last_line_plus_a_start_line() {
    for (side, name) in [(DiffSide::Right, "right"), (DiffSide::Left, "left")] {
        let mut context = json!({ "filePath": "/a.ts" });
        context[format!("{name}FileStart")] = json!({ "line": 10, "offset": 1 });
        context[format!("{name}FileEnd")] = json!({ "line": 14, "offset": 1 });
        let threads = threads_of(json!([
            { "id": 9, "status": "active", "threadContext": context, "comments": [comment()] }
        ]))
        .await;
        let thread = &threads[0];
        assert_eq!((thread.id.as_str(), thread.line), ("9", Some(14)));
        assert_eq!(thread.start_line, Some(10));
        assert_eq!((thread.start_side, thread.side), (Some(side), side));
    }
}

#[tokio::test]
async fn makes_a_thread_without_an_id_read_only() {
    let threads = threads_of(json!([{ "status": "active", "comments": [comment()] }])).await;
    let thread = &threads[0];
    assert_eq!(thread.id, "");
    assert!(!thread.can_reply && !thread.can_resolve && !thread.can_unresolve);
    assert_eq!(thread.comments[0].url, None);
}

#[tokio::test]
async fn offers_no_reply_when_the_first_comment_has_no_id() {
    let mut first = comment();
    first["id"] = Value::Null;
    let threads = threads_of(json!([{ "id": 4, "status": "active", "comments": [first] }])).await;
    assert!(!threads[0].can_reply);
    assert!(threads[0].can_resolve);
}

#[tokio::test]
async fn counts_wont_fix_as_resolved_and_pending_as_open() {
    let threads = threads_of(json!([
        { "id": 1, "status": "wontFix", "comments": [comment()] },
        { "id": 2, "status": "pending", "comments": [comment()] },
        { "id": 3, "comments": [comment()] },
    ]))
    .await;
    let resolved: Vec<_> = threads.iter().map(|t| t.is_resolved).collect();
    assert_eq!(resolved, [true, false, false]);
}

#[tokio::test]
async fn drops_deleted_threads_and_deleted_comments() {
    let mut deleted = comment();
    deleted["id"] = json!(2);
    deleted["content"] = json!("gone");
    deleted["isDeleted"] = json!(true);
    let threads = threads_of(json!([
        { "id": 1, "status": "active", "isDeleted": true, "comments": [comment()] },
        { "id": 2, "status": "active", "comments": [comment(), deleted] },
    ]))
    .await;
    let ids: Vec<_> = threads.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["2"]);
    let bodies: Vec<_> = threads[0]
        .comments
        .iter()
        .map(|c| c.body.as_str())
        .collect();
    assert_eq!(bodies, ["hm"]);
}

#[tokio::test]
async fn replies_to_a_thread_under_its_first_comment() {
    let fake = recording();
    let az = client(fake.clone());
    az.reply_to_thread(&pr_ref(7), 9, "agreed", None)
        .await
        .unwrap();
    az.reply_to_thread(&pr_ref(7), 9, "agreed", Some(4))
        .await
        .unwrap();
    let requests = fake.requests();
    assert_eq!(requests[0].method, Method::POST);
    assert!(
        requests[0]
            .url
            .contains("/pullRequests/7/threads/9/comments?api-version=7.1")
    );
    assert_eq!(
        requests[0].json(),
        json!({ "content": "agreed", "parentCommentId": 1, "commentType": 1 })
    );
    assert_eq!(requests[1].json()["parentCommentId"], json!(4));
}

#[tokio::test]
async fn resolves_a_thread_as_fixed_and_reactivates_it_as_active() {
    let fake = recording();
    let az = client(fake.clone());
    az.set_thread_resolved(&pr_ref(7), 9, true).await.unwrap();
    az.set_thread_resolved(&pr_ref(7), 9, false).await.unwrap();
    let requests = fake.requests();
    let got: Vec<_> = requests
        .iter()
        .map(|r| (r.method.clone(), r.json()["status"].clone()))
        .collect();
    assert_eq!(got, [(Method::PATCH, json!(2)), (Method::PATCH, json!(1))]);
    assert!(
        requests[0]
            .url
            .contains("/pullRequests/7/threads/9?api-version=7.1")
    );
}

#[tokio::test]
async fn reports_a_failed_write_with_its_status() {
    let fake = routes(vec![any(json!("no")).status(403)]);
    let error = client(fake)
        .set_thread_resolved(&pr_ref(7), 9, true)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "azure resolve thread -> 403");
}

#[tokio::test]
async fn matches_each_of_the_viewers_votes_to_the_push_it_followed() {
    let vote = |by: &str, result: &str, at: &str| {
        json!({
            "properties": {
                "CodeReviewThreadType": { "$value": "VoteUpdate" },
                "CodeReviewVoteResult": { "$value": result },
                "CodeReviewVotedByIdentity": { "$value": 1 },
            },
            "identities": { "1": { "id": by } },
            "comments": [{ "commentType": "system", "publishedDate": at }],
        })
    };
    let fake = routes(vec![
        viewer_route("user-1"),
        containing(
            "/threads",
            json!({ "value": [
                vote("user-1", "10", "2026-06-05T00:00:00Z"),
                vote("user-1", "-5", "2026-06-02T00:00:00Z"),
                vote("user-1", "0", "2026-06-06T00:00:00Z"),
                vote("user-2", "10", "2026-06-05T00:00:00Z"),
                // Before the first push, so there is no commit to claim.
                vote("user-1", "10", "2026-05-01T00:00:00Z"),
            ] }),
        ),
        containing(
            "/iterations",
            json!({ "value": [
                { "id": 2, "createdDate": "2026-06-04T00:00:00Z",
                  "sourceRefCommit": { "commitId": "second" }, "commonRefCommit": { "commitId": "mb" } },
                { "id": 1, "createdDate": "2026-06-01T00:00:00Z", "sourceRefCommit": { "commitId": "first" } },
            ] }),
        ),
    ]);
    let votes = client(fake).viewer_votes(&pr_ref(7)).await.unwrap();
    assert_eq!(
        serde_json::to_value(votes).unwrap(),
        json!([
            { "headSha": "first", "submittedAt": "2026-06-02T00:00:00Z" },
            { "headSha": "second", "mergeBaseSha": "mb", "submittedAt": "2026-06-05T00:00:00Z" },
        ])
    );
}

#[tokio::test]
async fn counts_commits_since_a_sha_and_notices_a_rewrite() {
    let commits = json!({ "value": [{ "commitId": "c" }, { "commitId": "b" }] });
    let since = |status: u16| {
        client(routes(vec![
            containing("/commits?", commits.clone()),
            containing("/commits/", json!({})).status(status),
        ]))
    };
    let known = since(200).commits_since(&pr_ref(7), "b").await.unwrap();
    assert_eq!(
        (known.exists, known.commits, known.rewritten),
        (true, Some(1), false)
    );
    let dropped = since(200).commits_since(&pr_ref(7), "a").await.unwrap();
    assert_eq!(
        (dropped.exists, dropped.commits, dropped.rewritten),
        (true, None, true)
    );
    let gone = since(404).commits_since(&pr_ref(7), "a").await.unwrap();
    assert!(!gone.exists && gone.rewritten);
    assert!(since(500).commits_since(&pr_ref(7), "a").await.is_err());
}

#[tokio::test]
async fn casts_a_vote_and_posts_the_note_as_a_comment() {
    let fake = routes(vec![viewer_route("user-1"), any(json!({}))]);
    client(fake.clone())
        .submit_vote(&pr_ref(7), 10, Some("looks good"))
        .await
        .unwrap();
    let requests = fake.requests();
    assert_eq!(requests[1].method, Method::PUT);
    assert!(
        requests[1]
            .url
            .contains("/pullRequests/7/reviewers/user-1?")
    );
    assert_eq!(requests[1].json(), json!({ "vote": 10, "id": "user-1" }));
    assert_eq!(
        requests[2].json(),
        json!({ "comments": [{ "content": "looks good", "commentType": 1 }], "status": 1 })
    );
}

#[tokio::test]
async fn marks_a_draft_ready() {
    let fake = recording();
    client(fake.clone()).mark_ready(&pr_ref(7)).await.unwrap();
    let request = &fake.requests()[0];
    assert_eq!(request.method, Method::PATCH);
    assert_eq!(request.json(), json!({ "isDraft": false }));
}

#[test]
fn accepts_https_azure_org_urls() {
    assert!(is_allowed_azure_org_url("https://dev.azure.com/acme"));
    assert!(is_allowed_azure_org_url("https://acme.visualstudio.com"));
}

#[test]
fn rejects_non_https_and_non_azure_hosts() {
    for url in [
        "http://dev.azure.com/acme",
        "https://evil.example.com/acme",
        "https://dev.azure.com.evil.com/acme",
        "https://evildev.azure.com/acme",
        "https://user:pw@dev.azure.com/acme",
        "not a url",
    ] {
        assert!(!is_allowed_azure_org_url(url), "{url}");
    }
}

#[test]
fn builds_no_client_for_a_url_the_pat_must_not_reach() {
    assert!(matches!(
        AzureDevOpsClient::new("pat", "https://evil.example.com/acme"),
        Err(ClientError::BaseUrl(_))
    ));
}

#[tokio::test]
async fn sends_the_pat_with_an_empty_user() {
    let fake = routes(vec![any(json!({ "value": [] }))]);
    AzureDevOpsClient::with_transport("pat", ORG, fake.clone())
        .unwrap()
        .pr_ci_checks("Shop", "proj-1", 7)
        .await
        .unwrap();
    // base64(":pat")
    assert_eq!(
        fake.requests()[0].headers["authorization"],
        "Basic OnBhdA=="
    );
}

#[tokio::test]
async fn does_not_report_a_rewrite_when_a_full_page_lacks_the_sha() {
    let commits: Vec<_> = (0..500)
        .map(|i| json!({ "commitId": i.to_string() }))
        .collect();
    let fake = routes(vec![any(json!({ "value": commits }))]);
    let since = client(fake.clone())
        .commits_since(&pr_ref(7), "older")
        .await
        .unwrap();
    assert_eq!(
        (since.exists, since.commits, since.rewritten),
        (true, None, false)
    );
    assert_eq!(fake.count(), 1);
}

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const PUSHED: &str = "1123456789abcdef0123456789abcdef01234567";
const BASE_SHA: &str = "fedcba9876543210fedcba9876543210fedcba98";

fn raw_pr(status: &str) -> Value {
    json!({
        "pullRequestId": 41, "status": status, "title": "Refunds", "description": "Same day.",
        "sourceRefName": "refs/heads/refunds", "targetRefName": "refs/heads/main",
        "lastMergeSourceCommit": { "commitId": SHA },
        "lastMergeTargetCommit": { "commitId": BASE_SHA },
    })
}

fn pr_41() -> AzureRef {
    AzureRef {
        project: "My Shop".into(),
        repo: "web".into(),
        pr_id: 41,
    }
}

#[tokio::test]
async fn reads_where_a_prs_branches_point() {
    for (status, state, merged) in [
        ("active", "open", false),
        ("completed", "closed", true),
        ("abandoned", "closed", false),
    ] {
        let fake = routes(vec![
            containing(
                "/My%20Shop/_apis/git/repositories/web/pullRequests/41",
                raw_pr(status),
            ),
            containing(
                "/repositories/web/refs?filter=heads%2Frefunds",
                json!({ "value": [
                    { "name": "refs/heads/refunds-2", "objectId": BASE_SHA },
                    { "name": "refs/heads/refunds", "objectId": PUSHED },
                ] }),
            ),
        ]);
        let head = client(fake).pr_head(&pr_41()).await.unwrap();
        // The PR's own commit trails a push while it is open.
        let expected = if state == "open" { PUSHED } else { SHA };
        assert_eq!(head.head_sha, expected);
        assert_eq!(head.head_ref, "refs/heads/refunds");
        assert_eq!(head.base_sha, BASE_SHA);
        assert_eq!(head.base_ref, "main");
        assert_eq!(head.body, "Same day.");
        assert_eq!((head.state.as_str(), head.merged), (state, merged));
    }
}

#[tokio::test]
async fn refuses_the_head_of_a_forks_pr_and_of_one_azure_hasnt_worked_out() {
    let mut fork = raw_pr("active");
    fork["forkSource"] = json!({ "repository": { "name": "web-fork" } });
    let mut unready = raw_pr("active");
    unready["lastMergeSourceCommit"] = Value::Null;
    for (pr, why) in [(fork, "fork"), (unready, "head commit")] {
        let no_branch = containing("/refs?filter=", json!({ "value": [] }));
        let err = client(routes(vec![no_branch, any(pr)]))
            .pr_head(&pr_41())
            .await
            .unwrap_err();
        assert!(err.to_string().contains(why), "{err}");
    }
}

#[tokio::test]
async fn reads_the_commit_last_pushed_to_a_pr() {
    let mut fork = raw_pr("active");
    fork["forkSource"] = json!({ "repository": { "name": "web-fork" } });
    let branch = json!({ "value": [{ "name": "refs/heads/refunds", "objectId": PUSHED }] });
    let none = json!({ "value": [] });
    for (pr, refs, pushes, expected) in [
        (raw_pr("active"), &branch, &two_pushes(), Some(PUSHED)),
        (fork.clone(), &branch, &two_pushes(), Some("newest")),
        // The branch was deleted.
        (raw_pr("active"), &none, &two_pushes(), Some("newest")),
        // A branch reused after the PR was abandoned isn't part of it.
        (raw_pr("abandoned"), &branch, &two_pushes(), Some("newest")),
        // The PR's own commit can trail a push, so it isn't an answer.
        (raw_pr("active"), &none, &none, None),
        (fork, &branch, &none, None),
        // A branch reused after the merge isn't part of the PR.
        (raw_pr("completed"), &branch, &none, Some(SHA)),
    ] {
        let fake = routes(vec![
            containing("/refs?filter=", refs.clone()),
            ending("/iterations", pushes.clone()),
            any(pr),
        ]);
        let head = client(fake).pushed_head(&pr_41()).await.unwrap();
        assert_eq!(head.as_deref(), expected);
    }
}

#[tokio::test]
async fn reads_whether_a_repo_is_private() {
    for (visibility, private) in [
        (json!("private"), Some(true)),
        (json!("organization"), Some(true)),
        (json!("public"), Some(false)),
        (Value::Null, None),
    ] {
        let fake = routes(vec![containing(
            "/My%20Shop/_apis/git/repositories/web",
            json!({ "name": "web", "project": { "name": "My Shop", "visibility": visibility } }),
        )]);
        let read = client(fake)
            .repo_is_private("My Shop", "web")
            .await
            .unwrap();
        assert_eq!(read, private);
    }
}
