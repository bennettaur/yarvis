//! Tests for `PrCodeSource`. Ported from `sidecar/src/pr/source.test.ts`.
//! GitHub is the loopback fake from the GitHub route tests and Azure the fake
//! transport from the Azure ones, standing in for the sidecar's stub clients.

use serde_json::json;
use yarvis_forge::github::create_github_client;
use yarvis_server::features::azure::azure_client;
use yarvis_server::features::pr::source::{AzurePrSource, GithubPrSource, pr_source_for};
use yarvis_server::features::pr::types::PrRef;

use crate::azure::{configured, setup as azure_setup};
use crate::github::{Seen, env_has_github_token, json_reply, setup};

fn gh_ref() -> PrRef {
    PrRef::Github {
        owner: "o".into(),
        repo: "r".into(),
        number: 7,
    }
}

fn az_ref() -> PrRef {
    PrRef::Azure {
        org: "acme".into(),
        project: "Shop".into(),
        repo: "web".into(),
        pr_id: 7,
    }
}

/// The detail query's answer, naming `head` as the PR's head commit.
fn detail_reply(head: &str) -> serde_json::Value {
    json!({ "data": { "repository": { "pullRequest": {
        "number": 7, "headRefOid": head, "headRefName": "feature", "baseRefName": "main",
    } } } })
}

fn graphql_calls(seen: &[Seen]) -> usize {
    seen.iter().filter(|s| s.path == "/graphql").count()
}

fn file_listing_calls(seen: &[Seen]) -> usize {
    seen.iter()
        .filter(|s| s.path == "/repos/o/r/pulls/7/files")
        .count()
}

// --- githubPrSource ---

#[tokio::test]
async fn github_source_rejects_a_ref_from_the_other_provider() {
    let (api, _) = setup(Some("t")).await;
    let client = create_github_client(api.state.forge.github_config(), "t");
    let err = GithubPrSource::new(client, az_ref()).err().unwrap();
    assert!(err.contains("expected a github ref"));
}

// Every file read needs the head commit, and re-fetching the PR on each of a
// dozen tool calls would spend the run on one repeated request.
#[tokio::test]
async fn fetches_the_pr_detail_once_however_many_reads_follow() {
    let (api, fake) = setup(Some("t")).await;
    let head = "a".repeat(40);
    let reply = detail_reply(&head);
    fake.answer(move |seen| match seen.path.as_str() {
        "/graphql" => json_reply(200, &reply),
        _ => json_reply(200, &json!([])),
    });
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    source.read_file("a.ts").await.unwrap();
    source.read_file("b.ts").await.unwrap();
    source.list_dir("src").await.unwrap();
    assert_eq!(graphql_calls(&fake.seen()), 1);
}

#[tokio::test]
async fn reads_files_at_the_head_commit() {
    let (api, fake) = setup(Some("t")).await;
    let head = "b".repeat(40);
    let reply = detail_reply(&head);
    fake.answer(move |seen| match seen.path.as_str() {
        "/graphql" => json_reply(200, &reply),
        _ => json_reply(200, &json!("x")),
    });
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    source.read_file("a.ts").await.unwrap();
    let seen = fake.seen();
    let read = seen
        .iter()
        .find(|s| s.path == "/repos/o/r/contents/a.ts")
        .expect("the file was read");
    assert_eq!(read.query, format!("ref={head}"));
}

// GitHub ships every patch in the file listing, so a per-file diff is a
// lookup rather than a request.
#[tokio::test]
async fn takes_a_changed_files_diff_from_the_file_listing() {
    let (api, fake) = setup(Some("t")).await;
    fake.always(json!([
        { "filename": "a.ts", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@" }
    ]));
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    let file = source.file_diff("a.ts").await.unwrap();
    assert_eq!(file.patch.as_deref(), Some("@@"));
}

// The listing carries every changed file's full patch, so re-fetching it per
// diff read would pull the whole PR diff over the wire once per tool call.
#[tokio::test]
async fn fetches_the_file_listing_once_however_many_diffs_are_read() {
    let (api, fake) = setup(Some("t")).await;
    fake.always(json!([
        { "filename": "a.ts", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@ a" },
        { "filename": "b.ts", "status": "modified", "additions": 1, "deletions": 0, "patch": "@@ b" },
    ]));
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    source.files().await.unwrap();
    source.file_diff("a.ts").await.unwrap();
    source.file_diff("b.ts").await.unwrap();
    source.file_diff("a.ts").await.unwrap();
    assert_eq!(file_listing_calls(&fake.seen()), 1);
}

#[tokio::test]
async fn says_so_when_asked_for_a_file_the_pull_request_does_not_change() {
    let (api, fake) = setup(Some("t")).await;
    fake.always(json!([]));
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    let err = source.file_diff("a.ts").await.unwrap_err();
    assert!(err.to_string().contains("is not changed"));
}

// The scope is stated on the tool so a caller can qualify its findings:
// GitHub only indexes the default branch, so a symbol the PR introduces
// will not turn up.
#[tokio::test]
async fn declares_that_search_does_not_cover_the_pull_requests_head() {
    let (api, _) = setup(Some("t")).await;
    let source = pr_source_for(&api.state, &gh_ref()).await.unwrap();
    assert!(source.search_scope().contains("default branch"));
}

#[tokio::test]
async fn needs_a_github_token() {
    if env_has_github_token() {
        return;
    }
    let (api, _) = setup(None).await;
    let err = pr_source_for(&api.state, &gh_ref()).await.err().unwrap();
    assert_eq!(err, "github token not configured");
}

// --- azurePrSource ---

#[tokio::test]
async fn azure_source_rejects_a_ref_from_the_other_provider() {
    let (api, _, _dir) = configured().await;
    let client = azure_client(&api.state).await.unwrap().unwrap();
    let err = AzurePrSource::new(client, gh_ref()).err().unwrap();
    assert!(err.contains("expected an azure ref"));
}

// The Azure client already holds the organization, so the ref it takes is
// the project/repo/id triple without it.
#[tokio::test]
async fn drops_the_organization_when_calling_the_client() {
    let (api, fake, _dir) = configured().await;
    let source = pr_source_for(&api.state, &az_ref()).await.unwrap();
    let _ = source.files().await;
    let url = &fake.calls()[0].url;
    assert!(
        url.starts_with(
            "https://dev.azure.com/acme/Shop/_apis/git/repositories/web/pullRequests/7"
        ),
        "{url}"
    );
}

#[tokio::test]
async fn passes_an_unavailable_search_straight_through_as_none() {
    let (api, fake, _dir) = configured().await;
    // Azure answers this way when the code search extension isn't installed.
    fake.answer(404);
    let source = pr_source_for(&api.state, &az_ref()).await.unwrap();
    assert!(source.search_code("q", None).await.unwrap().is_none());
}

#[tokio::test]
async fn refuses_a_ref_in_an_organization_other_than_the_configured_one() {
    let (api, _, _dir) = configured().await;
    let other = PrRef::Azure {
        org: "elsewhere".into(),
        project: "Shop".into(),
        repo: "web".into(),
        pr_id: 7,
    };
    let err = pr_source_for(&api.state, &other).await.err().unwrap();
    assert_eq!(
        err,
        "pull request belongs to a different azure organization"
    );
}

#[tokio::test]
async fn refuses_an_org_url_that_isnt_azure_devops() {
    let (api, _, _dir) = azure_setup(Some("pat"), Some("http://evil.example.com")).await;
    let err = pr_source_for(&api.state, &az_ref()).await.err().unwrap();
    assert_eq!(err, "invalid azure org url");
}
