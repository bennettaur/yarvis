//! GitHub is a local server whose answers each test sets, recording every
//! request; Azure DevOps is a fake transport answering per URL. Views are a
//! local `Views` per test rather than the process's, so tests running in
//! parallel don't share them.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::{Request as HttpRequest, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response as HttpResponse};
use chrono::{DateTime, Utc};
use futures_util::future::BoxFuture;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_forge::azure::{AzureDevOpsClient, ClientError, Request, Response, Transport};
use yarvis_forge::github::{GithubClient, GithubConfig, GithubEndpoints, create_github_client};
use yarvis_server::features::work_streams::service::{
    CreateStreamInput, UpdateOptions, UpdateStreamInput, create_stream, get_stream, update_stream,
};
use yarvis_server::features::work_streams::ship::{ShipPr, initial_ship};
use yarvis_server::features::work_streams::types::{ShipStage, WorkStreamShip, WorkStreamStatus};
use yarvis_server::features::workspaces::poller::{
    MAX_AGENT_LINKED_PRS, PollCandidate, PollerClients, PrLinkError, RefreshMode, Views,
    detect_workspace_prs_with, due_refresh_in, link_workspace_pr_with, poll_due_repos_in,
    poll_once, reconcile_orphans, refresh_workspace_prs_with, seed_workspace_pr,
    unlink_workspace_pr, wake_for_ship_merges,
};
use yarvis_server::features::workspaces::service::{PrLocator, find_workspace_for_pr};

use crate::common::features::{Api, clone_path};

// --- Fakes -------------------------------------------------------------------

/// A status and JSON body a fake answers with.
type Reply = (u16, Value);

fn ok(body: Value) -> Reply {
    (200, body)
}

#[derive(Clone, Debug)]
struct Seen {
    path: String,
    query: String,
    body: Value,
}

impl Seen {
    /// The request as the fakes saw it: path and query in one string.
    fn url(&self) -> String {
        if self.query.is_empty() {
            self.path.clone()
        } else {
            format!("{}?{}", self.path, self.query)
        }
    }
}

type Answer = Arc<dyn Fn(&Seen) -> Reply + Send + Sync>;

/// What a fake GitHub was asked.
#[derive(Clone, Default)]
struct Asked(Arc<Mutex<Vec<Seen>>>);

impl Asked {
    fn urls(&self) -> Vec<String> {
        self.0.lock().unwrap().iter().map(Seen::url).collect()
    }

    /// Each GraphQL query's variables.
    fn queries(&self) -> Vec<Value> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.path == "/graphql")
            .map(|s| s.body["variables"].clone())
            .collect()
    }

    /// Every REST path asked for.
    fn rest(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.path != "/graphql")
            .map(|s| s.path.clone())
            .collect()
    }
}

async fn serve_github(
    State((asked, answer)): State<(Asked, Answer)>,
    request: HttpRequest,
) -> HttpResponse {
    let (parts, body) = request.into_parts();
    let body: Bytes = body.collect().await.unwrap().to_bytes();
    let seen = Seen {
        path: parts.uri.path().to_string(),
        query: parts.uri.query().unwrap_or_default().to_string(),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    };
    asked.0.lock().unwrap().push(seen.clone());
    let (status, body) = answer(&seen);
    (
        StatusCode::from_u16(status).unwrap(),
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

/// A GitHub client pointed at a local server answering through `answer`.
async fn fake_github(
    answer: impl Fn(&Seen) -> Reply + Send + Sync + 'static,
) -> (GithubClient, Asked) {
    let asked = Asked::default();
    let answer: Answer = Arc::new(answer);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .fallback(serve_github)
        .with_state((asked.clone(), answer));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let endpoints = GithubEndpoints::loopback(&base, &format!("{base}/graphql")).unwrap();
    let client = create_github_client(&GithubConfig::new(endpoints), "test-token");
    (client, asked)
}

/// A GitHub client whose every request, keyed by URL, is answered by
/// `handlers`. GraphQL gets the same `{}`, which reads as GraphQL being unable
/// to answer, so `poll_once` tests built on this run the per-repo reads the
/// poller falls back to for branches.
async fn client_with(
    handlers: impl Fn(&str) -> Reply + Send + Sync + 'static,
) -> (GithubClient, Asked) {
    fake_github(move |seen| handlers(&seen.url())).await
}

/// A GitHub client whose GraphQL endpoint answers through `graphql`; any REST
/// path gets a 404. `Asked` records each query's variables and REST path.
async fn graphql_client(
    graphql: impl Fn(&Value) -> Value + Send + Sync + 'static,
) -> (GithubClient, Asked) {
    fake_github(move |seen| {
        if seen.path == "/graphql" {
            ok(graphql(&seen.body["variables"]))
        } else {
            (404, json!({}))
        }
    })
    .await
}

fn github(gh: GithubClient) -> PollerClients {
    PollerClients {
        github: Some(gh),
        azure: None,
    }
}

fn azure(az: AzureDevOpsClient) -> PollerClients {
    PollerClients {
        github: None,
        azure: Some(az),
    }
}

/// An Azure transport answering each request by its URL.
struct UrlAzure(Box<dyn Fn(&str) -> Reply + Send + Sync>);

impl Transport for UrlAzure {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Response, ClientError>> {
        let (status, body) = (self.0)(&request.url);
        Box::pin(async move {
            Ok(Response {
                status,
                body: body.to_string().into_bytes(),
            })
        })
    }
}

/// An Azure DevOps client whose requests, keyed by URL, are answered by
/// `handlers`, on org `acme` at dev.azure.com unless `org_url` says otherwise.
fn azure_client_with(
    handlers: impl Fn(&str) -> Reply + Send + Sync + 'static,
) -> AzureDevOpsClient {
    azure_client_on("https://dev.azure.com/acme", handlers)
}

fn azure_client_on(
    org_url: &str,
    handlers: impl Fn(&str) -> Reply + Send + Sync + 'static,
) -> AzureDevOpsClient {
    AzureDevOpsClient::with_transport(
        "test-token",
        org_url,
        Arc::new(UrlAzure(Box::new(handlers))),
    )
    .unwrap()
}

/// An Azure PR read by id from branch `feature/x`; any other id is a 404.
fn azure_by_id(number: i64) -> AzureDevOpsClient {
    azure_client_with(move |url| {
        if url.contains(&format!("/pullRequests/{number}")) {
            return ok(json!({
                "pullRequestId": number,
                "status": "active",
                "mergeStatus": "succeeded",
                "sourceRefName": "refs/heads/feature/x",
                "lastMergeSourceCommit": { "commitId": "e".repeat(40) },
                "repository": {
                    "name": "web",
                    "webUrl": "https://dev.azure.com/acme/Shop/_git/web",
                    "project": { "name": "Shop" },
                },
            }));
        }
        if url.contains("/pullRequests/") {
            return (404, json!({}));
        }
        if url.contains("/pullrequests?") {
            return ok(json!({ "value": [] }));
        }
        ok(json!({}))
    })
}

// --- Payloads ----------------------------------------------------------------

/// A pulls-list item as returned by `GET /repos/:o/:r/pulls?head=`.
fn pull_item(number: i64, state: &str) -> Value {
    json!({
        "number": number,
        "title": "t",
        "html_url": format!("https://github.com/acme/widget/pull/{number}"),
        "user": { "login": "me" },
        "draft": false,
        "state": state,
        "created_at": "2026-01-01",
        "updated_at": "2026-01-02",
    })
}

fn checks(runs: &[(&str, &str)]) -> Value {
    let runs: Vec<Value> = runs
        .iter()
        .map(|(status, conclusion)| json!({ "status": status, "conclusion": conclusion }))
        .collect();
    json!({ "check_runs": runs })
}

/// A `GET /pulls/:n/reviews` payload; the poller asks for it on every open PR.
/// Reviewers are project members, since only their verdicts count.
fn reviews(states: &[&str]) -> Value {
    states
        .iter()
        .enumerate()
        .map(|(i, state)| {
            json!({ "state": state, "user": { "login": format!("r{i}") }, "author_association": "MEMBER" })
        })
        .collect()
}

/// An open PR as the batched poll query returns it, with one failing check.
fn polled_pr(number: i64) -> Value {
    json!({
        "number": number,
        "url": format!("https://github.com/o/r/pull/{number}"),
        "isDraft": false,
        "state": "OPEN",
        "merged": false,
        "mergeable": "MERGEABLE",
        "mergeStateStatus": "CLEAN",
        "headRefOid": "abc",
        "headRefName": "yarvis/a",
        "closedAt": null,
        "headRepositoryOwner": { "login": "oa" },
        "commits": {
            "nodes": [{
                "commit": {
                    "statusCheckRollup": {
                        "contexts": {
                            "nodes": [{ "__typename": "CheckRun", "status": "COMPLETED", "conclusion": "FAILURE" }],
                        },
                    },
                },
            }],
        },
        "reviews": { "nodes": [] },
    })
}

/// `base` with `patch`'s keys laid over it.
fn with(mut base: Value, patch: Value) -> Value {
    for (k, v) in patch.as_object().unwrap() {
        base[k] = v.clone();
    }
    base
}

// --- Database ----------------------------------------------------------------

/// Seeds one active workspace with one ready repo `r<suffix>` on
/// `yarvis/<suffix>`. The clone URL defaults to a GitHub remote; pass an Azure
/// URL to exercise routing.
async fn seed_ready_repo(db: &PgPool, suffix: &str) -> Uuid {
    seed_ready_repo_at(
        db,
        suffix,
        &format!("git@github.com:o{suffix}/r{suffix}.git"),
    )
    .await
}

async fn seed_ready_repo_at(db: &PgPool, suffix: &str, clone_url: &str) -> Uuid {
    let repo: Uuid = sqlx::query_scalar(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
         VALUES ($1, $2, $1, $3, $4) RETURNING id",
    )
    .bind(format!("r{suffix}"))
    .bind(format!("o{suffix}"))
    .bind(clone_url)
    .bind(clone_path(db, &format!("primary-{suffix}")))
    .fetch_one(db)
    .await
    .unwrap();
    let ws = insert_workspace(db, suffix, "active").await;
    insert_workspace_repo(
        db,
        ws,
        repo,
        &format!("yarvis/{suffix}"),
        &format!("/tmp/{suffix}/r{suffix}"),
    )
    .await
}

async fn insert_workspace(db: &PgPool, slug: &str, status: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO workspaces (name, slug, root_path, status)
         VALUES ($1, $1, $2, $3::text::workspace_status) RETURNING id",
    )
    .bind(slug)
    .bind(format!("/tmp/{slug}"))
    .bind(status)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn insert_workspace_repo(
    db: &PgPool,
    ws: Uuid,
    repo: Uuid,
    branch: &str,
    path: &str,
) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path, status)
         VALUES ($1, $2, $3, 'main', $4, 'ready') RETURNING id",
    )
    .bind(ws)
    .bind(repo)
    .bind(branch)
    .bind(path)
    .fetch_one(db)
    .await
    .unwrap()
}

