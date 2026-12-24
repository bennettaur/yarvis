//! Tests for a line's feeder: which issues it trusts, the Start gate on what
//! it feeds, and what it records when it passes an issue over. GitHub is the
//! fake in `github.rs`.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_server::features::chat::tool_family::{
    Confirm, ConfirmInput, ScheduledTaskOrigin, ScheduledTaskTurnContext, ToolDeps, UntrustedReads,
};
use yarvis_server::features::factory::created_issues::{
    IssueOrigin, SameRepo, feeder_repo_aliases, record_created_issue, untrusted_edit,
    untrusted_origin,
};
use yarvis_server::features::factory::engine::tick;
use yarvis_server::features::factory::feeder::{MAX_PAGES, feed};
use yarvis_server::features::factory::store::{FactoryRun, NewRun, enqueue, get_run};
use yarvis_server::features::factory::tools::tools as factory_tools;
use yarvis_server::features::issues::tools;

use crate::common::features::{Api, clone_path};
use crate::factory::{add_repo, line_json, no_background_ticks, set_lines};
use crate::github::{Fake, Seen, json_reply, setup};
use crate::issues::{offline_workspaces, run_tool};

const ME: u64 = 7;
const STRANGER: u64 = 99;
const LABEL: &str = "factory";

/// A line on `repo` whose feeder trusts [`ME`]. A line that starts fed
/// tickets without asking has to filter on a label, so it gets [`LABEL`].
fn fed_line(repo: Uuid, keep_queued: u32, confirm_fed: bool) -> Value {
    let labels: Vec<&str> = if confirm_fed { vec![] } else { vec![LABEL] };
    fed_line_on("self-improve", repo, keep_queued, confirm_fed, &labels)
}

fn fed_line_on(
    id: &str,
    repo: Uuid,
    keep_queued: u32,
    confirm_fed: bool,
    labels: &[&str],
) -> Value {
    let mut line = line_json(id, &[repo], "hold", 1);
    line["feeder"] = json!({
        "kind": "github-issues",
        "repo": repo,
        "authorIds": [ME],
        "keepQueued": keep_queued,
        "labels": labels,
    });
    line["confirmFed"] = json!(confirm_fed);
    line
}

fn actor(id: u64) -> Value {
    json!({ "__typename": "User", "login": format!("user{id}"), "databaseId": id })
}

/// An open issue as the feed query returns it, opened by `author` and edited
/// by `editors`, carrying [`LABEL`] as `author` added it.
fn node(number: i64, author: u64, editors: &[u64]) -> Value {
    json!({
        "number": number,
        "title": format!("Issue {number}"),
        "body": format!("Do thing {number}."),
        "url": format!("https://github.com/acme/widget/issues/{number}"),
        "createdAt": "2026-12-01T10:00:00Z",
        "lastEditedAt": null,
        "labels": { "totalCount": 1, "nodes": [{ "name": LABEL }] },
        "author": actor(author),
        "userContentEdits": {
            "totalCount": editors.len(),
            "nodes": editors.iter().map(|e| json!({ "editor": actor(*e) })).collect::<Vec<_>>(),
        },
        "timelineItems": { "totalCount": 1, "nodes": [labeled(LABEL, author)] },
    })
}

fn labeled(label: &str, by: u64) -> Value {
    json!({ "__typename": "LabeledEvent", "label": { "name": label }, "actor": actor(by) })
}

fn page(nodes: &[Value], next: Option<&str>) -> Response {
    json_reply(
        200,
        &json!({ "data": { "repository": { "issues": {
            "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
            "nodes": nodes,
        } } } }),
    )
}

type Response = axum::response::Response;

/// Answers the feed query with `nodes`, oldest first, on one page.
fn answer_feed(fake: &Fake, nodes: Vec<Value>) {
    fake.answer(move |seen| match seen.path.as_str() {
        "/graphql" => page(&nodes, None),
        "/repos/acme/widget" => json_reply(200, &json!({ "private": true })),
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });
}

fn feed_queries(fake: &Fake) -> Vec<Seen> {
    fake.seen()
        .into_iter()
        .filter(|s| s.path == "/graphql")
        .collect()
}

async fn line_runs(api: &Api) -> Vec<FactoryRun> {
    runs_on(api, "self-improve").await
}

async fn runs_on(api: &Api, line: &str) -> Vec<FactoryRun> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM factory_runs WHERE line_id = $1 ORDER BY source_number, created_at",
    )
    .bind(line)
    .fetch_all(api.db())
    .await
    .unwrap();
    let mut runs = Vec::new();
    for id in ids {
        runs.push(get_run(api.db(), id).await.unwrap().unwrap());
    }
    runs
}

/// The run's open request, failing the test if it has more than one.
async fn open_request(api: &Api, run_id: Uuid) -> Option<(Uuid, String)> {
    let mut open: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, purpose FROM factory_requests WHERE run_id = $1 AND status = 'open'",
    )
    .bind(run_id)
    .fetch_all(api.db())
    .await
    .unwrap();
    assert!(open.len() <= 1, "{} open requests on one run", open.len());
    open.pop()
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

