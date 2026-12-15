//! Tests for a line's feeder: which issues it trusts, the Start gate on what
//! it feeds, and what it records when it passes an issue over. GitHub is the
//! fake in `github.rs`.

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::chat::tool_family::ToolDeps;
use yarvis_server::features::factory::created_issues::{
    IssueOrigin, record_created_issue, untrusted_origin,
};
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::feeder::feed;
use yarvis_server::features::factory::store::{FactoryRun, get_run};
use yarvis_server::features::issues::tools;

use crate::common::features::Api;
use crate::factory::{add_repo, line_json, no_background_ticks, set_lines};
use crate::github::{Fake, json_reply, setup};
use crate::issues::run_tool;

const ME: u64 = 7;
const STRANGER: u64 = 99;

/// A line on `repo` whose feeder trusts [`ME`].
fn fed_line(repo: Uuid, keep_queued: u32, confirm_fed: bool) -> Value {
    let mut line = line_json("self-improve", &[repo], "hold", 1);
    line["feeder"] = json!({
        "kind": "github-issues",
        "repo": repo,
        "authorIds": [ME],
        "keepQueued": keep_queued,
    });
    line["confirmFed"] = json!(confirm_fed);
    line
}

fn actor(id: u64) -> Value {
    json!({ "__typename": "User", "databaseId": id })
}

/// An open issue as the feed query returns it, opened by `author` and edited
/// by `editors`.
fn node(number: i64, author: u64, editors: &[u64]) -> Value {
    json!({
        "number": number,
        "title": format!("Issue {number}"),
        "body": format!("Do thing {number}."),
        "url": format!("https://github.com/acme/widget/issues/{number}"),
        "labels": { "nodes": [] },
        "author": actor(author),
        "userContentEdits": {
            "totalCount": editors.len(),
            "nodes": editors.iter().map(|e| json!({ "editor": actor(*e) })).collect::<Vec<_>>(),
        },
        "timelineItems": { "totalCount": 0, "nodes": [] },
    })
}

/// Answers the feed query with `nodes`, oldest first, on one page.
fn answer_feed(fake: &Fake, nodes: Vec<Value>) {
    fake.answer(move |seen| match seen.path.as_str() {
        "/graphql" => json_reply(
            200,
            &json!({ "data": { "repository": { "issues": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": nodes,
            } } } }),
        ),
        "/repos/acme/widget" => json_reply(200, &json!({ "private": true })),
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });
}

async fn line_runs(api: &Api) -> Vec<FactoryRun> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM factory_runs WHERE line_id = 'self-improve' ORDER BY source_number",
    )
    .fetch_all(api.db())
    .await
    .unwrap();
    let mut runs = Vec::new();
    for id in ids {
        runs.push(get_run(api.db(), id).await.unwrap().unwrap());
    }
    runs
}

async fn open_request(api: &Api, run_id: Uuid) -> Option<(Uuid, String)> {
    sqlx::query_as("SELECT id, purpose FROM factory_requests WHERE run_id = $1 AND status = 'open'")
        .bind(run_id)
        .fetch_optional(api.db())
        .await
        .unwrap()
}

async fn answer(api: &Api, request: Uuid, choice: &str) -> Value {
    let (status, reply) = api
        .call(
            "POST",
            &format!("/api/factory/requests/{request}/answer"),
            Some(json!({ "choice": choice })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply
}

#[tokio::test]
async fn feeds_the_oldest_trusted_issues_up_to_keep_queued_and_waits_for_start() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 2, true)]).await;
    answer_feed(
        &fake,
        vec![node(1, ME, &[ME]), node(2, ME, &[]), node(3, ME, &[])],
    );

    let summary = feed(&api.state).await.unwrap();
    assert_eq!(summary.fed, 2);
    let runs = line_runs(&api).await;
    let numbers: Vec<i32> = runs.iter().map(|r| r.source_number).collect();
    assert_eq!(numbers, [1, 2]);
    for run in &runs {
        assert_eq!(run.queued_by, "feeder");
        assert!(run.awaiting_confirm);
        assert_eq!(run.source_body, format!("Do thing {}.", run.source_number));
        let (_, purpose) = open_request(&api, run.id).await.unwrap();
        assert_eq!(purpose, "fed_confirm");
    }

    // The engine passes a fed run over until the user starts it.
    tick(&api.state).await.unwrap();
    assert_eq!(line_runs(&api).await[0].status, "queued");

    // Full: the next feed queues nothing more.
    assert_eq!(feed(&api.state).await.unwrap().fed, 0);

    let (request, _) = open_request(&api, runs[0].id).await.unwrap();
    let reply = answer(&api, request, "Start").await;
    assert_eq!(reply["started"], true);
    let started = get_run(api.db(), runs[0].id).await.unwrap().unwrap();
    assert!(!started.awaiting_confirm);
    assert_eq!(open_request(&api, runs[0].id).await, None);
}