/// The columns a test sets on a cache row it seeds; the rest take their defaults.
#[derive(Default)]
struct Seed {
    pr_state: Option<&'static str>,
    review_decision: Option<&'static str>,
    head_branch: Option<&'static str>,
    dismissed: bool,
    last_polled_at: Option<DateTime<Utc>>,
}

/// Inserts a cache row for `number`.
async fn insert_pr(db: &PgPool, wr: Uuid, number: i32, seed: Seed) {
    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_state, review_decision,
             head_branch, dismissed, last_polled_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(wr)
    .bind(number)
    .bind(seed.pr_state)
    .bind(seed.review_decision)
    .bind(seed.head_branch)
    .bind(seed.dismissed)
    .bind(seed.last_polled_at)
    .execute(db)
    .await
    .unwrap();
}

fn open() -> Seed {
    Seed {
        pr_state: Some("open"),
        ..Seed::default()
    }
}

async fn add_extra_worktree(db: &PgPool, wr: Uuid, branch: &str, path: &str) {
    sqlx::query("INSERT INTO workspace_extra_worktrees (workspace_repo_id, branch, worktree_path) VALUES ($1, $2, $3)")
        .bind(wr)
        .bind(branch)
        .bind(path)
        .execute(db)
        .await
        .unwrap();
}

/// A workspace repo's cached PR rows, by number, as JSON with snake_case keys.
async fn pr_rows(db: &PgPool, wr: Uuid) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT row_to_json(p)::jsonb FROM workspace_repo_pr p
         WHERE workspace_repo_id = $1 ORDER BY pr_number",
    )
    .bind(wr)
    .fetch_all(db)
    .await
    .unwrap()
}

/// The first of a workspace repo's cached PR rows.
async fn pr_row(db: &PgPool, wr: Uuid) -> Value {
    pr_rows(db, wr)
        .await
        .into_iter()
        .next()
        .expect("a cached PR row")
}

/// When a workspace repo's branches were last searched, and why that failed if it did.
async fn searched_at(db: &PgPool, wr: Uuid) -> (Option<DateTime<Utc>>, Option<String>) {
    sqlx::query_as("SELECT prs_polled_at, prs_poll_error FROM workspace_repos WHERE id = $1")
        .bind(wr)
        .fetch_one(db)
        .await
        .unwrap()
}

/// The search outcome of each seeded repo that was searched at all.
async fn searched(db: &PgPool, wrs: &[Uuid]) -> Vec<(Option<DateTime<Utc>>, Option<String>)> {
    let mut out = Vec::new();
    for wr in wrs {
        let row = searched_at(db, *wr).await;
        if row.0.is_some() {
            out.push(row);
        }
    }
    out
}

/// The workspace id a seeded workspace repo belongs to.
async fn workspace_of(db: &PgPool, wr: Uuid) -> Uuid {
    sqlx::query_scalar("SELECT workspace_id FROM workspace_repos WHERE id = $1")
        .bind(wr)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn workspace_by_slug(db: &PgPool, slug: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM workspaces WHERE slug = $1")
        .bind(slug)
        .fetch_one(db)
        .await
        .unwrap()
}

/// The numbers of a workspace repo's linked PRs, the unlinked ones left out.
async fn linked_numbers(db: &PgPool, wr: Uuid) -> Vec<i32> {
    sqlx::query_scalar(
        "SELECT pr_number FROM workspace_repo_pr
         WHERE workspace_repo_id = $1 AND NOT dismissed ORDER BY pr_number",
    )
    .bind(wr)
    .fetch_all(db)
    .await
    .unwrap()
}

/// A workspace's status and error.
async fn workspace_state(db: &PgPool, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT status::text, error FROM workspaces WHERE id = $1")
        .bind(id)
        .fetch_one(db)
        .await
        .unwrap()
}

fn always_branch(_: &PollCandidate) -> Option<RefreshMode> {
    Some(RefreshMode::Branch)
}

/// `poll_once` with a filter that searches every repo.
async fn poll(db: &PgPool, clients: &PollerClients) {
    poll_once(db, clients, &always_branch, None).await.unwrap();
}

fn branch_or_number(c: &PollCandidate) -> Option<RefreshMode> {
    Some(if c.pr_number.is_none() {
        RefreshMode::Branch
    } else {
        RefreshMode::Number
    })
}

fn only_number(_: &PollCandidate) -> Option<RefreshMode> {
    Some(RefreshMode::Number)
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn at_ms(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap()
}

// --- pollOnce ----------------------------------------------------------------

#[tokio::test]
async fn caches_the_pr_failing_check_rollup_for_a_ready_repo() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let (gh, _) = client_with(|path| {
        if path.contains("head=") {
            return ok(json!([pull_item(7, "open")]));
        }
        if path.contains("/reviews") {
            return ok(reviews(&[]));
        }
        if path.contains("/pulls/7") {
            return ok(json!({
                "state": "open",
                "merged": false,
                "mergeable": true,
                "mergeable_state": "clean",
                "head": { "sha": "abc" },
            }));
        }
        if path.contains("/check-runs") {
            return ok(checks(&[
                ("completed", "success"),
                ("completed", "failure"),
            ]));
        }
        ok(json!({}))
    })
    .await;

    poll(db, &github(gh)).await;

    let row = pr_row(db, wr).await;
    assert_eq!(row["pr_number"], 7);
    assert_eq!(row["pr_state"], "open");
    assert_eq!(row["check_rollup"], "failure");
    assert_eq!(
        row["checks"],
        json!({ "total": 2, "success": 1, "failure": 1, "pending": 0 })
    );
    assert_eq!(row["last_error"], Value::Null);
}

#[tokio::test]
async fn counts_ci_reported_only_through_commit_statuses() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let (gh, _) = client_with(|path| {
        if path.contains("head=") {
            return ok(json!([pull_item(7, "open")]));
        }
        if path.contains("/reviews") {
            return ok(reviews(&[]));
        }
        if path.contains("/pulls/7") {
            return ok(json!({ "state": "open", "merged": false, "head": { "sha": "abc" } }));
        }
        if path.contains("/check-runs") {
            return ok(checks(&[]));
        }
        if path.contains("/commits/abc/status") {
            return ok(json!({ "statuses": [{ "context": "ci/jenkins", "state": "failure" }] }));
        }
        ok(json!({}))
    })
    .await;

    poll(db, &github(gh)).await;
    let row = pr_row(db, wr).await;
    assert_eq!(row["check_rollup"], "failure");
    assert_eq!(
        row["checks"],
        json!({ "total": 1, "success": 0, "failure": 1, "pending": 0 })
    );
}

#[tokio::test]
async fn derives_a_pending_rollup_when_checks_are_still_running() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let (gh, _) = client_with(|path| {
        if path.contains("head=") {
            return ok(json!([pull_item(7, "open")]));
        }
        if path.contains("/reviews") {
            return ok(reviews(&[]));
        }
        if path.contains("/pulls/7") {
            return ok(json!({ "state": "open", "merged": false, "head": { "sha": "abc" } }));
        }
        if path.contains("/check-runs") {
            return ok(checks(&[("completed", "success"), ("in_progress", "")]));
        }
        ok(json!({}))
    })
    .await;

    poll(db, &github(gh)).await;
    assert_eq!(pr_row(db, wr).await["check_rollup"], "pending");
}

// The behavior under test: a follow-up push that retriggers a failing check
// restarts it as `in_progress`; the rollup must report `pending` (work not
// finalized) rather than the stale `failure` from before the push. The
// failing count is still preserved on the row so the UI can surface "1
// failing · N running" alongside the rollup.
#[tokio::test]
async fn derives_pending_not_failure_when_both_failing_and_running_checks_coexist() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let (gh, _) = client_with(|path| {
        if path.contains("head=") {
            return ok(json!([pull_item(7, "open")]));
        }
        if path.contains("/reviews") {
            return ok(reviews(&[]));
        }
        if path.contains("/pulls/7") {
            return ok(json!({ "state": "open", "merged": false, "head": { "sha": "abc" } }));
        }
        if path.contains("/check-runs") {
            return ok(checks(&[
                ("completed", "success"),
                ("completed", "failure"),
                ("in_progress", ""),
            ]));
        }
        ok(json!({}))
    })
    .await;

    poll(db, &github(gh)).await;
    let row = pr_row(db, wr).await;
    assert_eq!(row["check_rollup"], "pending");
    assert_eq!(
        row["checks"],
        json!({ "total": 3, "success": 1, "failure": 1, "pending": 1 })
    );
}

#[tokio::test]
async fn records_a_no_pr_state_when_no_pr_exists_for_the_branch() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let (gh, _) = client_with(|path| {
        ok(if path.contains("head=") {
            json!([])
        } else {
            json!({})
        })
    })
    .await;

    poll(db, &github(gh)).await;

    assert_eq!(pr_rows(db, wr).await, Vec::<Value>::new());
    let (polled_at, error) = searched_at(db, wr).await;
    assert!(polled_at.is_some());
    assert_eq!(error, None);
}