async fn skips(api: &Api) -> Vec<(i64, String)> {
    let (status, reply) = api.call("GET", "/api/factory/feed-skips", None).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    reply["skips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["number"].as_i64().unwrap(),
                s["reason"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

/// Queues issue `number` on `line_id` as the user would.
async fn queue(api: &Api, line_id: &str, repo_id: Uuid, number: i32) -> FactoryRun {
    let line = api
        .state
        .settings
        .snapshot()
        .factory_lines
        .unwrap_or_default()
        .into_iter()
        .find(|l| l.id == line_id)
        .unwrap();
    enqueue(
        api.db(),
        &NewRun {
            repo_id,
            source_kind: "github_issue",
            source_number: Some(number),
            source_title: &format!("Ticket {number}"),
            source_body: "Do the thing.",
            source_url: Some(&format!("https://github.com/acme/widget/issues/{number}")),
            source_key: None,
            priority: 0,
            line: &line,
            repo_private: None,
            fed: None,
            shaping_run_id: None,
            accepted: None,
            more_tickets: &[],
        },
    )
    .await
    .unwrap()
    .expect("queued")
}

/// One registered row, with no GitHub id.
fn only(repo: Uuid) -> SameRepo {
    SameRepo {
        ids: vec![repo],
        github_id: None,
    }
}

fn numbers(runs: &[FactoryRun]) -> Vec<i32> {
    runs.iter().filter_map(|r| r.source_number).collect()
}

#[tokio::test]
async fn feeds_the_oldest_trusted_issues_up_to_keep_queued_and_waits_for_start() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    let _root = offline_workspaces(&mut api);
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
    assert_eq!(numbers(&runs), [1, 2]);
    for run in &runs {
        assert_eq!(run.queued_by, "feeder");
        assert!(run.awaiting_confirm);
        assert_eq!(
            run.source_body,
            format!("Do thing {}.", run.source_number.unwrap())
        );
        assert_eq!(run.source_author.as_deref(), Some("user7"));
        let (request, purpose) = open_request(&api, run.id).await.unwrap();
        assert_eq!(purpose, "fed_confirm");
        let body: String = sqlx::query_scalar("SELECT body FROM factory_requests WHERE id = $1")
            .bind(request)
            .fetch_one(api.db())
            .await
            .unwrap();
        assert!(
            body.contains(&format!("Do thing {}.", run.source_number.unwrap())),
            "{body}"
        );
        assert!(body.contains("opened by @user7"), "{body}");
        assert!(body.contains("could have written it"), "{body}");
    }

    // The engine passes a fed run over until the user starts it.
    tick(&api.state).await.unwrap();
    assert_eq!(line_runs(&api).await[0].status, "queued");

    // Full: the next feed queues nothing more, and #3 isn't a skip.
    assert_eq!(feed(&api.state).await.unwrap().fed, 0);
    assert_eq!(skips(&api).await, []);

    let (request, _) = open_request(&api, runs[0].id).await.unwrap();
    let reply = answer(&api, request, "Start").await;
    assert_eq!(reply["started"], true);
    let started = get_run(api.db(), runs[0].id).await.unwrap().unwrap();
    assert!(!started.awaiting_confirm);
    assert_eq!(open_request(&api, runs[0].id).await, None);

    // Started, the engine admits it.
    tick(&api.state).await.unwrap();
    assert_eq!(
        get_run(api.db(), runs[0].id).await.unwrap().unwrap().status,
        "building"
    );
    assert_eq!(
        get_run(api.db(), runs[1].id).await.unwrap().unwrap().status,
        "queued"
    );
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
async fn a_line_that_does_not_confirm_fed_tickets_needs_a_label() {
    let (api, _fake) = setup(Some("ghp_test")).await;
    let repo = add_repo(&api).await;
    let (status, reply) = api
        .core(
            "set_factory_lines",
            json!({ "lines": [fed_line_on("self-improve", repo, 1, false, &[])] }),
        )
        .await;
    assert_ne!(status, StatusCode::OK, "{reply}");
    assert!(
        reply.to_string().contains("needs at least one label"),
        "{reply}"
    );
}

#[tokio::test]
async fn passes_over_issues_it_cannot_trust_and_says_why() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(
        &api,
        vec![fed_line_on("self-improve", repo, 5, true, &["Factory"])],
    )
    .await;
    record_created_issue(api.db(), repo, None, 5, IssueOrigin::Pass, None)
        .await
        .unwrap();
    record_created_issue(api.db(), repo, None, 6, IssueOrigin::Chat, None)
        .await
        .unwrap();
    record_created_issue(api.db(), repo, None, 11, IssueOrigin::ChatUnconfirmed, None)
        .await
        .unwrap();
    let mut long_history = node(3, ME, &[ME]);
    long_history["userContentEdits"]["totalCount"] = json!(51);
    let mut renamed = node(4, ME, &[]);
    renamed["timelineItems"]["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({ "__typename": "RenamedTitleEvent", "actor": actor(STRANGER) }));
    renamed["timelineItems"]["totalCount"] = json!(2);
    let with_event = |number: i64, event: Value| {
        let mut issue = node(number, ME, &[]);
        issue["timelineItems"]["nodes"]
            .as_array_mut()
            .unwrap()
            .push(event);
        issue["timelineItems"]["totalCount"] = json!(2);
        issue
    };
    let transferred = with_event(7, json!({ "__typename": "TransferredEvent" }));
    let converted = with_event(8, json!({ "__typename": "ConvertedNoteToIssueEvent" }));
    let mut labelled_by_stranger = node(9, ME, &[]);
    labelled_by_stranger["timelineItems"]["nodes"] = json!([labeled("FACTORY", STRANGER)]);
    let mut too_many_labels = node(10, ME, &[]);
    too_many_labels["labels"]["totalCount"] = json!(101);
    answer_feed(
        &fake,
        vec![
            node(1, STRANGER, &[]),
            node(2, ME, &[ME, STRANGER]),
            long_history,
            renamed,
            node(5, ME, &[]),
            node(6, ME, &[]),
            transferred,
            converted,
            labelled_by_stranger,
            too_many_labels,
            node(11, ME, &[]),
        ],
    );

    let summary = feed(&api.state).await.unwrap();
    assert_eq!((summary.fed, summary.skipped), (1, 10));
    assert_eq!(numbers(&line_runs(&api).await), [6]);
    // The required label is matched whatever its case.
    let query = &feed_queries(&fake)[0];
    assert_eq!(query.body["variables"]["labels"], json!(["Factory"]));

    let expected = [
        (1, "opened by someone not on the feeder's author list"),
        (2, "edited by someone not on the feeder's author list"),
        (3, "edited more times than the feeder can check"),
        (4, "renamed by someone not on the feeder's author list"),
        (5, "opened by a heads-down pass through Yarvis"),
        (7, "moved here from another repo"),
        (
            8,
            "made from a project draft or note, which someone else may have written",
        ),
        (
            9,
            "the \"Factory\" label was added by someone not on the feeder's author list",
        ),
        (10, "has more labels than the feeder can read"),
        (
            11,
            "opened by a chat turn you didn't confirm through Yarvis",
        ),
    ];
    let expected: Vec<(i64, String)> = expected
        .iter()
        .map(|(n, r)| (*n, (*r).to_string()))
        .collect();
    assert_eq!(skips(&api).await, expected);
}

#[tokio::test]
async fn a_feed_with_no_labels_sends_none() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 1, true)]).await;
    answer_feed(&fake, vec![]);
    feed(&api.state).await.unwrap();
    let query = &feed_queries(&fake)[0];
    assert_eq!(query.body["variables"]["labels"], Value::Null);
    assert_eq!(query.body["variables"]["cursor"], Value::Null);
}

