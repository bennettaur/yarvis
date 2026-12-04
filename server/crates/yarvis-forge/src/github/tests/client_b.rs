#![allow(unused_imports)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::github::client::{CodeHit, DirEntry, PrNumberRef};
use crate::github::errors::ClientError;
use crate::github::shapes::{encode_repo_path, to_pr_detail};
use crate::github::test_support::*;
use crate::github::transport::HttpRequest;

fn file() -> Value {
    json!({ "filename": "a.ts", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@" })
}

/// Answers the PR read with each head in turn, so a test can move the head mid-read.
fn pushing_client(heads: Vec<String>) -> crate::github::client::GithubClient {
    let heads = Arc::new(Mutex::new(VecDeque::from(heads)));
    client(move |request| {
        let path = path_of(&request);
        let body = if path.contains("/files") {
            json!([file()])
        } else {
            let sha = heads.lock().unwrap().pop_front();
            json!({ "head": { "sha": sha } })
        };
        ok_json(&body)
    })
}

mod pr_files_at_head {
    use super::*;

    #[tokio::test]
    async fn names_the_commit_the_files_were_read_at() {
        let head = "c".repeat(40);
        let gh = pushing_client(vec![head.clone(), head.clone()]);
        let result = gh.pr_files_at_head("o", "r", 1).await.unwrap();
        assert_eq!(result.head_sha.as_deref(), Some(head.as_str()));
        let names: Vec<_> = result.files.iter().map(|f| f.filename.as_str()).collect();
        assert_eq!(names, vec!["a.ts"]);
    }

    #[tokio::test]
    async fn reads_the_head_strictly_before_and_after_the_file_list() {
        let order = Recorder::<String>::default();
        let head = "c".repeat(40);
        let seen = order.clone();
        let gh = client(move |request| {
            let is_files = request.url.contains("/files");
            // Head reads answer slowly, so one overlapping the file list would finish after it.
            if !is_files {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            seen.push(if is_files { "files" } else { "head" }.to_string());
            ok_json(&if is_files {
                json!([file()])
            } else {
                json!({ "head": { "sha": head } })
            })
        });
        gh.pr_files_at_head("o", "r", 1).await.unwrap();
        assert_eq!(order.all(), vec!["head", "files", "head"]);
    }

    /// Lists `total` files, 100 a page, but never more than GitHub's 3,000,
    /// and records each request in order.
    fn listing(
        total: usize,
        head: String,
        order: Recorder<String>,
    ) -> crate::github::client::GithubClient {
        client(move |request| {
            let page_of = request.url.split_once("/files?").and_then(|(_, query)| {
                query.split('&').find_map(|kv| {
                    kv.strip_prefix("page=")
                        .map(|n| n.parse::<usize>().unwrap())
                })
            });
            order.push(if page_of.is_some() { "files" } else { "head" }.to_string());
            let listed = total.min(3000);
            let body = match page_of {
                Some(n) => {
                    let count = listed.saturating_sub((n - 1) * 100).min(100);
                    Value::Array(
                        (0..count)
                            .map(|i| {
                                let mut f = file();
                                f["filename"] = json!(format!("f{i}.ts"));
                                f
                            })
                            .collect(),
                    )
                }
                None => json!({ "head": { "sha": head }, "changed_files": total }),
            };
            ok_json(&body)
        })
    }

    #[tokio::test]
    async fn reads_every_page_of_files_and_says_when_github_stopped_listing() {
        let head = "c".repeat(40);

        let order = Recorder::<String>::default();
        let two = listing(101, head.clone(), order.clone())
            .pr_files_at_head("o", "r", 1)
            .await
            .unwrap();
        assert_eq!(two.files.len(), 101);
        assert!(!two.incomplete);
        assert_eq!(two.head_sha.as_deref(), Some(head.as_str()));
        assert_eq!(order.all(), vec!["head", "files", "files", "head"]);

        let even = listing(200, head.clone(), Recorder::default())
            .pr_files_at_head("o", "r", 1)
            .await
            .unwrap();
        assert_eq!(even.files.len(), 200);
        assert!(!even.incomplete);

        let exact = listing(3000, head.clone(), Recorder::default())
            .pr_files_at_head("o", "r", 1)
            .await
            .unwrap();
        assert_eq!(exact.files.len(), 3000);
        assert!(!exact.incomplete);

        let capped = listing(3001, head.clone(), Recorder::default())
            .pr_files_at_head("o", "r", 1)
            .await
            .unwrap();
        assert_eq!(capped.files.len(), 3000);
        assert!(capped.incomplete);
    }

    #[tokio::test]
    async fn names_no_commit_when_the_pr_reports_no_head() {
        let gh = pushing_client(vec![]);
        assert_eq!(
            gh.pr_files_at_head("o", "r", 1).await.unwrap().head_sha,
            None
        );
    }

    #[tokio::test]
    async fn names_no_commit_when_a_push_lands_mid_read() {
        let gh = pushing_client(vec!["c".repeat(40), "d".repeat(40)]);
        assert_eq!(
            gh.pr_files_at_head("o", "r", 1).await.unwrap().head_sha,
            None
        );
    }
}

fn pr_node(number: i64, title: &str, extra: Value) -> Value {
    let mut node = json!({
        "number": number,
        "title": title,
        "url": format!("https://github.com/o/r/pull/{number}"),
        "state": "OPEN",
        "createdAt": "2026-07-01",
        "updatedAt": "2026-07-01",
        "author": { "login": "them" },
        "repository": { "name": "r", "owner": { "login": "o" } },
        "reviews": { "nodes": [] },
    });
    for (k, v) in extra.as_object().unwrap() {
        node[k] = v.clone();
    }
    node
}

#[tokio::test]
async fn fetches_a_single_prs_list_summary() {
    let gh = fake_fetch(vec![(
        "/repos/o/r/pulls/7",
        json!({
            "number": 7,
            "title": "Named directly",
            "html_url": "https://github.com/o/r/pull/7",
            "user": { "login": "them" },
            "draft": false,
            "state": "open",
            "created_at": "2026-07-01",
            "updated_at": "2026-07-02",
        }),
    )]);
    let summary = serde_json::to_value(gh.pr_summary("o", "r", 7).await.unwrap()).unwrap();
    assert_eq!(summary["number"], 7);
    assert_eq!(summary["owner"], "o");
    assert_eq!(summary["repo"], "r");
    assert_eq!(summary["author"], "them");
    assert_eq!(summary["title"], "Named directly");
}

#[tokio::test]
async fn shapes_involvement_search_hits_splitting_merged_out_of_the_closed_state() {
    let gh = fake_fetch(vec![(
        "/graphql",
        json!({
            "data": {
                "search": {
                    "nodes": [
                        {
                            "number": 3,
                            "title": "Merged one",
                            "url": "https://github.com/o/r/pull/3",
                            "isDraft": false,
                            "state": "MERGED",
                            "createdAt": "2026-07-01",
                            "updatedAt": "2026-07-02",
                            "author": { "login": "them" },
                            "repository": { "name": "r", "owner": { "login": "o" } },
                            "reviews": { "nodes": [{ "state": "COMMENTED" }, { "state": "APPROVED" }] },
                        },
                        // An issue hit: matches no inline fragment, so it arrives empty.
                        {},
                    ],
                },
            },
        }),
    )]);
    let items = gh
        .search_involvement("is:pr commenter:@me", "me", 50)
        .await
        .unwrap();
    assert_eq!(items.len(), 1);
    let item = serde_json::to_value(&items[0]).unwrap();
    assert_eq!(item["merged"], true);
    assert_eq!(item["summary"]["number"], 3);
    assert_eq!(item["summary"]["owner"], "o");
    assert_eq!(item["summary"]["repo"], "r");
    assert_eq!(item["summary"]["state"], "closed");
    assert_eq!(item["myReviewStates"], json!(["commented", "approved"]));
}

fn pr_ref(owner: &str, repo: &str, number: i64) -> PrNumberRef {
    PrNumberRef {
        owner: owner.into(),
        repo: repo.into(),
        number,
    }
}

#[tokio::test]
async fn looks_up_several_prs_in_one_aliased_request_dropping_ones_that_error() {
    let bodies = Recorder::<Value>::default();
    let seen = bodies.clone();
    let gh = client(move |request| {
        seen.push(body_json(&request));
        ok_json(&json!({
            "data": {
                "pr0": { "pullRequest": pr_node(1, "Found", json!({})) },
                "pr1": null,
            },
            "errors": [{ "message": "Could not resolve to a Repository" }],
        }))
    });
    let items = gh
        .lookup_involvement(&[pr_ref("o", "r", 1), pr_ref("gone", "r", 2)], "me")
        .await
        .unwrap();
    let numbers: Vec<_> = items.iter().map(|i| i.summary.number).collect();
    assert_eq!(numbers, vec![1]);
    assert_eq!(
        bodies.all()[0]["variables"],
        json!({
            "viewer": "me",
            "o0": "o",
            "r0": "r",
            "n0": 1,
            "o1": "gone",
            "r1": "r",
            "n1": 2,
        })
    );
}

#[tokio::test]
async fn makes_no_request_when_there_is_nothing_to_look_up() {
    let gh = client(|_| panic!("should not be called"));
    assert!(gh.lookup_involvement(&[], "me").await.unwrap().is_empty());
}

#[tokio::test]
async fn looks_prs_up_as_review_candidates_with_their_review_decision_in_the_order_asked() {
    let queries = Recorder::<String>::default();
    let seen = queries.clone();
    let gh = client(move |request| {
        seen.push(body_json(&request)["query"].as_str().unwrap().to_string());
        ok_json(&json!({
            "data": {
                "pr0": {
                    "pullRequest": pr_node(
                        7,
                        "Approved",
                        json!({
                            "reviews": { "nodes": [{ "state": "COMMENTED" }] },
                            "additions": 3,
                            "deletions": 2,
                            "changedFiles": 1,
                            "reviewDecision": "APPROVED",
                            "latestOpinionatedReviews": { "nodes": [{ "state": "APPROVED" }] },
                        }),
                    ),
                },
                "pr1": null,
            },
        }))
    });
    let results = gh
        .lookup_review_candidates(&[pr_ref("o", "r", 7), pr_ref("gone", "r", 8)], "me")
        .await
        .unwrap();
    // In the order asked, with null for what didn't resolve.
    assert!(results[1].is_none());
    assert!(queries.all()[0].contains("reviewDecision"));
    let pr = serde_json::to_value(results[0].as_ref().unwrap()).unwrap();
    assert_eq!(pr["reviewDecision"], "approved");
    assert_eq!(pr["approvals"], 1);
    assert_eq!(pr["changedLines"], 5);
    assert_eq!(pr["myReviewStates"], json!(["commented"]));
}

#[tokio::test]
async fn disables_auto_merge_by_node_id() {
    let bodies = Recorder::<Value>::default();
    let seen = bodies.clone();
    let gh = client(move |request| {
        seen.push(body_json(&request));
        ok_json(&json!({ "data": { "repository": { "pullRequest": { "id": "PR_node3" } } } }))
    });
    gh.disable_auto_merge("o", "r", 5).await.unwrap();
    let bodies = bodies.all();
    assert!(
        bodies[1]["query"]
            .as_str()
            .unwrap()
            .contains("disablePullRequestAutoMerge")
    );
    assert_eq!(bodies[1]["variables"], json!({ "id": "PR_node3" }));
}

mod file_content {
    use super::*;

    /// Captures the request the client makes and replies with fixed content.
    fn capturing(
        status: u16,
        body: &'static str,
    ) -> (
        Recorder<(String, String)>,
        crate::github::client::GithubClient,
    ) {
        let calls = Recorder::<(String, String)>::default();
        let seen = calls.clone();
        let gh = client(move |request| {
            seen.push((
                request.url.clone(),
                header_of(&request, "Accept").unwrap_or_default(),
            ));
            response(status, body)
        });
        (calls, gh)
    }

    // The raw media type is what keeps this usable: the JSON form base64-encodes
    // the body and refuses outright above 1 MB.
    #[tokio::test]
    async fn requests_the_raw_media_type_at_the_given_commit() {
        let (calls, gh) = capturing(200, "line one\nline two");
        let content = gh
            .file_content("o", "r", "src/lib/pr/diff.ts", &"a".repeat(40))
            .await
            .unwrap();

        assert_eq!(content, "line one\nline two");
        let calls = calls.all();
        assert_eq!(calls[0].1, "application/vnd.github.raw");
        assert_eq!(
            calls[0].0,
            format!(
                "https://api.github.com/repos/o/r/contents/src/lib/pr/diff.ts?ref={}",
                "a".repeat(40)
            )
        );
    }

    // Encoding runs per path segment, so directory separators survive as
    // separators while anything else in a name is escaped.
    #[tokio::test]
    async fn escapes_within_segments_but_keeps_the_path_structure() {
        let (calls, gh) = capturing(200, "");
        gh.file_content("o", "r", "src/my dir/a?b.ts", &"a".repeat(40))
            .await
            .unwrap();
        assert!(
            calls.all()[0]
                .0
                .contains("/contents/src/my%20dir/a%3Fb.ts?ref=")
        );
    }

    // A file the PR adds has no content on the base side. That is an ordinary
    // state, so it resolves to empty instead of failing the whole expansion.
    #[tokio::test]
    async fn resolves_a_missing_path_to_empty_content() {
        let (_, gh) = capturing(404, "Not Found");
        assert_eq!(
            gh.file_content("o", "r", "gone.ts", &"b".repeat(40))
                .await
                .unwrap(),
            ""
        );
    }

    #[tokio::test]
    async fn throws_on_other_upstream_failures() {
        let (_, gh) = capturing(500, "boom");
        let err = gh
            .file_content("o", "r", "a.ts", &"c".repeat(40))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("500"), "{err}");
    }
}

mod encode_repo_path_tests {
    use super::*;

    /// The escape this refuses: `encodeURIComponent` leaves `.` alone, so `..`
    /// survives encoding, and `fetch` resolves dot-segments against the URL
    /// before sending. `contents/../../../../user/repos` becomes
    /// `api.github.com/user/repos` -- an arbitrary authenticated read.
    #[test]
    fn refuses_traversal_segments() {
        for path in ["../../../../user/repos", "src/../../x", "..", "a/./b"] {
            let err = encode_repo_path(path).unwrap_err();
            assert!(
                err.to_string().contains("inside the repository"),
                "{path}: {err}"
            );
        }
    }

    #[test]
    fn encodes_within_segments_and_keeps_the_structure() {
        assert_eq!(
            encode_repo_path("src/my dir/a?b.ts").unwrap(),
            "src/my%20dir/a%3Fb.ts"
        );
    }

    #[test]
    fn treats_the_empty_path_as_the_repository_root() {
        assert_eq!(encode_repo_path("").unwrap(), "");
    }

    // Leading and doubled slashes would otherwise produce empty segments and a
    // URL that no longer addresses the contents endpoint.
    #[test]
    fn drops_empty_segments() {
        assert_eq!(encode_repo_path("/src//a.ts").unwrap(), "src/a.ts");
    }

    // Proof the guard is what stands between the client and the escape.
    #[test]
    fn blocks_the_url_that_would_otherwise_resolve_off_the_contents_endpoint() {
        let traversed = "https://api.github.com/repos/o/r/contents/../../../../user/repos";
        assert_eq!(
            url::Url::parse(traversed).unwrap().as_str(),
            "https://api.github.com/user/repos"
        );
        assert!(encode_repo_path("../../../../user/repos").is_err());
    }
}

mod list_dir {
    use super::*;

    fn entry(path: &str, kind: &str) -> DirEntry {
        DirEntry {
            path: path.into(),
            kind: kind.into(),
        }
    }

    // The contents endpoint answers with an object for a file and an array for
    // a directory, and only the array is a listing.
    #[tokio::test]
    async fn returns_the_entries_of_a_directory() {
        let gh = fake_fetch(vec![(
            "/repos/o/r/contents/src",
            json!([
                { "path": "src/a.ts", "type": "file" },
                { "path": "src/lib", "type": "dir" },
            ]),
        )]);
        assert_eq!(
            gh.list_dir("o", "r", "src", &"a".repeat(40)).await.unwrap(),
            vec![entry("src/a.ts", "file"), entry("src/lib", "dir")]
        );
    }

    #[tokio::test]
    async fn treats_a_path_that_is_a_file_as_having_no_entries() {
        let gh = fake_fetch(vec![(
            "/repos/o/r/contents/a.ts",
            json!({ "path": "a.ts", "type": "file" }),
        )]);
        assert!(
            gh.list_dir("o", "r", "a.ts", &"a".repeat(40))
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn treats_a_missing_directory_as_having_no_entries() {
        let gh = fake_fetch(vec![]);
        assert!(
            gh.list_dir("o", "r", "nope", &"a".repeat(40))
                .await
                .unwrap()
                .is_empty()
        );
    }

    // The repository root is the empty path, which must not leave a double
    // slash in the URL.
    #[tokio::test]
    async fn addresses_the_repository_root_without_an_empty_path_segment() {
        let urls = Recorder::<String>::default();
        let seen = urls.clone();
        let gh = client(move |request| {
            seen.push(request.url.clone());
            response(200, "[]")
        });
        gh.list_dir("o", "r", "", &"a".repeat(40)).await.unwrap();
        assert!(urls.all()[0].contains("/repos/o/r/contents?ref="));
    }
}

mod search_code {
    use super::*;

    #[tokio::test]
    async fn scopes_the_query_to_the_repository_and_returns_matching_fragments() {
        let urls = Recorder::<String>::default();
        let seen = urls.clone();
        let gh = client(move |request| {
            seen.push(request.url.clone());
            ok_json(&json!({
                "items": [{ "path": "src/a.ts", "text_matches": [{ "fragment": "callSite()" }] }],
            }))
        });

        let hits = gh.search_code("o", "r", "callSite", 10).await.unwrap();
        assert_eq!(
            hits,
            vec![CodeHit {
                path: "src/a.ts".into(),
                fragments: vec!["callSite()".into()],
            }]
        );
        assert!(urls.all()[0].contains("callSite%20repo%3Ao%2Fr"));
    }

    #[tokio::test]
    async fn copes_with_a_hit_that_carries_no_fragments() {
        let gh = fake_fetch(vec![(
            "/search/code",
            json!({ "items": [{ "path": "a.ts" }] }),
        )]);
        assert_eq!(
            gh.search_code("o", "r", "q", 10).await.unwrap(),
            vec![CodeHit {
                path: "a.ts".into(),
                fragments: vec![],
            }]
        );
    }
}

fn detail(pr: Value) -> Value {
    serde_json::to_value(to_pr_detail(&pr, None, None)).unwrap()
}

#[test]
fn carries_the_head_commit_onto_the_pr_detail() {
    let d = detail(json!({ "number": 7, "headRefOid": "d".repeat(40) }));
    assert_eq!(d["headSha"], "d".repeat(40));
}

#[test]
fn reports_an_empty_commit_when_the_provider_omits_it() {
    assert_eq!(detail(json!({ "number": 7 }))["headSha"], "");
}

#[test]
fn reports_whether_the_head_branch_lives_in_a_fork() {
    assert_eq!(
        detail(json!({ "number": 7, "isCrossRepository": true }))["fromFork"],
        true
    );
    assert_eq!(detail(json!({ "number": 7 }))["fromFork"], false);
}

// DIRTY is how GitHub's merge state names conflicts; the review header reads both.
#[test]
fn reports_conflicts_from_either_the_mergeable_verdict_or_the_merge_state() {
    assert_eq!(
        detail(json!({ "number": 7, "mergeable": "CONFLICTING" }))["hasConflicts"],
        true
    );
    assert_eq!(
        detail(json!({ "number": 7, "mergeable": "UNKNOWN", "mergeStateStatus": "DIRTY" }))["hasConflicts"],
        true
    );
    assert_eq!(
        detail(json!({ "number": 7, "mergeable": "MERGEABLE", "mergeStateStatus": "BEHIND" }))["hasConflicts"],
        false
    );
    let computing = detail(json!({ "number": 7 }));
    assert_eq!(computing["mergeable"], "UNKNOWN");
    assert_eq!(computing["hasConflicts"], false);
}