#[tokio::test]
async fn marks_a_merged_prs_state_as_merged() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let asked_for_reviews = Arc::new(AtomicBool::new(false));
    let asked = asked_for_reviews.clone();
    let (gh, _) = client_with(move |path| {
        if path.contains("head=") {
            return ok(json!([pull_item(9, "closed")]));
        }
        if path.contains("/reviews") {
            asked.store(true, Ordering::SeqCst);
            return ok(reviews(&["APPROVED"]));
        }
        if path.contains("/pulls/9") {
            return ok(json!({
                "state": "closed",
                "merged": true,
                "mergeable": null,
                "mergeable_state": "clean",
                "head": { "sha": "z" },
            }));
        }
        if path.contains("/check-runs") {
            return ok(checks(&[]));
        }
        ok(json!({}))
    })
    .await;

    poll(db, &github(gh)).await;
    let row = pr_row(db, wr).await;
    assert!(!asked_for_reviews.load(Ordering::SeqCst)); // nothing is waiting on review any more
    assert_eq!(row["review_decision"], Value::Null);
    assert_eq!(row["pr_state"], "merged");
    assert_eq!(row["head_sha"], "z"); // what archive measures unpushed work from
    assert_eq!(row["check_rollup"], "none");
}

#[tokio::test]
async fn caches_the_reviewers_verdict_on_an_open_pr() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let (gh, _) = client_with(|path| {
        if path.contains("head=") {
            return ok(json!([pull_item(7, "open")]));
        }
        if path.contains("/reviews") {
            return ok(reviews(&["APPROVED", "COMMENTED"]));
        }
        if path.contains("/pulls/7") {
            return ok(json!({ "state": "open", "merged": false, "head": { "sha": "abc" } }));
        }
        if path.contains("/check-runs") {
            return ok(checks(&[]));
        }
        ok(json!({}))
    })
    .await;

    poll(db, &github(gh)).await;

    assert_eq!(pr_row(db, wr).await["review_decision"], "approved");
}

#[tokio::test]
async fn leaves_the_verdict_unknown_on_a_draft_pr_rather_than_asking_for_it() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let asked_for_reviews = Arc::new(AtomicBool::new(false));
    let asked = asked_for_reviews.clone();
    let (gh, _) = client_with(move |path| {
        if path.contains("head=") {
            return ok(json!([with(
                pull_item(7, "open"),
                json!({ "draft": true })
            )]));
        }
        if path.contains("/reviews") {
            asked.store(true, Ordering::SeqCst);
            return ok(reviews(&["APPROVED"]));
        }
        if path.contains("/pulls/7") {
            return ok(json!({ "state": "open", "merged": false, "head": { "sha": "abc" } }));
        }
        if path.contains("/check-runs") {
            return ok(checks(&[]));
        }
        ok(json!({}))
    })
    .await;

    poll(db, &github(gh)).await;

    assert!(!asked_for_reviews.load(Ordering::SeqCst));
    assert_eq!(pr_row(db, wr).await["review_decision"], Value::Null);
}

#[tokio::test]
async fn keeps_a_linked_pr_that_a_search_of_the_branch_no_longer_finds() {
    // Linked by number, or its branch was renamed: it stays the workspace's PR.
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    insert_pr(
        db,
        wr,
        4,
        Seed {
            review_decision: Some("approved"),
            ..open()
        },
    )
    .await;
    let (gh, _) = client_with(|path| {
        ok(if path.contains("head=") {
            json!([])
        } else {
            json!({})
        })
    })
    .await;

    poll(db, &github(gh)).await;

    let numbers: Vec<Value> = pr_rows(db, wr)
        .await
        .iter()
        .map(|r| r["pr_number"].clone())
        .collect();
    assert_eq!(numbers, vec![json!(4)]);
}

#[tokio::test]
async fn keeps_polling_the_rest_of_a_repo_when_the_verdict_cant_be_read() {
    // A token without pull-request read on this repo 403s the reviews call. The
    // check rollup is the part the user is watching, so it must still land.
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let (gh, _) = client_with(|path| {
        if path.contains("head=") {
            return ok(json!([pull_item(7, "open")]));
        }
        if path.contains("/reviews") {
            return (403, json!({}));
        }
        if path.contains("/pulls/7") {
            return ok(json!({ "state": "open", "merged": false, "head": { "sha": "abc" } }));
        }
        if path.contains("/check-runs") {
            return ok(checks(&[("completed", "failure")]));
        }
        ok(json!({}))
    })
    .await;

    poll(db, &github(gh)).await;

    let row = pr_row(db, wr).await;
    assert_eq!(row["check_rollup"], "failure");
    assert_eq!(row["review_decision"], Value::Null);
    assert_eq!(row["last_error"], Value::Null);
}

#[tokio::test]
async fn records_a_per_repo_error_and_keeps_polling_the_rest_of_the_cycle() {
    let api = Api::new().await;
    let db = api.db();
    let a = seed_ready_repo(db, "a").await;
    let b = seed_ready_repo(db, "b").await;
    // Repo a's lookup 500s; repo b succeeds. The cycle must finish both.
    let (gh, _) = client_with(|path| {
        if path.contains("/ra/") && path.contains("head=") {
            return (500, json!({}));
        }
        if path.contains("head=") {
            return ok(json!([pull_item(3, "open")]));
        }
        if path.contains("/reviews") {
            return ok(reviews(&[]));
        }
        if path.contains("/pulls/3") {
            return ok(json!({ "state": "open", "merged": false, "head": { "sha": "s" } }));
        }
        if path.contains("/check-runs") {
            return ok(checks(&[]));
        }
        ok(json!({}))
    })
    .await;

    poll(db, &github(gh)).await;

    // Repo a has no cache row, so a failed search records its error on the
    // workspace repo, which is what this checks.
    let (_, error_a) = searched_at(db, a).await;
    assert!(error_a.is_some());
    assert_eq!(pr_row(db, b).await["pr_number"], 3); // the loop continued past a's failure
}

#[tokio::test]
async fn caches_an_azure_repos_pr_by_routing_on_the_clone_url() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo_at(db, "z", "https://dev.azure.com/acme/Shop/_git/web").await;
    let az = azure_client_with(|url| {
        ok(if url.contains("/repositories/web/pullrequests") {
            json!({
                "value": [{
                    "pullRequestId": 55,
                    "status": "active",
                    "isDraft": false,
                    "mergeStatus": "succeeded",
                    "lastMergeSourceCommit": { "commitId": "d".repeat(40) },
                    "reviewers": [{ "displayName": "Ada", "vote": 10 }],
                    "repository": {
                        "name": "web",
                        "webUrl": "https://dev.azure.com/acme/Shop/_git/web",
                        "project": { "name": "Shop" },
                    },
                }],
            })
        } else {
            json!({})
        })
    });

    poll(db, &azure(az)).await;

    let row = pr_row(db, wr).await;
    assert_eq!(row["pr_number"], 55);
    assert_eq!(row["pr_state"], "open");
    assert_eq!(
        row["pr_url"],
        "https://dev.azure.com/acme/Shop/_git/web/pullrequest/55"
    );
    assert_eq!(row["head_sha"], "d".repeat(40));
    assert_eq!(row["check_rollup"], "none");
    assert_eq!(row["review_decision"], "approved");
    assert_eq!(row["last_error"], Value::Null);
}

/// An active Azure PR on project `proj-1`, as the branch lookup returns it.
fn azure_pr() -> Value {
    json!({
        "value": [{
            "pullRequestId": 57,
            "status": "active",
            "mergeStatus": "succeeded",
            "repository": { "name": "web", "project": { "name": "Shop", "id": "proj-1" } },
        }],
    })
}

#[tokio::test]
async fn rolls_an_azure_prs_checks_up_from_its_ci_policies() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo_at(db, "z", "https://dev.azure.com/acme/Shop/_git/web").await;
    let az = azure_client_with(|url| {
        if url.contains("/repositories/web/pullrequests") {
            return ok(azure_pr());
        }
        if url.contains("/policy/evaluations") {
            return ok(json!({
                "value": [
                    {
                        "status": "approved",
                        "configuration": { "type": { "id": "0609b952-1397-4640-95ec-e00a01b2c241" } },
                    },
                    {
                        "status": "rejected",
                        "configuration": { "type": { "id": "x" }, "settings": { "statusName": "sonar" } },
                    },
                    // Not CI: a reviewer policy must not turn the rollup red.
                    { "status": "rejected", "configuration": { "type": { "id": "reviewers" } } },
                ],
            }));
        }
        ok(json!({}))
    });

    poll(db, &azure(az)).await;

    let row = pr_row(db, wr).await;
    assert_eq!(row["check_rollup"], "failure");
    assert_eq!(
        row["checks"],
        json!({ "total": 2, "success": 1, "failure": 1, "pending": 0 })
    );
}

#[tokio::test]
async fn keeps_refreshing_an_azure_pr_whose_policies_the_token_cant_read() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo_at(db, "z", "https://dev.azure.com/acme/Shop/_git/web").await;
    let az = azure_client_with(|url| {
        if url.contains("/repositories/web/pullrequests") {
            return ok(azure_pr());
        }
        if url.contains("/policy/evaluations") {
            return (403, json!({}));
        }
        ok(json!({}))
    });

    poll(db, &azure(az)).await;

    let row = pr_row(db, wr).await;
    assert_eq!(row["pr_number"], 57);
    assert_eq!(row["check_rollup"], "none");
    assert_eq!(row["checks"], Value::Null);
    assert_eq!(row["last_error"], Value::Null);
}