#[tokio::test]
async fn reads_pages_by_cursor_up_to_the_cap() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 10, true)]).await;
    // Every page says there's another, and each holds one issue from a stranger.
    fake.answer(|seen| match seen.path.as_str() {
        "/graphql" => {
            let n = match seen.body["variables"]["cursor"].as_str() {
                None => 1,
                Some(cursor) => cursor.trim_start_matches('c').parse::<i64>().unwrap() + 1,
            };
            page(&[node(n, STRANGER, &[])], Some(&format!("c{n}")))
        }
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });

    feed(&api.state).await.unwrap();
    let cursors: Vec<Value> = feed_queries(&fake)
        .iter()
        .map(|s| s.body["variables"]["cursor"].clone())
        .collect();
    assert_eq!(cursors.len(), MAX_PAGES);
    assert_eq!(
        cursors,
        [Value::Null, json!("c1"), json!("c2"), json!("c3")]
    );
    let seen: Vec<i64> = skips(&api).await.into_iter().map(|(n, _)| n).collect();
    assert_eq!(seen, [1, 2, 3, 4]);
}

#[tokio::test]
async fn a_page_with_more_but_no_cursor_ends_the_read() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 2, true)]).await;
    fake.answer(|seen| match seen.path.as_str() {
        "/graphql" => json_reply(
            200,
            &json!({ "data": { "repository": { "issues": {
                "pageInfo": { "hasNextPage": true, "endCursor": null },
                "nodes": [node(1, ME, &[])],
            } } } }),
        ),
        "/repos/acme/widget" => json_reply(200, &json!({ "private": true })),
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });
    assert_eq!(feed(&api.state).await.unwrap().fed, 1);
    assert_eq!(feed_queries(&fake).len(), 1);
}

#[tokio::test]
async fn a_later_page_failing_keeps_what_the_first_page_found() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 3, true)]).await;
    fake.answer(|seen| match seen.path.as_str() {
        "/graphql" if seen.body["variables"]["cursor"].is_null() => {
            page(&[node(1, ME, &[]), node(2, STRANGER, &[])], Some("c1"))
        }
        "/graphql" => json_reply(502, &json!({ "message": "Bad Gateway" })),
        "/repos/acme/widget" => json_reply(200, &json!({ "private": true })),
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });

    let summary = feed(&api.state).await.unwrap();
    assert_eq!(summary.fed, 1);
    assert_eq!(numbers(&line_runs(&api).await), [1]);
    assert_eq!(
        skips(&api).await,
        [(
            2,
            "opened by someone not on the feeder's author list".to_string()
        )]
    );
}

#[tokio::test]
async fn a_failed_read_feeds_nothing_and_keeps_the_last_skips() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 2, true)]).await;
    answer_feed(&fake, vec![node(1, STRANGER, &[])]);
    feed(&api.state).await.unwrap();
    let before = skips(&api).await;
    assert_eq!(before.len(), 1);

    let failing = Fake::clone(&fake);
    failing.answer(|_| json_reply(502, &json!({ "message": "Bad Gateway" })));
    let summary = feed(&api.state).await.unwrap();
    assert!(summary.is_empty());
    assert!(line_runs(&api).await.is_empty());
    assert_eq!(
        feed_queries(&fake).len(),
        2,
        "the second feed did ask GitHub"
    );
    assert_eq!(skips(&api).await, before);
}