#[tokio::test]
async fn a_line_that_does_not_confirm_fed_tickets_queues_them_ready() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 1, false)]).await;
    answer_feed(&fake, vec![node(4, ME, &[])]);

    feed(&api.state).await.unwrap();
    let runs = line_runs(&api).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].queued_by, "feeder");
    assert!(!runs[0].awaiting_confirm);
    assert_eq!(open_request(&api, runs[0].id).await, None);
}

#[tokio::test]
async fn passes_over_issues_it_cannot_trust_and_says_why() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 5, true)]).await;
    record_created_issue(api.db(), "Acme", "Widget", 5, IssueOrigin::Pass).await;
    record_created_issue(api.db(), "acme", "widget", 6, IssueOrigin::Chat).await;
    let mut long_history = node(3, ME, &[ME]);
    long_history["userContentEdits"]["totalCount"] = json!(51);
    let mut renamed = node(4, ME, &[]);
    renamed["timelineItems"] = json!({ "totalCount": 1, "nodes": [{ "actor": actor(STRANGER) }] });
    answer_feed(
        &fake,
        vec![
            node(1, STRANGER, &[]),
            node(2, ME, &[ME, STRANGER]),
            long_history,
            renamed,
            node(5, ME, &[]),
            node(6, ME, &[]),
        ],
    );

    let summary = feed(&api.state).await.unwrap();
    assert_eq!((summary.fed, summary.skipped), (1, 5));
    let runs = line_runs(&api).await;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].source_number, 6);

    let (status, reply) = api.call("GET", "/api/factory/feed-skips", None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let reasons: Vec<(i64, String)> = reply["skips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            assert_eq!(s["lineId"], "self-improve");
            (
                s["number"].as_i64().unwrap(),
                s["reason"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let expected = [
        (1, "opened by someone not on the feeder's author list"),
        (2, "edited by someone not on the feeder's author list"),
        (3, "edited more times than the feeder can check"),
        (4, "renamed by someone not on the feeder's author list"),
        (5, "opened by a heads-down pass through Yarvis"),
    ];
    let expected: Vec<(i64, String)> = expected
        .iter()
        .map(|(n, r)| (*n, (*r).to_string()))
        .collect();
    assert_eq!(reasons, expected);
}

#[tokio::test]
async fn a_failed_read_feeds_nothing() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 2, true)]).await;
    fake.answer(|_| json_reply(502, &json!({ "message": "Bad Gateway" })));

    let summary = feed(&api.state).await.unwrap();
    assert!(summary.is_empty());
    assert!(line_runs(&api).await.is_empty());
}

#[tokio::test]
async fn never_feeds_an_issue_again_once_it_had_a_run_on_the_line() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 1, true)]).await;
    answer_feed(&fake, vec![node(1, ME, &[]), node(2, ME, &[])]);

    feed(&api.state).await.unwrap();
    let first = line_runs(&api).await.remove(0);
    assert_eq!(first.source_number, 1);
    let (request, _) = open_request(&api, first.id).await.unwrap();
    let reply = answer(&api, request, "Cancel the run").await;
    assert_eq!(reply["ended"], true);
    let cancelled = get_run(api.db(), first.id).await.unwrap().unwrap();
    assert_eq!(cancelled.status, "cancelled");

    feed(&api.state).await.unwrap();
    let numbers: Vec<i32> = line_runs(&api)
        .await
        .iter()
        .map(|r| r.source_number)
        .collect();
    assert_eq!(numbers, [1, 2]);
}