#[tokio::test]
async fn leaves_an_azure_prs_checks_unknown_when_its_project_id_is_missing() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo_at(db, "z", "https://dev.azure.com/acme/Shop/_git/web").await;
    let asked_for_policies = Arc::new(AtomicBool::new(false));
    let asked = asked_for_policies.clone();
    let az = azure_client_with(move |url| {
        if url.contains("/repositories/web/pullrequests") {
            return ok(json!({
                "value": [{ "pullRequestId": 58, "status": "active", "repository": { "name": "web" } }],
            }));
        }
        if url.contains("/policy/evaluations") {
            asked.store(true, Ordering::SeqCst);
        }
        ok(json!({}))
    });

    poll(db, &azure(az)).await;

    let row = pr_row(db, wr).await;
    assert!(!asked_for_policies.load(Ordering::SeqCst));
    assert_eq!(row["check_rollup"], "none");
    assert_eq!(row["checks"], Value::Null);
}

#[tokio::test]
async fn leaves_an_approved_azure_drafts_verdict_unknown_as_githubs_path_does() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo_at(db, "z", "https://dev.azure.com/acme/Shop/_git/web").await;
    let az = azure_client_with(|url| {
        ok(if url.contains("/repositories/web/pullrequests") {
            json!({
                "value": [{
                    "pullRequestId": 56,
                    "status": "active",
                    "isDraft": true,
                    "mergeStatus": "succeeded",
                    "repository": { "name": "web", "project": { "name": "Shop" } },
                    "reviewers": [{ "displayName": "Ada", "vote": 10 }],
                }],
            })
        } else {
            json!({})
        })
    });

    poll(db, &azure(az)).await;

    let row = pr_row(db, wr).await;
    assert_eq!(row["is_draft"], true);
    assert_eq!(row["review_decision"], Value::Null);
}

#[tokio::test]
async fn records_a_no_pr_state_for_an_azure_branch_with_no_open_pr_yet() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo_at(db, "z", "https://dev.azure.com/acme/Shop/_git/web").await;
    let az = azure_client_with(|_| ok(json!({ "value": [] })));

    poll(db, &azure(az)).await;

    assert_eq!(pr_rows(db, wr).await, Vec::<Value>::new());
    let (polled_at, error) = searched_at(db, wr).await;
    assert!(polled_at.is_some());
    assert_eq!(error, None);
}

#[tokio::test]
async fn matches_a_legacy_visualstudio_com_repo_to_its_subdomain_org_client() {
    // Regression: a visualstudio.com config org URL must resolve org "acme" (the
    // subdomain), matching the clone URL's org, so the cross-org guard doesn't
    // skip legacy repos. A host-as-org bug ("acme.visualstudio.com") would skip.
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo_at(db, "z", "https://acme.visualstudio.com/Shop/_git/web").await;
    let az = azure_client_on("https://acme.visualstudio.com", |url| {
        ok(if url.contains("/repositories/web/pullrequests") {
            json!({ "value": [{ "pullRequestId": 7, "status": "active", "repository": { "name": "web" } }] })
        } else {
            json!({})
        })
    });

    poll(db, &azure(az)).await;

    assert_eq!(pr_row(db, wr).await["pr_number"], 7);
}

#[tokio::test]
async fn skips_an_azure_repo_in_a_different_org_than_the_configured_client() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo_at(db, "z", "https://dev.azure.com/other-org/Shop/_git/web").await;
    let queried = Arc::new(AtomicBool::new(false));
    let q = queried.clone();
    let az = azure_client_with(move |url| {
        if url.contains("/pullrequests") {
            q.store(true, Ordering::SeqCst);
        }
        ok(json!({ "value": [] }))
    });

    poll(db, &azure(az)).await;

    assert!(!queried.load(Ordering::SeqCst));
    assert!(pr_rows(db, wr).await.is_empty()); // untouched — no client for its org
}

#[tokio::test]
async fn backs_off_the_whole_cycle_on_a_429_rate_limit() {
    let api = Api::new().await;
    let db = api.db();
    let a = seed_ready_repo(db, "a").await;
    let b = seed_ready_repo(db, "b").await;
    // Both repos would 429; the cycle must abort after the first, so only one
    // is ever marked searched (poll order across the two repos is unspecified).
    let (gh, _) = client_with(|path| {
        if path.contains("head=") {
            (429, json!({}))
        } else {
            ok(json!({}))
        }
    })
    .await;

    poll(db, &github(gh)).await;

    let rows = searched(db, &[a, b]).await;
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].1.as_deref().unwrap().contains("429"),
        "{:?}",
        rows[0].1
    );
}

#[tokio::test]
async fn backs_off_the_whole_cycle_on_a_403_github_says_is_a_rate_limit() {
    let api = Api::new().await;
    let db = api.db();
    let a = seed_ready_repo(db, "a").await;
    let b = seed_ready_repo(db, "b").await;
    let (gh, _) = client_with(|path| {
        if path.contains("head=") {
            (403, json!({ "message": "API rate limit exceeded" }))
        } else {
            ok(json!({}))
        }
    })
    .await;

    poll(db, &github(gh)).await;

    assert_eq!(searched(db, &[a, b]).await.len(), 1);
}

#[tokio::test]
async fn keeps_polling_the_other_repos_when_one_403s_for_access_not_a_rate_limit() {
    let api = Api::new().await;
    let db = api.db();
    let a = seed_ready_repo(db, "a").await;
    let b = seed_ready_repo(db, "b").await;
    let (gh, _) = client_with(|path| {
        if path.contains("head=") {
            (
                403,
                json!({ "message": "Resource protected by organization SAML enforcement" }),
            )
        } else {
            ok(json!({}))
        }
    })
    .await;

    poll(db, &github(gh)).await;

    let rows = searched(db, &[a, b]).await;
    assert_eq!(rows.len(), 2);
    assert!(
        rows[0].1.as_deref().unwrap().contains("SAML"),
        "{:?}",
        rows[0].1
    );
}

// --- isDueForRefresh ---------------------------------------------------------

/// Halfway through a quarter-hour window, which known PRs are read on.
fn due_now() -> i64 {
    DateTime::parse_from_rfc3339("2026-10-30T12:07:30Z")
        .unwrap()
        .timestamp_millis()
}

/// A stable id for a named workspace ("w", "other", ...).
fn ws(name: &str) -> Uuid {
    let mut bytes = [0u8; 16];
    bytes[..name.len()].copy_from_slice(name.as_bytes());
    Uuid::from_bytes(bytes)
}

fn polled_ago(ms: i64) -> Option<DateTime<Utc>> {
    Some(at_ms(due_now() - ms))
}

/// A branch with a PR in `pr_state`, or with none when it is `None`.
fn candidate(
    workspace: &str,
    pr_state: Option<&'static str>,
    last_polled_at: Option<DateTime<Utc>>,
) -> PollCandidate<'static> {
    PollCandidate {
        workspace_id: ws(workspace),
        pr_number: pr_state.map(|_| 7),
        pr_state,
        last_polled_at,
    }
}

fn due(
    views: &Views,
    workspace: &str,
    pr_state: Option<&'static str>,
    last_polled_at: Option<DateTime<Utc>>,
) -> bool {
    due_refresh_in(
        views,
        &candidate(workspace, pr_state, last_polled_at),
        due_now(),
    )
    .is_some()
}

fn mode(views: &Views, workspace: &str, pr_state: Option<&'static str>) -> Option<RefreshMode> {
    due_refresh_in(views, &candidate(workspace, pr_state, None), due_now())
}

fn viewing(workspace: &str, at: i64) -> Views {
    let mut views = Views::default();
    views.mark_workspace(&ws(workspace).to_string(), at);
    views
}

fn listing(at: i64) -> Views {
    let mut views = Views::default();
    views.mark_list(at);
    views
}

#[test]
fn skips_a_branch_with_no_pr_while_nothing_is_on_screen() {
    assert!(!due(&Views::default(), "w", None, None));
}

#[test]
fn re_reads_every_known_pr_once_per_quarter_hour_whether_or_not_its_on_screen() {
    let views = Views::default();
    for pr_state in ["open", "closed"] {
        // 12:02:30 is in this window; 11:57:30 is in the last one.
        assert!(!due(&views, "w", Some(pr_state), polled_ago(5 * 60_000)));
        assert!(due(&views, "w", Some(pr_state), polled_ago(10 * 60_000)));
    }
}

#[test]
fn brings_known_prs_read_at_different_times_due_on_the_same_tick() {
    let views = Views::default();
    assert!(due(&views, "a", Some("open"), polled_ago(21 * 60_000)));
    assert!(due(&views, "b", Some("open"), polled_ago(8 * 60_000)));
}

#[test]
fn reads_a_known_pr_by_number_while_only_the_list_is_on_screen() {
    let views = listing(due_now());
    assert_eq!(mode(&views, "w", Some("open")), Some(RefreshMode::Number));
}

#[test]
fn never_refreshes_a_merged_pr_nobody_is_looking_at() {
    let views = listing(due_now());
    assert!(!due(&views, "w", Some("merged"), None));
}

#[test]
fn re_reads_a_known_pr_by_number_and_searches_a_branch_on_screen() {
    assert_eq!(
        mode(&Views::default(), "w", Some("open")),
        Some(RefreshMode::Number)
    );
    let views = viewing("w", due_now());
    assert_eq!(mode(&views, "w", Some("open")), Some(RefreshMode::Number));
    assert_eq!(mode(&views, "w", None), Some(RefreshMode::Branch));
}

#[test]
fn refreshes_the_open_workspaces_pr_about_once_a_minute() {
    let views = viewing("w", due_now() - 10_000);
    assert!(!due(&views, "w", Some("open"), polled_ago(30_000)));
    // A poll stamped as its provider call finished is due on the tick a minute later.
    assert!(due(&views, "w", Some("open"), polled_ago(55_000)));
}

#[test]
fn polls_a_viewed_repo_with_nothing_cached_yet_straight_away() {
    let views = viewing("w", due_now());
    assert!(due(&views, "w", None, None));
}

#[test]
fn refreshes_a_branch_with_no_pr_yet_at_the_open_workspaces_pace() {
    let views = viewing("w", due_now());
    assert!(due(&views, "w", None, polled_ago(60_000)));
}

#[test]
fn leaves_other_workspaces_branches_alone_while_one_is_open() {
    let views = viewing("w", due_now());
    assert!(!due(&views, "other", None, None));
    assert!(!due(&views, "other", Some("open"), polled_ago(60_000)));
}