#[tokio::test]
async fn a_new_feed_replaces_the_skip_log() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 2, true)]).await;
    answer_feed(&fake, vec![node(1, STRANGER, &[]), node(2, STRANGER, &[])]);
    feed(&api.state).await.unwrap();
    assert_eq!(skips(&api).await.len(), 2);

    answer_feed(&fake, vec![node(3, STRANGER, &[])]);
    feed(&api.state).await.unwrap();
    let seen: Vec<i64> = skips(&api).await.into_iter().map(|(n, _)| n).collect();
    assert_eq!(seen, [3]);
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
    assert_eq!(first.source_number, Some(1));
    let (request, _) = open_request(&api, first.id).await.unwrap();
    let reply = answer(&api, request, "Cancel the run").await;
    assert_eq!(reply["ended"], true);
    let cancelled = get_run(api.db(), first.id).await.unwrap().unwrap();
    assert_eq!(cancelled.status, "cancelled");
    assert_eq!(open_request(&api, first.id).await, None);

    feed(&api.state).await.unwrap();
    assert_eq!(numbers(&line_runs(&api).await), [1, 2]);
    // The cancelled run's issue is listed, so the user can see why.
    assert_eq!(
        skips(&api).await,
        [(
            1,
            "already had a run on this line; queue it by hand to build it again".to_string()
        )]
    );
}

#[tokio::test]
async fn an_issue_live_on_another_line_is_skipped_and_one_that_ran_there_is_fed() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let mut other = line_json("other", &[repo], "hold", 1);
    other["name"] = json!("Other");
    set_lines(&api, vec![other, fed_line(repo, 2, true)]).await;
    queue(&api, "other", repo, 1).await;
    let done = queue(&api, "other", repo, 2).await;
    sqlx::query("UPDATE factory_runs SET status = 'merged' WHERE id = $1")
        .bind(done.id)
        .execute(api.db())
        .await
        .unwrap();
    answer_feed(&fake, vec![node(1, ME, &[]), node(2, ME, &[])]);

    feed(&api.state).await.unwrap();
    assert_eq!(numbers(&line_runs(&api).await), [2]);
    assert_eq!(
        skips(&api).await,
        [(1, "queued or building on the Other line".to_string())]
    );
}

#[tokio::test]
async fn keep_queued_counts_only_what_the_feeder_queued() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 1, true)]).await;
    // Queued by the user on the same line: the feeder still adds its one.
    queue(&api, "self-improve", repo, 50).await;
    answer_feed(&fake, vec![node(1, ME, &[]), node(2, ME, &[])]);

    assert_eq!(feed(&api.state).await.unwrap().fed, 1);
    assert_eq!(numbers(&line_runs(&api).await), [1, 50]);
}

async fn bells(api: &Api) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM attention_items")
        .fetch_one(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_paused_factory_feeds_nothing_and_asks_nothing() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 2, true)]).await;
    answer_feed(&fake, vec![node(1, ME, &[])]);
    feed(&api.state).await.unwrap();
    let run = line_runs(&api).await.remove(0);
    sqlx::query("DELETE FROM factory_requests WHERE run_id = $1")
        .bind(run.id)
        .execute(api.db())
        .await
        .unwrap();
    let (status, body) = api
        .call(
            "PUT",
            "/api/factory/config",
            Some(json!({ "paused": true, "buildTimeoutMinutes": 120 })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    answer_feed(&fake, vec![node(1, ME, &[]), node(2, ME, &[])]);
    let asked_before = feed_queries(&fake).len();
    let bells_before = bells(&api).await;

    let summary = feed(&api.state).await.unwrap();
    assert!(summary.is_empty());
    assert_eq!(feed_queries(&fake).len(), asked_before);
    assert_eq!(numbers(&line_runs(&api).await), [1]);
    assert_eq!(open_request(&api, run.id).await, None);
    assert_eq!(bells(&api).await, bells_before);
}

#[tokio::test]
async fn a_missing_start_request_is_filed_again_once() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 1, true)]).await;
    answer_feed(&fake, vec![node(1, ME, &[])]);
    feed(&api.state).await.unwrap();
    let run = line_runs(&api).await.remove(0);
    sqlx::query("DELETE FROM factory_requests WHERE run_id = $1")
        .bind(run.id)
        .execute(api.db())
        .await
        .unwrap();

    feed(&api.state).await.unwrap();
    feed(&api.state).await.unwrap();
    let open: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_requests WHERE run_id = $1 AND status = 'open'",
    )
    .bind(run.id)
    .fetch_one(api.db())
    .await
    .unwrap();
    assert_eq!(open, 1);
}