#[tokio::test]
async fn the_issue_tools_record_where_an_issue_came_from() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let repo = add_repo(&api).await;
    let numbers = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(40));
    let next = numbers.clone();
    fake.answer(
        move |seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("POST", "/repos/acme/widget/issues") => {
                let n = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                json_reply(
                    201,
                    &json!({
                        "number": n,
                        "title": "Bug",
                        "body": "",
                        "state": "open",
                        "html_url": format!("https://github.com/acme/widget/issues/{n}"),
                        "user": { "login": "me" },
                        "labels": [],
                        "comments": 0,
                        "created_at": "2026-12-01T00:00:00Z",
                        "updated_at": "2026-12-01T00:00:00Z"
                    }),
                )
            }
            _ => json_reply(404, &json!({ "message": "Not Found" })),
        },
    );
    let chat = ToolDeps::for_metadata(&api.state);
    let pass = ToolDeps {
        unattended: true,
        ..ToolDeps::for_metadata(&api.state)
    };
    let specialist = ToolDeps {
        specialist_run: true,
        ..ToolDeps::for_metadata(&api.state)
    };
    for deps in [&chat, &pass, &specialist] {
        let result = run_tool(
            &tools::tools(deps),
            "create_repo_issue",
            json!({ "repoId": repo, "title": "Bug" }),
        )
        .await
        .unwrap();
        assert!(result["error"].is_null(), "{result}");
    }

    let origin = |n| untrusted_origin(api.db(), "acme", "widget", n);
    assert_eq!(origin(40).await.unwrap(), None);
    assert_eq!(origin(41).await.unwrap(), Some(IssueOrigin::Pass));
    assert_eq!(origin(42).await.unwrap(), Some(IssueOrigin::Specialist));
    // An issue no Yarvis tool opened isn't in the record.
    assert_eq!(origin(43).await.unwrap(), None);
}

#[tokio::test]
async fn looks_up_a_login_s_numeric_id_for_the_author_list() {
    let (api, fake) = setup(Some("ghp_test")).await;
    fake.answer(|seen| match seen.path.as_str() {
        "/users/octocat" => json_reply(200, &json!({ "login": "octocat", "id": 583231 })),
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });

    let (status, reply) = api
        .call("GET", "/api/factory/github-user-id?login=octocat", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["id"], 583231);

    for login in ["nobody", "../users", ""] {
        let (status, reply) = api
            .call(
                "GET",
                &format!("/api/factory/github-user-id?login={login}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{login}: {reply}");
    }
}

#[tokio::test]
async fn an_issue_an_unwatched_turn_edited_through_yarvis_is_not_fed() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 3, true)]).await;
    let nodes = vec![node(1, ME, &[]), node(2, ME, &[]), node(3, ME, &[])];
    fake.answer(
        move |seen| match (seen.method.as_str(), seen.path.as_str()) {
            // The edit tool's re-read goes to REST; the feed is GraphQL-only.
            ("POST", "/graphql") if seen.body.to_string().contains("userContentEdits") => {
                json_reply(
                    200,
                    &json!({ "data": { "repository": { "issues": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": nodes,
            } } } }),
                )
            }
            ("POST", "/graphql") => json_reply(500, &json!({ "message": "use REST" })),
            ("PATCH", path) if path.starts_with("/repos/acme/widget/issues/") => {
                json_reply(200, &json!({}))
            }
            ("GET", "/repos/acme/widget/issues/1" | "/repos/acme/widget/issues/2") => {
                json_reply(200, &crate::factory::issue_json(1, "open"))
            }
            ("GET", path) if path.ends_with("/comments") => json_reply(200, &json!([])),
            ("GET", "/repos/acme/widget") => json_reply(200, &json!({ "private": true })),
            _ => json_reply(404, &json!({ "message": "Not Found" })),
        },
    );
    let edit = |deps: ToolDeps, number: i64| {
        let family = tools::tools(&deps);
        async move {
            run_tool(
                &family,
                "update_repo_issue",
                json!({ "repoId": repo, "number": number, "labels": ["factory"] }),
            )
            .await
            .unwrap()
        }
    };
    let pass = ToolDeps {
        unattended: true,
        ..ToolDeps::for_metadata(&api.state)
    };
    let result = edit(pass, 1).await;
    assert!(result["error"].is_null(), "{result}");
    let result = edit(ToolDeps::for_metadata(&api.state), 2).await;
    assert!(result["error"].is_null(), "{result}");

    let summary = feed(&api.state).await.unwrap();
    assert_eq!((summary.fed, summary.skipped), (2, 1));
    let numbers: Vec<i32> = line_runs(&api)
        .await
        .iter()
        .map(|r| r.source_number)
        .collect();
    // The chat edit was the user's, so #2 is fed.
    assert_eq!(numbers, [2, 3]);
    let (_, reply) = api.call("GET", "/api/factory/feed-skips", None).await;
    assert_eq!(reply["skips"][0]["number"], 1);
    assert_eq!(
        reply["skips"][0]["reason"],
        "edited by a heads-down pass through Yarvis"
    );
}