#[test]
fn drops_a_workspace_back_to_the_slow_pace_a_minute_after_its_last_read() {
    let views = viewing("w", due_now() - 60_000);
    assert!(!due(&views, "w", None, None));
    assert!(!due(&views, "w", Some("open"), polled_ago(60_000)));
    assert!(due(&views, "w", Some("open"), polled_ago(10 * 60_000)));
}

#[test]
fn searches_the_lists_branches_once_per_quarter_hour_with_the_known_prs_reads() {
    let views = listing(due_now());
    // 12:02:30 is in this window; 11:57:30 is in the last one.
    assert!(!due(&views, "listed", None, polled_ago(5 * 60_000)));
    assert!(due(&views, "listed", None, polled_ago(10 * 60_000)));
    assert_eq!(mode(&views, "listed", None), Some(RefreshMode::Branch));
}

#[test]
fn stops_looking_for_new_prs_a_minute_after_the_list_was_last_read() {
    let views = listing(due_now() - 60_000);
    assert!(!due(&views, "listed", None, None));
}

#[test]
fn keeps_the_open_workspace_at_its_own_pace_while_the_list_is_also_on_screen() {
    let mut views = listing(due_now());
    views.mark_workspace(&ws("w").to_string(), due_now());
    assert!(due(&views, "w", Some("open"), polled_ago(90_000)));
}

#[test]
fn refreshes_a_closed_pr_in_the_open_workspace_every_fifteen_minutes() {
    let views = viewing("w", due_now());
    assert!(!due(&views, "w", Some("closed"), polled_ago(10 * 60_000)));
    assert!(due(&views, "w", Some("closed"), polled_ago(15 * 60_000)));
}

#[test]
fn never_re_reads_a_merged_pr_even_in_the_open_workspace() {
    let views = viewing("w", due_now());
    assert!(!due(&views, "w", Some("merged"), polled_ago(60 * 60_000)));
}

// --- pollOnce with a due filter ----------------------------------------------

#[tokio::test]
async fn calls_the_provider_only_for_the_repos_the_filter_accepts() {
    let api = Api::new().await;
    let db = api.db();
    seed_ready_repo(db, "a").await;
    seed_ready_repo(db, "b").await;
    let skipped = workspace_by_slug(db, "b").await;
    let (gh, asked) = client_with(|path| {
        ok(if path.contains("head=") {
            json!([])
        } else {
            json!({})
        })
    })
    .await;

    let filter =
        move |c: &PollCandidate| (c.workspace_id != skipped).then_some(RefreshMode::Branch);
    poll_once(db, &github(gh), &filter, None).await.unwrap();

    let urls = asked.urls();
    assert!(urls.iter().any(|p| p.contains("/oa/ra/")));
    assert!(!urls.iter().any(|p| p.contains("/ob/rb/")));
}

#[tokio::test]
async fn reads_each_repos_cached_poll_time_to_decide_whether_its_due() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let ws_id = workspace_by_slug(db, "x").await;
    let now = now_ms();
    let mut views = Views::default();
    views.mark_workspace(&ws_id.to_string(), now);
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let (gh, _) = client_with(move |path| {
        counter.fetch_add(1, Ordering::SeqCst);
        ok(if path.contains("head=") {
            json!([])
        } else {
            json!({})
        })
    })
    .await;
    let clients = github(gh);
    let searched_ago = |ms: i64| {
        sqlx::query("UPDATE workspace_repos SET prs_polled_at = $2 WHERE id = $1")
            .bind(wr)
            .bind(at_ms(now - ms))
            .execute(db)
    };
    let filter = |c: &PollCandidate| due_refresh_in(&views, c, now);

    searched_ago(20_000).await.unwrap();
    poll_once(db, &clients, &filter, None).await.unwrap();
    assert_eq!(asked.load(Ordering::SeqCst), 0);

    searched_ago(2 * 60_000).await.unwrap();
    poll_once(db, &clients, &filter, None).await.unwrap();
    assert!(asked.load(Ordering::SeqCst) > 0);
    let polled_at = searched_at(db, wr).await.0.unwrap();
    assert!(polled_at.timestamp_millis() >= now);
}

// --- batched GitHub reads ----------------------------------------------------

#[tokio::test]
async fn reads_branches_in_one_request_and_known_prs_in_another() {
    let api = Api::new().await;
    let db = api.db();
    let branch_wr = seed_ready_repo(db, "a").await;
    let known_wr = seed_ready_repo(db, "b").await;
    insert_pr(db, known_wr, 12, open()).await;
    let (gh, asked) = graphql_client(|variables| {
        if variables.get("b0").is_some() {
            json!({ "data": { "p0": { "pullRequests": { "nodes": [polled_pr(5)] } } } })
        } else {
            json!({ "data": { "p0": { "pullRequest": with(polled_pr(12), json!({ "state": "CLOSED", "merged": true })) } } })
        }
    })
    .await;

    poll_once(db, &github(gh), &branch_or_number, None)
        .await
        .unwrap();

    // Both repos' branches are searched in one request; b's known PR, which
    // the search didn't find, is read by number in a second.
    assert_eq!(
        asked.queries(),
        vec![
            json!({ "o0": "oa", "r0": "ra", "b0": "yarvis/a", "o1": "ob", "r1": "rb", "b1": "yarvis/b" }),
            json!({ "o0": "ob", "r0": "rb", "n0": 12 }),
        ]
    );
    assert_eq!(asked.rest(), Vec::<String>::new());
    let branch_row = pr_row(db, branch_wr).await;
    assert_eq!(branch_row["pr_number"], 5);
    assert_eq!(branch_row["pr_state"], "open");
    assert_eq!(branch_row["check_rollup"], "failure");
    assert_eq!(branch_row["review_decision"], "review_required");
    let known_row = pr_row(db, known_wr).await;
    assert_eq!(known_row["pr_number"], 12);
    assert_eq!(known_row["pr_state"], "merged");
    assert_eq!(known_row["head_sha"], "abc");
    assert_eq!(known_row["review_decision"], Value::Null);
}

#[tokio::test]
async fn records_one_repos_error_without_failing_the_rest_of_the_batch() {
    let api = Api::new().await;
    let db = api.db();
    let ok_wr = seed_ready_repo(db, "a").await;
    let gone_wr = seed_ready_repo(db, "b").await;
    let (gh, _) = graphql_client(|_| {
        json!({
            "data": { "p0": { "pullRequests": { "nodes": [polled_pr(5)] } }, "p1": null },
            "errors": [{ "type": "NOT_FOUND", "path": ["p1"], "message": "Could not resolve to a Repository" }],
        })
    })
    .await;

    poll(db, &github(gh)).await;

    let ok_row = pr_row(db, ok_wr).await;
    assert_eq!(ok_row["pr_number"], 5);
    assert_eq!(ok_row["last_error"], Value::Null);
    assert_eq!(searched_at(db, ok_wr).await.1, None);
    let gone_error = searched_at(db, gone_wr).await.1.unwrap();
    assert!(gone_error.contains("Not found"), "{gone_error}");
}

#[tokio::test]
async fn waits_out_a_spent_graphql_limit_without_rest_while_azure_carries_on() {
    let api = Api::new().await;
    let db = api.db();
    let branch_wr = seed_ready_repo(db, "a").await;
    let known_wr = seed_ready_repo(db, "b").await;
    insert_pr(db, known_wr, 12, open()).await;
    let azure_wr = seed_ready_repo_at(db, "z", "https://dev.azure.com/acme/Shop/_git/web").await;
    let (gh, asked) = graphql_client(|_| {
        json!({ "data": null, "errors": [{ "type": "RATE_LIMITED", "message": "API rate limit exceeded" }] })
    })
    .await;
    let az = azure_client_with(|u| {
        ok(if u.contains("/pullrequests") {
            json!({ "value": [] })
        } else {
            json!({})
        })
    });
    let clients = PollerClients {
        github: Some(gh),
        azure: Some(az),
    };

    poll_once(db, &clients, &branch_or_number, None)
        .await
        .unwrap();

    assert_eq!(asked.queries().len(), 1); // the known-PR read never goes out
    assert_eq!(asked.rest(), Vec::<String>::new());
    assert_eq!(searched_at(db, branch_wr).await.0, None);
    assert_eq!(pr_row(db, known_wr).await["last_polled_at"], Value::Null);
    assert!(searched_at(db, azure_wr).await.0.is_some());
}

#[tokio::test]
async fn records_a_batch_wide_refusal_on_every_repo_in_it_without_rest() {
    let api = Api::new().await;
    let db = api.db();
    let a = seed_ready_repo(db, "a").await;
    let b = seed_ready_repo(db, "b").await;
    let (gh, asked) = graphql_client(|_| {
        json!({
            "data": null,
            "errors": [{ "type": "FORBIDDEN", "message": "Resource protected by organization SAML enforcement" }],
        })
    })
    .await;

    poll(db, &github(gh)).await;

    assert_eq!(asked.rest(), Vec::<String>::new());
    for wr in [a, b] {
        let error = searched_at(db, wr).await.1.unwrap();
        assert!(error.contains("SAML"), "{error}");
    }
}

#[tokio::test]
async fn reads_the_open_workspace_one_repo_at_a_time_when_graphql_cant_answer() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    let (gh, asked) = graphql_client(|_| json!({})).await;

    poll(db, &github(gh)).await;

    // The per-repo read reaches REST once GraphQL fails it too.
    assert!(asked.rest().iter().any(|p| p.ends_with("/pulls")));
    assert!(searched_at(db, wr).await.1.is_some());
}

#[tokio::test]
async fn leaves_known_prs_for_the_next_window_when_graphql_cant_answer() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    insert_pr(db, wr, 12, open()).await;
    let (gh, asked) = graphql_client(|_| json!({})).await;

    poll_once(db, &github(gh), &only_number, None)
        .await
        .unwrap();

    assert_eq!(asked.rest(), Vec::<String>::new());
    let row = pr_row(db, wr).await;
    let error = row["last_error"].as_str().unwrap();
    assert!(error.contains("empty"), "{error}");
    assert_eq!(row["pr_number"], 12);
}