#[tokio::test]
async fn a_waiting_run_keeps_its_gate_after_the_feeder_is_removed() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    let _root = offline_workspaces(&mut api);
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 1, true)]).await;
    answer_feed(&fake, vec![node(1, ME, &[])]);
    feed(&api.state).await.unwrap();
    let run = line_runs(&api).await.remove(0);
    sqlx::query("DELETE FROM factory_requests WHERE run_id = $1")
        .bind(run.id)
        .execute(api.db())
        .await
        .unwrap();

    // No feeder now, and the skip log goes with it.
    set_lines(&api, vec![line_json("self-improve", &[repo], "hold", 1)]).await;
    feed(&api.state).await.unwrap();
    assert_eq!(skips(&api).await, []);
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM factory_feed_skips")
        .fetch_one(api.db())
        .await
        .unwrap();
    assert_eq!(left, 0);

    tick(&api.state).await.unwrap();
    assert!(
        get_run(api.db(), run.id)
            .await
            .unwrap()
            .unwrap()
            .awaiting_confirm
    );
    let (request, purpose) = open_request(&api, run.id).await.unwrap();
    assert_eq!(purpose, "fed_confirm");
    answer(&api, request, "Start").await;
    tick(&api.state).await.unwrap();
    assert_eq!(
        get_run(api.db(), run.id).await.unwrap().unwrap().status,
        "building"
    );
}

#[tokio::test]
async fn start_on_a_run_no_longer_waiting_records_no_start() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 1, true)]).await;
    answer_feed(&fake, vec![node(1, ME, &[])]);
    feed(&api.state).await.unwrap();
    let run = line_runs(&api).await.remove(0);
    let (request, _) = open_request(&api, run.id).await.unwrap();
    sqlx::query("UPDATE factory_runs SET awaiting_confirm = false WHERE id = $1")
        .bind(run.id)
        .execute(api.db())
        .await
        .unwrap();
    answer(&api, request, "Start").await;
    let started: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_events WHERE run_id = $1 AND kind = 'fed_started'",
    )
    .bind(run.id)
    .fetch_one(api.db())
    .await
    .unwrap();
    assert_eq!(started, 0);
}

fn created(n: i64) -> Response {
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

/// A chat turn that has read a web page.
fn chat_after_a_page(api: &Api) -> ToolDeps {
    let reads = UntrustedReads::default();
    reads.has_read_web_page.store(true, Ordering::Relaxed);
    ToolDeps {
        untrusted_reads: Arc::new(reads),
        ..ToolDeps::for_metadata(&api.state)
    }
}

#[tokio::test]
async fn the_issue_tools_record_where_an_issue_came_from() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let repo = add_repo(&api).await;
    let next = Arc::new(AtomicI64::new(40));
    let counter = next.clone();
    fake.answer(
        move |seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("POST", "/repos/acme/widget/issues") => {
                created(counter.fetch_add(1, Ordering::SeqCst))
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
    let scheduled = ToolDeps {
        scheduled_task: Some(ScheduledTaskTurnContext {
            provider: None,
            model: None,
            attempt: 1,
            scheduled_task_id: Some("task-1".into()),
            origin: ScheduledTaskOrigin::Chat,
        }),
        ..ToolDeps::for_metadata(&api.state)
    };
    let unconfirmed = chat_after_a_page(&api);
    for deps in [&chat, &pass, &specialist, &scheduled, &unconfirmed] {
        let result = run_tool(
            &tools::tools(deps),
            "create_repo_issue",
            json!({ "repoId": repo, "title": "Bug" }),
        )
        .await
        .unwrap();
        assert!(result["error"].is_null(), "{result}");
    }

    let same = only(repo);
    let origin = |n| untrusted_origin(api.db(), &same, n);
    assert_eq!(origin(40).await.unwrap(), None);
    assert_eq!(origin(41).await.unwrap(), Some(IssueOrigin::Pass));
    assert_eq!(origin(42).await.unwrap(), Some(IssueOrigin::Specialist));
    assert_eq!(origin(43).await.unwrap(), Some(IssueOrigin::ScheduledTask));
    assert_eq!(
        origin(44).await.unwrap(),
        Some(IssueOrigin::ChatUnconfirmed)
    );
    // An issue no Yarvis tool opened isn't in the record, and no pending row
    // is left behind.
    assert_eq!(origin(45).await.unwrap(), None);
    let pending: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM factory_created_issues WHERE number IS NULL")
            .fetch_one(api.db())
            .await
            .unwrap();
    assert_eq!(pending, 0);
}

#[tokio::test]
async fn a_chat_call_on_a_feeder_repo_asks_and_counts_as_the_user_s() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let fed = add_repo(&api).await;
    set_lines(&api, vec![fed_line(fed, 1, true)]).await;
    let other: Uuid = sqlx::query_scalar(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
         VALUES ('gadget', 'acme', 'gadget', 'git@github.com:acme/gadget.git', $1)
         RETURNING id",
    )
    .bind(clone_path(api.db(), "gadget"))
    .fetch_one(api.db())
    .await
    .unwrap();

    let deps = ToolDeps {
        feeder_repos: Arc::new(feeder_repo_aliases(&api.state).await),
        ..chat_after_a_page(&api)
    };
    let family = tools::tools(&deps);
    let reads = UntrustedReads::default();
    let typed = |_: &str| false;
    for name in ["create_repo_issue", "update_repo_issue"] {
        let tool = family
            .tools
            .iter()
            .find(|t| t.tool.spec().name == name)
            .unwrap();
        let Confirm::DestructiveOr(when) = &tool.confirm else {
            panic!("{name} should ask on a feeder repo");
        };
        let asks = |repo: Uuid| {
            when(&ConfirmInput {
                args: &json!({ "repoId": repo, "number": 1, "title": "x" }),
                spoken: false,
                reads: &reads,
                is_user_given_url: &typed,
            })
        };
        assert!(asks(fed), "{name}");
        assert!(!asks(other), "{name}");
    }

    // The call only ran because the user approved it, so it counts as theirs.
    fake.answer(|seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("POST", "/repos/acme/widget/issues") => created(60),
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });
    let result = run_tool(
        &family,
        "create_repo_issue",
        json!({ "repoId": fed, "title": "Bug" }),
    )
    .await
    .unwrap();
    assert!(result["error"].is_null(), "{result}");
    assert_eq!(
        untrusted_origin(api.db(), &only(fed), 60).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn a_create_whose_answer_was_lost_holds_back_newer_issues() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    fake.answer(|seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("POST", "/repos/acme/widget/issues") => {
            json_reply(502, &json!({ "message": "Bad Gateway" }))
        }
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });
    let pass = ToolDeps {
        unattended: true,
        ..ToolDeps::for_metadata(&api.state)
    };
    let result = run_tool(
        &tools::tools(&pass),
        "create_repo_issue",
        json!({ "repoId": repo, "title": "Bug" }),
    )
    .await
    .unwrap();
    assert!(!result["error"].is_null(), "{result}");
    let pending: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM factory_created_issues WHERE number IS NULL")
            .fetch_one(api.db())
            .await
            .unwrap();
    assert_eq!(pending, 1);

    // GitHub may still have made it: anything opened since is held back.
    set_lines(&api, vec![fed_line(repo, 2, true)]).await;
    let mut older = node(1, ME, &[]);
    older["createdAt"] = json!("2026-01-01T00:00:00Z");
    let mut newer = node(2, ME, &[]);
    newer["createdAt"] = json!(chrono::Utc::now().to_rfc3339());
    answer_feed(&fake, vec![older, newer]);
    feed(&api.state).await.unwrap();
    assert_eq!(numbers(&line_runs(&api).await), [1]);
    assert_eq!(
        skips(&api).await,
        [(
            2,
            "opened while an issue an unwatched turn was creating hadn't reported back".to_string()
        )]
    );
}

#[tokio::test]
async fn file_yarvis_issue_records_a_confirmed_issue() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let yarvis: Uuid = sqlx::query_scalar(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
         VALUES ('yarvis', 'bennettaur', 'yarvis', 'git@github.com:bennettaur/yarvis.git',
                 $1)
         RETURNING id",
    )
    .bind(clone_path(api.db(), "yarvis"))
    .fetch_one(api.db())
    .await
    .unwrap();
    fake.answer(|seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("POST", "/repos/bennettaur/yarvis/issues") => created(8),
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });
    // Even after reading a page: the tool always asks first.
    let deps = chat_after_a_page(&api);
    let result = run_tool(
        &tools::tools(&deps),
        "file_yarvis_issue",
        json!({ "title": "Bug" }),
    )
    .await
    .unwrap();
    assert!(result["error"].is_null(), "{result}");
    let origin: String = sqlx::query_scalar(
        "SELECT origin FROM factory_created_issues WHERE repo_id = $1 AND number = 8",
    )
    .bind(yarvis)
    .fetch_one(api.db())
    .await
    .unwrap();
    assert_eq!(origin, "confirmed");
}

#[tokio::test]
async fn update_repo_issue_leaves_the_issue_alone_when_it_cannot_record_the_edit() {
    let (api, fake) = setup(Some("ghp_test")).await;
    let repo = add_repo(&api).await;
    fake.answer(|seen| match (seen.method.as_str(), seen.path.as_str()) {
        ("PATCH", _) => json_reply(200, &json!({})),
        ("GET", "/repos/acme/widget/issues/1") => {
            json_reply(200, &crate::factory::issue_json(1, "open"))
        }
        ("GET", path) if path.ends_with("/comments") => json_reply(200, &json!([])),
        _ => json_reply(404, &json!({ "message": "Not Found" })),
    });
    sqlx::query("DROP TABLE factory_issue_edits")
        .execute(api.db())
        .await
        .unwrap();
    let pass = ToolDeps {
        unattended: true,
        ..ToolDeps::for_metadata(&api.state)
    };
    let result = run_tool(
        &tools::tools(&pass),
        "update_repo_issue",
        json!({ "repoId": repo, "number": 1, "title": "Changed" }),
    )
    .await
    .unwrap();
    assert!(
        result["error"]
            .as_str()
            .unwrap_or_default()
            .contains("couldn't record the edit"),
        "{result}"
    );
    assert!(fake.seen().iter().all(|s| s.method != "PATCH"));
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
    let nodes = vec![
        node(1, ME, &[]),
        node(2, ME, &[]),
        node(3, ME, &[]),
        node(4, ME, &[]),
    ];
    fake.answer(
        move |seen| match (seen.method.as_str(), seen.path.as_str()) {
            // The edit tool's re-read goes to REST; the feed is GraphQL-only.
            ("POST", "/graphql") if seen.body.to_string().contains("userContentEdits") => {
                page(&nodes, None)
            }
            ("POST", "/graphql") => json_reply(500, &json!({ "message": "use REST" })),
            ("PATCH", path) if path.starts_with("/repos/acme/widget/issues/") => {
                json_reply(200, &json!({}))
            }
            ("GET", path) if path.ends_with("/comments") => json_reply(200, &json!([])),
            ("GET", path) if path.starts_with("/repos/acme/widget/issues/") => {
                json_reply(200, &crate::factory::issue_json(1, "open"))
            }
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
    // Edited before the repo was fed, so no confirm was asked.
    let pass = ToolDeps {
        unattended: true,
        ..ToolDeps::for_metadata(&api.state)
    };
    assert!(edit(pass, 1).await["error"].is_null());
    assert!(edit(ToolDeps::for_metadata(&api.state), 2).await["error"].is_null());
    assert!(edit(chat_after_a_page(&api), 3).await["error"].is_null());
    assert_eq!(
        untrusted_edit(api.db(), &only(repo), 3).await.unwrap(),
        Some(IssueOrigin::ChatUnconfirmed)
    );
    // A later, more trusted edit doesn't clear the record.
    assert!(edit(ToolDeps::for_metadata(&api.state), 3).await["error"].is_null());
    assert_eq!(
        untrusted_edit(api.db(), &only(repo), 3).await.unwrap(),
        Some(IssueOrigin::ChatUnconfirmed)
    );

    set_lines(&api, vec![fed_line(repo, 3, true)]).await;
    let summary = feed(&api.state).await.unwrap();
    assert_eq!((summary.fed, summary.skipped), (2, 2));
    // The plain chat edit was the user's, so #2 is fed.
    assert_eq!(numbers(&line_runs(&api).await), [2, 4]);
    assert_eq!(
        skips(&api).await,
        [
            (1, "edited by a heads-down pass through Yarvis".to_string()),
            (
                3,
                "edited by a chat turn you didn't confirm through Yarvis".to_string()
            ),
        ]
    );
}

#[tokio::test]
async fn a_repo_registered_twice_shares_one_record_and_one_confirm() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let register = |name: &'static str, owner: &'static str, gh: &'static str| {
        let db = api.db().clone();
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
                 VALUES ($1, $2, $3, 'git@github.com:x/y.git', $4)
                 RETURNING id",
            )
            .bind(name)
            .bind(owner)
            .bind(gh)
            .bind(clone_path(&db, name))
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    let alias = register("widget-again", "Acme", "Widget").await;
    // GitHub's name for it before a rename: matched by GitHub's id only.
    let renamed = register("old-widget", "acme", "old-widget").await;
    set_lines(&api, vec![fed_line(repo, 5, true)]).await;
    let next = Arc::new(AtomicI64::new(70));
    let counter = next.clone();
    fake.answer(
        move |seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("POST", "/repos/Acme/Widget/issues" | "/repos/acme/old-widget/issues") => {
                created(counter.fetch_add(1, Ordering::SeqCst))
            }
            ("GET", "/repos/Acme/Widget" | "/repos/acme/old-widget" | "/repos/acme/widget") => {
                json_reply(200, &json!({ "id": 555, "private": true }))
            }
            ("POST", "/graphql") => json_reply(
                200,
                &json!({ "data": { "repository": { "databaseId": 555, "issues": {
                "pageInfo": { "hasNextPage": false, "endCursor": null },
                "nodes": [node(70, ME, &[]), node(71, ME, &[]), node(72, ME, &[])],
            } } } }),
            ),
            _ => json_reply(404, &json!({ "message": "Not Found" })),
        },
    );

    // The turn's snapshot holds the alias, so the confirm check asks on it.
    let aliases = feeder_repo_aliases(&api.state).await;
    assert!(aliases.contains(&alias));
    assert!(!aliases.contains(&renamed));
    let asked = ToolDeps {
        feeder_repos: Arc::new(aliases),
        ..chat_after_a_page(&api)
    };
    let family = tools::tools(&asked);
    let tool = family
        .tools
        .iter()
        .find(|t| t.tool.spec().name == "create_repo_issue")
        .unwrap();
    let Confirm::DestructiveOr(when) = &tool.confirm else {
        panic!("create_repo_issue should ask on a feeder repo");
    };
    let reads = UntrustedReads::default();
    let typed = |_: &str| false;
    assert!(when(&ConfirmInput {
        args: &json!({ "repoId": alias, "title": "x" }),
        spoken: false,
        reads: &reads,
        is_user_given_url: &typed,
    }));
    let create = |family, repo: Uuid| async move {
        let result = run_tool(
            &family,
            "create_repo_issue",
            json!({ "repoId": repo, "title": "Bug" }),
        )
        .await
        .unwrap();
        assert!(result["error"].is_null(), "{result}");
    };
    // #70: asked, so the user's.
    create(family, alias).await;
    // #71: a turn whose snapshot missed the feeder wasn't asked, so it counts
    // as unconfirmed even with nothing untrusted read.
    create(tools::tools(&ToolDeps::for_metadata(&api.state)), alias).await;
    // #72: a pass, through the repo's pre-rename registration.
    let pass = ToolDeps {
        unattended: true,
        ..ToolDeps::for_metadata(&api.state)
    };
    create(tools::tools(&pass), renamed).await;

    feed(&api.state).await.unwrap();
    assert_eq!(numbers(&line_runs(&api).await), [70]);
    assert_eq!(
        skips(&api).await,
        [
            (
                71,
                "opened by a chat turn you didn't confirm through Yarvis".to_string()
            ),
            (72, "opened by a heads-down pass through Yarvis".to_string()),
        ]
    );
}