#[tokio::test]
async fn caches_each_batch_as_its_read_so_a_later_one_failing_costs_only_itself() {
    let api = Api::new().await;
    let db = api.db();
    for i in 0..26 {
        let wr = seed_ready_repo(db, &format!("k{i}")).await;
        insert_pr(db, wr, i + 1, open()).await;
    }
    let (gh, asked) = graphql_client(|variables| {
        if variables.as_object().unwrap().len() / 3 == 25 {
            let data: serde_json::Map<String, Value> = (0..25)
                .map(|i| (format!("p{i}"), json!({ "pullRequest": polled_pr(i + 1) })))
                .collect();
            json!({ "data": data })
        } else {
            json!({ "data": null, "errors": [{ "type": "RATE_LIMITED", "message": "API rate limit exceeded" }] })
        }
    })
    .await;

    poll_once(db, &github(gh), &only_number, None)
        .await
        .unwrap();

    assert_eq!(asked.queries().len(), 2);
    let read: Vec<Value> = sqlx::query_scalar(
        "SELECT row_to_json(p)::jsonb FROM workspace_repo_pr p WHERE last_polled_at IS NOT NULL",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(read.len(), 25);
    assert!(read.iter().all(|r| r["check_rollup"] == "failure"));
}

// --- refreshWorkspacePrs -----------------------------------------------------

#[tokio::test]
async fn reads_the_named_workspaces_branches_unless_they_were_polled_since_fresh_since() {
    let api = Api::new().await;
    let db = api.db();
    let stale = seed_ready_repo(db, "a").await;
    let recent = seed_ready_repo(db, "c").await;
    let other = seed_ready_repo(db, "b").await;
    let fresh_since = Utc::now() - chrono::Duration::seconds(30);
    insert_pr(
        db,
        stale,
        5,
        Seed {
            last_polled_at: Some(Utc::now() - chrono::Duration::minutes(5)),
            ..Seed::default()
        },
    )
    .await;
    insert_pr(
        db,
        recent,
        6,
        Seed {
            last_polled_at: Some(Utc::now()),
            ..Seed::default()
        },
    )
    .await;
    sqlx::query("UPDATE workspace_repos SET prs_polled_at = now() WHERE id = $1")
        .bind(recent)
        .execute(db)
        .await
        .unwrap();
    let named = [
        workspace_by_slug(db, "a").await,
        workspace_by_slug(db, "c").await,
    ];
    let (gh, asked) = graphql_client(
        |_| json!({ "data": { "p0": { "pullRequests": { "nodes": [polled_pr(5)] } } } }),
    )
    .await;

    refresh_workspace_prs_with(db, &github(gh), &named, fresh_since)
        .await
        .unwrap();

    assert_eq!(
        asked.queries(),
        vec![json!({ "o0": "oa", "r0": "ra", "b0": "yarvis/a" })]
    );
    assert_eq!(pr_row(db, stale).await["check_rollup"], "failure");
    assert!(pr_rows(db, other).await.is_empty());
}

// --- pollDueRepos ------------------------------------------------------------

#[tokio::test]
async fn re_reads_a_known_pr_nobody_is_looking_at_once_its_window_has_turned() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "x").await;
    insert_pr(
        db,
        wr,
        12,
        Seed {
            last_polled_at: Some(Utc::now() - chrono::Duration::minutes(20)),
            ..open()
        },
    )
    .await;
    let (gh, asked) =
        graphql_client(|_| json!({ "data": { "p0": { "pullRequest": polled_pr(12) } } })).await;

    poll_due_repos_in(db, &github(gh), &Views::default(), now_ms())
        .await
        .unwrap();

    assert_eq!(
        asked.queries(),
        vec![json!({ "o0": "ox", "r0": "rx", "n0": 12 })]
    );
    assert_eq!(pr_row(db, wr).await["check_rollup"], "failure");
}

#[tokio::test]
async fn asks_the_provider_only_about_the_repos_in_the_workspace_the_user_has_open() {
    let api = Api::new().await;
    let db = api.db();
    seed_ready_repo(db, "a").await;
    seed_ready_repo(db, "b").await;
    let open = workspace_by_slug(db, "a").await;
    let now = now_ms();
    let mut views = Views::default();
    views.mark_workspace(&open.to_string(), now);
    let (gh, asked) = client_with(|path| {
        ok(if path.contains("head=") {
            json!([])
        } else {
            json!({})
        })
    })
    .await;

    poll_due_repos_in(db, &github(gh), &views, now)
        .await
        .unwrap();

    let urls = asked.urls();
    assert!(urls.iter().any(|p| p.contains("/oa/ra/")));
    assert!(!urls.iter().any(|p| p.contains("/ob/rb/")));
}

// --- reconcileOrphans --------------------------------------------------------

async fn insert_workspace_updated(
    db: &PgPool,
    slug: &str,
    status: &str,
    error: Option<&str>,
    minutes_ago: i32,
) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO workspaces (name, slug, root_path, status, error, updated_at)
         VALUES ($1, $1, $2, $3::text::workspace_status, $4, now() - make_interval(mins => $5))
         RETURNING id",
    )
    .bind(slug)
    .bind(format!("/tmp/{slug}"))
    .bind(status)
    .bind(error)
    .bind(minutes_ago)
    .fetch_one(db)
    .await
    .unwrap()
}

#[tokio::test]
async fn errors_a_stranded_creating_workspace_but_leaves_a_fresh_one() {
    let api = Api::new().await;
    let db = api.db();
    let stranded = insert_workspace_updated(db, "old", "creating", None, 5).await;
    let fresh = insert_workspace(db, "new", "creating").await;

    reconcile_orphans(db).await.unwrap();

    assert_eq!(workspace_state(db, stranded).await.0, "error");
    assert_eq!(workspace_state(db, fresh).await.0, "creating"); // within the age margin, untouched
}

#[tokio::test]
async fn keeps_an_interrupted_archive_in_the_archive_flow_and_leaves_a_failed_one_alone() {
    let api = Api::new().await;
    let db = api.db();
    let interrupted = insert_workspace_updated(db, "a", "archiving", None, 5).await;
    let failed = insert_workspace_updated(
        db,
        "b",
        "archiving",
        Some("one or more worktrees could not be removed"),
        5,
    )
    .await;

    reconcile_orphans(db).await.unwrap();

    let (status, error) = workspace_state(db, interrupted).await;
    assert_eq!(status, "archiving");
    assert!(error.unwrap().contains("archive again"));
    let (status, error) = workspace_state(db, failed).await;
    assert_eq!(status, "archiving");
    assert_eq!(
        error.as_deref(),
        Some("one or more worktrees could not be removed")
    );
}

#[tokio::test]
async fn leaves_an_archive_that_may_still_be_running_alone() {
    let api = Api::new().await;
    let db = api.db();
    let running = insert_workspace(db, "c", "archiving").await;

    reconcile_orphans(db).await.unwrap();

    assert_eq!(
        workspace_state(db, running).await,
        ("archiving".to_string(), None)
    );
}

// --- several PRs per repo ----------------------------------------------------

/// A PR as the batched search returns it, on `branch`, closed at `closed_at`
/// (`None` while open).
fn searched_pr(number: i64, branch: &str, closed_at: Option<&str>) -> Value {
    let mut pr = with(
        polled_pr(number),
        json!({ "headRefName": branch, "closedAt": closed_at }),
    );
    if closed_at.is_some() {
        pr = with(pr, json!({ "state": "MERGED", "merged": true }));
    }
    pr
}

#[tokio::test]
async fn keeps_every_pr_found_on_the_repos_own_branch_and_on_its_added_worktrees_branches() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    add_extra_worktree(db, wr, "stack-2", "/tmp/a/ra-stack-2").await;
    let later = (Utc::now() + chrono::Duration::seconds(60)).to_rfc3339();
    let (gh, asked) = graphql_client(move |_| {
        json!({
            "data": {
                // A PR reopened on the same branch after the first merged.
                "p0": {
                    "pullRequests": { "nodes": [searched_pr(5, "yarvis/a", None), searched_pr(4, "yarvis/a", Some(&later))] },
                },
                "p1": { "pullRequests": { "nodes": [searched_pr(9, "stack-2", None)] } },
            },
        })
    })
    .await;

    poll(db, &github(gh)).await;

    let first = &asked.queries()[0];
    assert_eq!(first["b0"], "yarvis/a");
    assert_eq!(first["b1"], "stack-2");
    let rows: Vec<Value> = pr_rows(db, wr)
        .await
        .iter()
        .map(|r| json!([r["pr_number"], r["head_branch"], r["pr_state"]]))
        .collect();
    assert_eq!(
        rows,
        vec![
            json!([4, "yarvis/a", "merged"]),
            json!([5, "yarvis/a", "open"]),
            json!([9, "stack-2", "open"]),
        ]
    );
}

#[tokio::test]
async fn leaves_out_a_pr_that_closed_before_its_branch_joined_the_workspace() {
    // An earlier use of the same branch name, not this workspace's work.
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    let (gh, _) = graphql_client(|_| {
        json!({
            "data": {
                "p0": { "pullRequests": { "nodes": [searched_pr(3, "yarvis/a", Some("2020-01-01T00:00:00Z"))] } },
            },
        })
    })
    .await;

    poll(db, &github(gh)).await;

    assert!(pr_rows(db, wr).await.is_empty());
}

#[tokio::test]
async fn doesnt_bring_back_or_refresh_a_pr_the_user_unlinked() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    insert_pr(
        db,
        wr,
        5,
        Seed {
            dismissed: true,
            ..open()
        },
    )
    .await;
    let (gh, asked) = graphql_client(|_| {
        json!({ "data": { "p0": { "pullRequests": { "nodes": [searched_pr(5, "yarvis/a", None)] } } } })
    })
    .await;

    poll(db, &github(gh)).await;

    assert_eq!(asked.queries().len(), 1); // the search, but no number read of the unlinked PR
    assert_eq!(pr_row(db, wr).await["dismissed"], true);
    assert_eq!(linked_numbers(db, wr).await, Vec::<i32>::new());
}