/// Answers a create with a 502, the viewer's login, and `recent` as the
/// viewer's newest issues on acme/widget.
fn answer_lost_create(fake: &Fake, recent: Value, feed: Vec<Value>) {
    fake.answer(
        move |seen| match (seen.method.as_str(), seen.path.as_str()) {
            ("POST", "/repos/acme/widget/issues") => {
                json_reply(502, &json!({ "message": "Bad Gateway" }))
            }
            ("GET", "/repos/acme/widget/issues") => json_reply(200, &recent),
            ("POST", "/graphql") if seen.body.to_string().contains("viewer") => {
                json_reply(200, &json!({ "data": { "viewer": { "login": "me" } } }))
            }
            ("POST", "/graphql") => page(&feed, None),
            ("GET", "/repos/acme/widget") => json_reply(200, &json!({ "private": true })),
            _ => json_reply(404, &json!({ "message": "Not Found" })),
        },
    );
}

async fn create_as_pass(api: &Api, repo: Uuid, title: &str) -> Value {
    let pass = ToolDeps {
        unattended: true,
        ..ToolDeps::for_metadata(&api.state)
    };
    run_tool(
        &tools::tools(&pass),
        "create_repo_issue",
        json!({ "repoId": repo, "title": title }),
    )
    .await
    .unwrap()
}

async fn pending_rows(api: &Api) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM factory_created_issues WHERE number IS NULL")
        .fetch_one(api.db())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_create_github_made_despite_an_error_is_found_and_recorded() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let now = chrono::Utc::now().to_rfc3339();
    answer_lost_create(
        &fake,
        json!([
            { "number": 81, "title": "Something else", "created_at": now },
            { "number": 80, "title": "Lost one", "created_at": now },
        ]),
        vec![],
    );

    let result = create_as_pass(&api, repo, "Lost one").await;
    assert!(
        result["error"].as_str().unwrap().contains("as #80"),
        "{result}"
    );
    assert_eq!(pending_rows(&api).await, 0);
    assert_eq!(
        untrusted_origin(api.db(), &only(repo), 80).await.unwrap(),
        Some(IssueOrigin::Pass)
    );
}

#[tokio::test]
async fn a_lost_create_holds_issues_with_its_title_until_it_is_cleared() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    let now = chrono::Utc::now().to_rfc3339();
    let titled = |number: i64, title: &str| {
        let mut issue = node(number, ME, &[]);
        issue["title"] = json!(title);
        issue["createdAt"] = json!(now);
        issue
    };
    let feed_nodes = vec![titled(1, "Lost one"), titled(2, "Something else")];
    answer_lost_create(&fake, json!([]), feed_nodes);
    let result = create_as_pass(&api, repo, "Lost one").await;
    assert!(result["error"].is_string(), "{result}");
    assert_eq!(pending_rows(&api).await, 1);

    // Past the hour, only the issue with its title is still held.
    sqlx::query("UPDATE factory_created_issues SET created_at = now() - interval '2 hours'")
        .execute(api.db())
        .await
        .unwrap();
    // Opened after the pending row, by GitHub's clock.
    set_lines(&api, vec![fed_line(repo, 2, true)]).await;
    feed(&api.state).await.unwrap();
    assert_eq!(numbers(&line_runs(&api).await), [2]);
    assert_eq!(
        skips(&api).await,
        [(
            1,
            "opened while an issue an unwatched turn was creating hadn't reported back".to_string()
        )]
    );

    // A week on, the row is cleared and the issue can be fed.
    sqlx::query("UPDATE factory_created_issues SET created_at = now() - interval '8 days'")
        .execute(api.db())
        .await
        .unwrap();
    feed(&api.state).await.unwrap();
    assert_eq!(pending_rows(&api).await, 0);
    assert_eq!(numbers(&line_runs(&api).await), [1, 2]);
}

#[tokio::test]
async fn the_assistant_can_cancel_a_fed_ticket_but_not_start_it() {
    let (mut api, fake) = setup(Some("ghp_test")).await;
    no_background_ticks(&mut api);
    let repo = add_repo(&api).await;
    set_lines(&api, vec![fed_line(repo, 1, true)]).await;
    answer_feed(&fake, vec![node(1, ME, &[])]);
    feed(&api.state).await.unwrap();
    let run = line_runs(&api).await.remove(0);
    let (request, _) = open_request(&api, run.id).await.unwrap();
    let family = factory_tools(&ToolDeps::for_metadata(&api.state));

    let refused = run_tool(
        &family,
        "factory_answer",
        json!({ "requestId": request, "choice": "Start" }),
    )
    .await
    .unwrap();
    assert!(
        refused["error"]
            .as_str()
            .unwrap_or_default()
            .contains("Factory page"),
        "{refused}"
    );
    assert!(
        get_run(api.db(), run.id)
            .await
            .unwrap()
            .unwrap()
            .awaiting_confirm
    );
    assert!(open_request(&api, run.id).await.is_some());

    let cancelled = run_tool(
        &family,
        "factory_answer",
        json!({ "requestId": request, "choice": "Cancel the run" }),
    )
    .await
    .unwrap();
    assert!(cancelled["error"].is_null(), "{cancelled}");
    assert_eq!(
        get_run(api.db(), run.id).await.unwrap().unwrap().status,
        "cancelled"
    );
}