#[tokio::test]
async fn reads_a_known_azure_pr_by_id() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo_at(db, "z", "https://dev.azure.com/acme/Shop/_git/web").await;
    insert_pr(db, wr, 55, Seed::default()).await;

    poll_once(db, &azure(azure_by_id(55)), &only_number, None)
        .await
        .unwrap();

    let row = pr_row(db, wr).await;
    assert_eq!(row["pr_number"], 55);
    assert_eq!(row["pr_state"], "open");
    assert_eq!(row["head_branch"], "feature/x");
    assert_eq!(
        row["pr_url"],
        "https://dev.azure.com/acme/Shop/_git/web/pullrequest/55"
    );
    assert_eq!(row["last_error"], Value::Null);
}

// --- linking and unlinking ---------------------------------------------------

#[tokio::test]
async fn links_a_pr_by_number_beside_the_ones_the_repo_has() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    insert_pr(db, wr, 7, Seed::default()).await;
    let (gh, _) =
        graphql_client(|_| json!({ "data": { "p0": { "pullRequest": polled_pr(42) } } })).await;

    let pr = link_workspace_pr_with(db, &github(gh), workspace_of(db, wr).await, wr, 42, true)
        .await
        .unwrap();

    assert_eq!(pr.pr_number, 42);
    assert_eq!(pr.head_branch.as_deref(), Some("yarvis/a"));
    assert_eq!(linked_numbers(db, wr).await, vec![7, 42]);
}

#[tokio::test]
async fn links_an_unlinked_pr_again_only_when_the_user_asks() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    let workspace_id = workspace_of(db, wr).await;
    insert_pr(
        db,
        wr,
        42,
        Seed {
            dismissed: true,
            ..Seed::default()
        },
    )
    .await;
    let (gh, _) =
        graphql_client(|_| json!({ "data": { "p0": { "pullRequest": polled_pr(42) } } })).await;
    let clients = github(gh);

    // The workspace's agent links with relink off, and must not undo the unlink.
    let refused = link_workspace_pr_with(db, &clients, workspace_id, wr, 42, false)
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("the user unlinked #42"),
        "{refused}"
    );
    assert_eq!(linked_numbers(db, wr).await, Vec::<i32>::new());

    link_workspace_pr_with(db, &clients, workspace_id, wr, 42, true)
        .await
        .unwrap();
    assert_eq!(linked_numbers(db, wr).await, vec![42]);
}

#[tokio::test]
async fn keeps_a_known_head_branch_when_a_later_read_comes_back_without_one() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    insert_pr(
        db,
        wr,
        42,
        Seed {
            head_branch: Some("stack-2"),
            ..Seed::default()
        },
    )
    .await;
    let (gh, _) = graphql_client(|_| {
        json!({ "data": { "p0": { "pullRequest": with(polled_pr(42), json!({ "headRefName": "" })) } } })
    })
    .await;

    poll_once(db, &github(gh), &only_number, None)
        .await
        .unwrap();

    let row = pr_row(db, wr).await;
    assert_eq!(row["head_branch"], "stack-2");
    assert_eq!(row["check_rollup"], "failure");
}

#[tokio::test]
async fn refuses_a_pr_the_provider_doesnt_have() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    let (gh, _) = graphql_client(|_| json!({ "data": { "p0": { "pullRequest": null } } })).await;

    let refused = link_workspace_pr_with(db, &github(gh), workspace_of(db, wr).await, wr, 42, true)
        .await
        .unwrap_err();

    assert!(matches!(refused, PrLinkError::Refused(_)), "{refused:?}");
    assert_eq!(linked_numbers(db, wr).await, Vec::<i32>::new());
}

#[tokio::test]
async fn wont_let_the_agent_link_a_forks_pr_or_more_than_its_cap() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    let workspace_id = workspace_of(db, wr).await;
    let (fork, _) = graphql_client(|_| {
        json!({
            "data": {
                "p0": {
                    "pullRequest": with(polled_pr(42), json!({
                        "isCrossRepository": true,
                        "headRepositoryOwner": { "login": "forker" },
                    })),
                },
            },
        })
    })
    .await;
    let fork = github(fork);
    let refused = link_workspace_pr_with(db, &fork, workspace_id, wr, 42, false)
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("comes from a fork"),
        "{refused}"
    );
    // The user may still link it, and it is kept apart from the repo's own branch.
    link_workspace_pr_with(db, &fork, workspace_id, wr, 42, true)
        .await
        .unwrap();
    assert_eq!(pr_row(db, wr).await["head_branch"], "forker:yarvis/a");

    // With #42 above, this leaves room for exactly one more.
    for i in 0..MAX_AGENT_LINKED_PRS as i32 - 2 {
        insert_pr(db, wr, 100 + i, Seed::default()).await;
    }
    let (own, _) = graphql_client(|variables| {
        let number = variables["n0"].as_i64().unwrap();
        json!({ "data": { "p0": { "pullRequest": polled_pr(number) } } })
    })
    .await;
    let own = github(own);
    link_workspace_pr_with(db, &own, workspace_id, wr, 7, false)
        .await
        .unwrap();
    let refused = link_workspace_pr_with(db, &own, workspace_id, wr, 8, false)
        .await
        .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("ask the user to unlink some first"),
        "{refused}"
    );
}

#[tokio::test]
async fn re_reads_every_pr_of_a_repo_at_the_link_limit_in_batches() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    for i in 0..MAX_AGENT_LINKED_PRS as i32 {
        insert_pr(db, wr, 100 + i, Seed::default()).await;
    }
    let (gh, asked) = graphql_client(|variables| {
        let data: serde_json::Map<String, Value> = (0..)
            .map_while(|i| {
                let number = variables[format!("n{i}")].as_i64()?;
                Some((format!("p{i}"), json!({ "pullRequest": polled_pr(number) })))
            })
            .collect();
        json!({ "data": data })
    })
    .await;

    poll_once(db, &github(gh), &|_| Some(RefreshMode::Number), None)
        .await
        .unwrap();

    assert_eq!(asked.queries().len(), 4);
    let read: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM workspace_repo_pr WHERE workspace_repo_id = $1 AND pr_state = 'open'",
    )
    .bind(wr)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(read as usize, MAX_AGENT_LINKED_PRS);
}

#[tokio::test]
async fn refuses_a_repo_from_another_workspace() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    let other_wr = seed_ready_repo(db, "b").await;
    let (gh, asked) = graphql_client(|_| json!({})).await;

    let refused = link_workspace_pr_with(
        db,
        &github(gh),
        workspace_of(db, other_wr).await,
        wr,
        42,
        true,
    )
    .await
    .unwrap_err();

    assert!(matches!(refused, PrLinkError::Refused(_)), "{refused:?}");
    assert_eq!(asked.queries(), Vec::<Value>::new());
}

#[tokio::test]
async fn links_an_azure_pr_by_id_and_refuses_an_id_the_repo_doesnt_have() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo_at(db, "z", "https://dev.azure.com/acme/Shop/_git/web").await;
    let workspace_id = workspace_of(db, wr).await;

    let pr = link_workspace_pr_with(db, &azure(azure_by_id(55)), workspace_id, wr, 55, true)
        .await
        .unwrap();
    assert_eq!(
        pr.pr_url.as_deref(),
        Some("https://dev.azure.com/acme/Shop/_git/web/pullrequest/55")
    );

    let refused = link_workspace_pr_with(db, &azure(azure_by_id(55)), workspace_id, wr, 56, true)
        .await
        .unwrap_err();
    assert!(matches!(refused, PrLinkError::Refused(_)), "{refused:?}");
    assert_eq!(linked_numbers(db, wr).await, vec![55]);
}

#[tokio::test]
async fn seeds_a_pr_unpolled_leaves_a_known_ones_status_alone_and_undoes_an_unlink() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    insert_pr(
        db,
        wr,
        7,
        Seed {
            pr_state: Some("merged"),
            dismissed: true,
            ..Seed::default()
        },
    )
    .await;

    seed_workspace_pr(db, wr, 42, "topic").await.unwrap();
    seed_workspace_pr(db, wr, 7, "topic").await.unwrap();

    let rows = pr_rows(db, wr).await;
    let by_number = |n: i32| rows.iter().find(|r| r["pr_number"] == n).unwrap();
    assert_eq!(by_number(42)["head_branch"], "topic");
    assert_eq!(by_number(42)["last_polled_at"], Value::Null);
    assert_eq!(by_number(42)["dismissed"], false);
    assert_eq!(by_number(7)["pr_state"], "merged");
    assert_eq!(by_number(7)["dismissed"], false);
}

#[tokio::test]
async fn unlinks_a_pr_and_refuses_one_the_repo_doesnt_have() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    let workspace_id = workspace_of(db, wr).await;
    insert_pr(db, wr, 7, Seed::default()).await;
    insert_pr(db, wr, 8, Seed::default()).await;

    unlink_workspace_pr(db, workspace_id, wr, 7).await.unwrap();

    assert_eq!(linked_numbers(db, wr).await, vec![8]);
    // A PR the repo doesn't have is its own variant, which the route answers
    // with a 404.
    let refused = unlink_workspace_pr(db, workspace_id, wr, 99)
        .await
        .unwrap_err();
    assert!(matches!(refused, PrLinkError::NotLinked(_)), "{refused:?}");
}

// --- detectWorkspacePrs ------------------------------------------------------

/// A REST-only client with PRs on each branch named in `prs`.
async fn branches_client(prs: &[(&str, &[i64])]) -> PollerClients {
    let prs: Vec<(String, Vec<i64>)> = prs
        .iter()
        .map(|(b, n)| (b.to_string(), n.to_vec()))
        .collect();
    let head = regex::Regex::new(r"head=[^:]+:([^&]+)").unwrap();
    let number_path = regex::Regex::new(r"/pulls/\d+$").unwrap();
    let (gh, _) = client_with(move |path| {
        let decoded = url::form_urlencoded::parse(path.as_bytes())
            .map(|(k, v)| {
                if v.is_empty() {
                    k.into_owned()
                } else {
                    format!("{k}={v}")
                }
            })
            .collect::<Vec<_>>()
            .join("&");
        if let Some(branch) = head.captures(&decoded).map(|c| c[1].to_string()) {
            let numbers = prs
                .iter()
                .find(|(b, _)| *b == branch)
                .map(|(_, n)| n.clone())
                .unwrap_or_default();
            let items: Vec<Value> = numbers
                .into_iter()
                .map(|n| with(pull_item(n, "open"), json!({ "head": { "ref": branch } })))
                .collect();
            return ok(Value::Array(items));
        }
        if path.contains("/reviews") {
            return ok(reviews(&[]));
        }
        if path.contains("/check-runs") {
            return ok(checks(&[]));
        }
        if number_path.is_match(path) {
            return ok(json!({ "state": "open", "merged": false, "head": { "sha": "abc" } }));
        }
        ok(json!({}))
    })
    .await;
    github(gh)
}

#[tokio::test]
async fn finds_the_prs_on_the_repos_own_branch_and_on_its_added_worktrees_branches() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    add_extra_worktree(db, wr, "stack-2", "/tmp/a/ra-stack-2").await;

    let clients = branches_client(&[("yarvis/a", &[5]), ("stack-2", &[9])]).await;
    let detected = detect_workspace_prs_with(db, &clients, workspace_of(db, wr).await)
        .await
        .unwrap();

    assert_eq!(
        detected,
        vec![json!({
            "workspaceRepoId": wr,
            "prs": [
                { "number": 5, "url": "https://github.com/acme/widget/pull/5", "branch": "yarvis/a" },
                { "number": 9, "url": "https://github.com/acme/widget/pull/9", "branch": "stack-2" },
            ],
        })]
    );
    assert_eq!(linked_numbers(db, wr).await, vec![5, 9]);
}

#[tokio::test]
async fn keeps_a_pr_linked_by_hand_that_no_branch_has() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    insert_pr(db, wr, 42, Seed::default()).await;

    let clients = branches_client(&[]).await;
    detect_workspace_prs_with(db, &clients, workspace_of(db, wr).await)
        .await
        .unwrap();

    assert_eq!(linked_numbers(db, wr).await, vec![42]);
    assert!(searched_at(db, wr).await.0.is_some());
}

#[tokio::test]
async fn doesnt_bring_back_a_pr_the_user_unlinked() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    insert_pr(
        db,
        wr,
        5,
        Seed {
            dismissed: true,
            ..Seed::default()
        },
    )
    .await;

    let clients = branches_client(&[("yarvis/a", &[5])]).await;
    detect_workspace_prs_with(db, &clients, workspace_of(db, wr).await)
        .await
        .unwrap();

    assert_eq!(linked_numbers(db, wr).await, Vec::<i32>::new());
}

#[tokio::test]
async fn refuses_an_archived_workspace() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    let workspace_id = workspace_of(db, wr).await;
    sqlx::query("UPDATE workspaces SET status = 'archived' WHERE id = $1")
        .bind(workspace_id)
        .execute(db)
        .await
        .unwrap();

    let refused = detect_workspace_prs_with(db, &PollerClients::default(), workspace_id)
        .await
        .unwrap_err();
    assert!(matches!(refused, PrLinkError::Refused(_)), "{refused:?}");
}

#[tokio::test]
async fn leaves_out_a_repo_no_provider_can_read() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;

    let detected =
        detect_workspace_prs_with(db, &PollerClients::default(), workspace_of(db, wr).await)
            .await
            .unwrap();
    assert_eq!(detected, Vec::<Value>::new());
    assert_eq!(searched_at(db, wr).await.0, None);
}

// --- which workspace a PR belongs to -----------------------------------------

#[tokio::test]
async fn prefers_the_workspace_whose_own_branch_the_pr_merges_from() {
    // Workspace "a" has the PR linked by number from another branch; "b" is on its branch.
    let api = Api::new().await;
    let db = api.db();
    let linked_wr = seed_ready_repo(db, "a").await;
    let repo_id: Uuid = sqlx::query_scalar("SELECT repo_id FROM workspace_repos WHERE id = $1")
        .bind(linked_wr)
        .fetch_one(db)
        .await
        .unwrap();
    let home = insert_workspace(db, "home", "active").await;
    let home_wr = insert_workspace_repo(db, home, repo_id, "feature", "/tmp/home/ra").await;
    insert_pr(
        db,
        linked_wr,
        7,
        Seed {
            head_branch: Some("feature"),
            ..Seed::default()
        },
    )
    .await;
    insert_pr(
        db,
        home_wr,
        7,
        Seed {
            head_branch: Some("feature"),
            ..Seed::default()
        },
    )
    .await;

    let found = find_workspace_for_pr(
        db,
        &PrLocator::Github {
            owner: "oa".into(),
            repo: "ra".into(),
            number: 7,
        },
    )
    .await
    .unwrap();

    assert_eq!(found.map(|w| w.id), Some(home));
}

#[tokio::test]
async fn is_no_workspaces_once_the_user_unlinked_it() {
    let api = Api::new().await;
    let db = api.db();
    let wr = seed_ready_repo(db, "a").await;
    insert_pr(
        db,
        wr,
        7,
        Seed {
            head_branch: Some("yarvis/a"),
            dismissed: true,
            ..Seed::default()
        },
    )
    .await;

    let found = find_workspace_for_pr(
        db,
        &PrLocator::Github {
            owner: "oa".into(),
            repo: "ra".into(),
            number: 7,
        },
    )
    .await
    .unwrap();
    assert!(found.is_none());
}

// --- Ship merges -------------------------------------------------------------

/// A ship stream for `repo#number` at `stage`.
async fn ship_stream(db: &PgPool, repo: &str, number: i64, stage: ShipStage) -> Uuid {
    let ship = WorkStreamShip {
        stage,
        ..initial_ship(ShipPr {
            repo: repo.into(),
            number,
            url: format!("https://github.com/{repo}/pull/{number}"),
        })
    };
    create_stream(
        db,
        CreateStreamInput {
            ship: Some(ship),
            ..CreateStreamInput::new(format!("Ship {repo}#{number}"))
        },
    )
    .await
    .unwrap()
    .id
}

fn merged() -> Seed {
    Seed {
        pr_state: Some("merged"),
        ..Seed::default()
    }
}

#[tokio::test]
async fn wakes_heads_down_once_for_each_ship_stream_whose_pr_merged_while_it_waited() {
    let api = Api::new().await;
    let db = api.db();
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = wakes.clone();
    api.state
        .heads_down
        .set_merge_wake_handler(Some(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        })));
    let wr = seed_ready_repo(db, "a").await;
    insert_pr(db, wr, 7, merged()).await;
    insert_pr(db, wr, 8, open()).await;
    insert_pr(db, wr, 9, merged()).await;
    let other = seed_ready_repo(db, "b").await;
    insert_pr(db, other, 7, open()).await;
    let first = ship_stream(db, "oa/ra", 7, ShipStage::Merge).await;
    let second = ship_stream(db, "OA/RA", 9, ShipStage::Merge).await;
    // Not merged yet, the same number in another repo, past the merge stage,
    // paused or closed: none of these wake it.
    ship_stream(db, "oa/ra", 8, ShipStage::Merge).await;
    ship_stream(db, "ob/rb", 7, ShipStage::Merge).await;
    ship_stream(db, "oa/ra", 9, ShipStage::Deploy).await;
    for patch in [
        UpdateStreamInput {
            paused: Some(true),
            ..Default::default()
        },
        UpdateStreamInput {
            status: Some(WorkStreamStatus::Done),
            ..Default::default()
        },
    ] {
        let id = ship_stream(db, "oa/ra", 7, ShipStage::Merge).await;
        update_stream(db, id, patch, UpdateOptions::default())
            .await
            .unwrap();
    }

    // Two found in one tick wake it once, since one pass sees both; the repo
    // is matched without case.
    let mut woken_for = HashSet::new();
    wake_for_ship_merges(&api.state, db, &mut woken_for)
        .await
        .unwrap();
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert_eq!(woken_for, HashSet::from([first, second]));

    // Each merge counts once: the next tick doesn't wake for them again.
    wake_for_ship_merges(&api.state, db, &mut woken_for)
        .await
        .unwrap();
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // A stream that moved on drops out; a new one wakes it again.
    let mut deploy = get_stream(db, first).await.unwrap().unwrap().stream.ship;
    if let Some(ship) = deploy.as_mut() {
        ship.stage = ShipStage::Deploy;
    }
    update_stream(
        db,
        first,
        UpdateStreamInput {
            ship: Some(deploy),
            ..Default::default()
        },
        UpdateOptions::default(),
    )
    .await
    .unwrap();
    let third = ship_stream(db, "oa/ra", 9, ShipStage::Merge).await;
    wake_for_ship_merges(&api.state, db, &mut woken_for)
        .await
        .unwrap();
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    assert_eq!(woken_for, HashSet::from([second, third]));

    // An Azure DevOps stream names its repo by organization and project too,
    // so its PR is known by its URL.
    let azure = ship_stream(db, "acme/Shop/ra", 12, ShipStage::Merge).await;
    insert_pr(db, wr, 12, merged()).await;
    let url = "https://dev.azure.com/acme/Shop/_git/ra/pullrequest/12";
    sqlx::query("UPDATE workspace_repo_pr SET pr_url = $1 WHERE pr_number = 12")
        .bind(url)
        .execute(db)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE work_streams SET ship = jsonb_set(ship, '{url}', to_jsonb($1::text)) WHERE id = $2",
    )
    .bind(url)
    .bind(azure)
    .execute(db)
    .await
    .unwrap();
    wake_for_ship_merges(&api.state, db, &mut woken_for)
        .await
        .unwrap();
    assert!(woken_for.contains(&azure));
}
