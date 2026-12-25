//! Tests for filing a run's tickets in its line's tracker: GitHub issues or
//! Azure Boards work items, linked to their PRs and closed when they merge.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use yarvis_server::features::factory::queue::retry_ticket;
use yarvis_server::features::factory::tracker::sync;
use yarvis_server::features::workspaces::state::State;

use crate::azure_boards::{configure, fake_azure};
use crate::common::features::Api;
use crate::factory_pr_review::Forge;
use crate::factory_refine::Refine;
use crate::github::{Fake, json_reply, setup};

fn offline_workspaces(api: &mut Api) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    api.state.workspaces = State::with_root(root.path())
        .with_git(Arc::new(Forge::new().git()))
        .with_starter(|_| Box::pin(async { Err("no sessions in tests".to_string()) }));
    root
}

/// A run its planner has split into two tickets.
async fn split(tracker: Value, prepare: impl FnOnce(&mut Api)) -> Refine {
    let line = json!({ "breakdown": "always", "tracker": tracker });
    let refine = Refine::start_with(line, |api| {
        prepare(api);
        offline_workspaces(api)
    })
    .await;
    refine.hold_planning_active().await;
    refine
        .report_ok(json!({ "verdict": "complete", "criteria": ["Saves", "Loads"] }))
        .await;
    let ticket = |title: &str, covers: u32| {
        json!({
            "title": title,
            "scope": format!("Only the {title} part."),
            "covers": [covers],
            "dependsOn": [],
            "expectedPaths": [title],
        })
    };
    let tickets = [ticket("Store", 1), ticket("Page", 2)];
    refine
        .report_ok(json!({ "tickets": tickets, "checks": [] }))
        .await;
    refine
}

/// GitHub, giving each new issue the next number from 101.
async fn github_split(create_status: u16) -> (Refine, Fake) {
    let (with_github, github) = setup(Some("ghp_test")).await;
    let next = Mutex::new(100);
    github.answer(move |seen| {
        if seen.method != "POST" || !seen.path.ends_with("/issues") {
            return json_reply(200, &json!({}));
        }
        let mut number = next.lock().unwrap();
        *number += 1;
        let url = format!("https://github.com/acme/widget/issues/{number}");
        json_reply(
            create_status,
            &json!({ "number": *number, "html_url": url }),
        )
    });
    let refine = split(json!({ "kind": "github" }), |api| *api = with_github).await;
    (refine, github)
}

/// A tick, then the tracker job.
async fn tick(refine: &Refine) {
    refine.tick().await;
    sync(&refine.api().state).await.unwrap();
}

fn sent_to(github: &Fake, method: &str, path: &str) -> Vec<Value> {
    let seen = github.seen();
    let matching = seen.iter().filter(|s| s.method == method && s.path == path);
    matching.map(|s| s.body.clone()).collect()
}

/// Gives every ticket a PR and `status`.
async fn move_tickets(refine: &Refine, status: &str) {
    sqlx::query(
        "UPDATE factory_tickets
         SET status = $1, status_changed_at = now(), pr_number = 40 + number,
             pr_url = 'https://github.com/acme/widget/pull/' || (40 + number)",
    )
    .bind(status)
    .execute(refine.api().db())
    .await
    .unwrap();
}

#[tokio::test]
async fn split_tickets_become_issues_that_follow_their_prs() {
    let (refine, github) = github_split(201).await;
    tick(&refine).await;
    tick(&refine).await;
    let filed = sent_to(&github, "POST", "/repos/acme/widget/issues");
    assert_eq!(filed.len(), 2, "{filed:?}");
    assert_eq!(filed[0]["title"], "Store");
    let body = filed[0]["body"].as_str().unwrap();
    assert!(body.starts_with("Part of #7."), "{body}");
    assert!(body.contains("1. Saves"), "{body}");
    // Not known to be private, so the planner's own notes stay out.
    assert!(!body.contains("Only the Store part."), "{body}");
    let run = refine.run().await;
    let urls: Vec<_> = run
        .current_tickets()
        .map(|t| t.tracker_url.clone().unwrap())
        .collect();
    assert_eq!(
        urls,
        [
            "https://github.com/acme/widget/issues/101",
            "https://github.com/acme/widget/issues/102"
        ]
    );
    // What keeps a feeder from queueing them.
    let origins: Vec<(Option<i32>, String)> =
        sqlx::query_as("SELECT number, origin FROM factory_created_issues ORDER BY number")
            .fetch_all(refine.api().db())
            .await
            .unwrap();
    assert_eq!(
        origins,
        [(Some(101), "factory".into()), (Some(102), "factory".into())]
    );

    move_tickets(&refine, "pr_open").await;
    tick(&refine).await;
    assert!(sent_to(&github, "PATCH", "/repos/acme/widget/issues/102").is_empty());
    move_tickets(&refine, "merged").await;
    tick(&refine).await;
    tick(&refine).await;
    assert_eq!(
        sent_to(&github, "POST", "/repos/acme/widget/issues/101/comments"),
        [json!({ "body": "Built in https://github.com/acme/widget/pull/41." })]
    );
    assert_eq!(
        sent_to(&github, "PATCH", "/repos/acme/widget/issues/102"),
        [json!({ "state": "closed" })]
    );
}

#[tokio::test]
async fn a_ticket_that_cant_be_filed_is_tried_once_and_still_builds() {
    let (refine, github) = github_split(500).await;
    tick(&refine).await;
    tick(&refine).await;
    let failed: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM factory_events WHERE kind = 'tracker_failed'")
            .fetch_one(refine.api().db())
            .await
            .unwrap();
    assert_eq!(failed, 2);
    assert_eq!(
        sent_to(&github, "POST", "/repos/acme/widget/issues").len(),
        2
    );
    let run = refine.run().await;
    assert!(run.current_tickets().all(|t| t.workspace_id.is_some()));
}

#[tokio::test]
async fn a_ticket_built_again_keeps_its_issue() {
    let (refine, github) = github_split(201).await;
    tick(&refine).await;
    let run = refine.run().await;
    let first = run.current_tickets().next().unwrap().clone();
    sqlx::query("UPDATE factory_tickets SET status = 'failed' WHERE id = $1")
        .bind(first.id)
        .execute(refine.api().db())
        .await
        .unwrap();
    retry_ticket(&refine.api().state, first.id).await.unwrap();
    tick(&refine).await;
    let run = refine.run().await;
    let again = run
        .current_tickets()
        .find(|t| t.number == first.number)
        .unwrap();
    assert_ne!(again.id, first.id);
    assert_eq!(again.tracker_url, first.tracker_url);
    assert_eq!(
        sent_to(&github, "POST", "/repos/acme/widget/issues").len(),
        2
    );
}

#[tokio::test]
async fn an_issue_built_in_one_pr_is_not_filed_again() {
    let (with_github, github) = setup(Some("ghp_test")).await;
    let refine = Refine::start_with(json!({ "tracker": { "kind": "github" } }), |api| {
        *api = with_github;
        offline_workspaces(api)
    })
    .await;
    refine.hold_planning_active().await;
    refine
        .report_ok(json!({ "verdict": "complete", "criteria": ["Saves"] }))
        .await;
    tick(&refine).await;
    assert!(sent_to(&github, "POST", "/repos/acme/widget/issues").is_empty());
    // The same run from a description has no issue yet.
    sqlx::query("UPDATE factory_runs SET source_kind = 'description', source_number = NULL, source_url = NULL")
        .execute(refine.api().db())
        .await
        .unwrap();
    sync(&refine.api().state).await.unwrap();
    assert_eq!(
        sent_to(&github, "POST", "/repos/acme/widget/issues").len(),
        1
    );
}

#[tokio::test]
async fn azure_items_go_under_one_for_the_run_and_end_finished() {
    let item = json!({
        "id": 11,
        "fields": {
            "System.TeamProject": "Portal",
            "System.WorkItemType": "Task",
            "System.State": "New",
        },
    });
    let states = json!({ "value": [
        { "name": "New", "category": "Proposed" },
        { "name": "Removed", "category": "Removed" },
        { "name": "Closed", "category": "Completed" },
    ] });
    let mut sent = None;
    let tracker = json!({
        "kind": "azureBoards", "project": "Portal", "itemType": "Task", "areaPath": "Portal\\Web",
    });
    let refine = split(tracker, |api| {
        configure(api, "https://dev.azure.com/acme");
        let routes = vec![
            ("POST /Portal/_apis/wit/workitems/$Task", Ok(item.clone())),
            ("GET /_apis/wit/workitems/11", Ok(item.clone())),
            ("PATCH /_apis/wit/workitems/11", Ok(item.clone())),
            (
                "GET /Portal/_apis/wit/workitemtypes/Task/states",
                Ok(states.clone()),
            ),
        ];
        sent = Some(fake_azure::install_routes(api, routes));
    })
    .await;
    let sent = sent.unwrap();
    let bodies = |method: &str| -> Vec<String> {
        let sent = sent.lock().unwrap();
        let matching = sent.iter().filter(|(m, ..)| m == method);
        matching.map(|(.., body)| body.to_string()).collect()
    };
    tick(&refine).await;
    let filed = bodies("POST");
    assert_eq!(filed.len(), 3, "{filed:?}");
    assert!(filed[1].contains("Only the Store part."), "{}", filed[1]);
    assert!(!filed[0].contains("Hierarchy-Reverse"), "{}", filed[0]);
    for (item, title) in filed[1..].iter().zip(["Store", "Page"]) {
        assert!(item.contains(title), "{item}");
        assert!(item.contains("Portal\\\\Web"), "{item}");
        assert!(item.contains("Hierarchy-Reverse"), "{item}");
        assert!(item.contains("/_apis/wit/workitems/11"), "{item}");
    }

    move_tickets(&refine, "merged").await;
    sqlx::query("UPDATE factory_runs SET status = 'merged', stage = NULL, finished_at = now()")
        .execute(refine.api().db())
        .await
        .unwrap();
    tick(&refine).await;
    tick(&refine).await;
    let changes = bodies("PATCH");
    let count = |what: &str| changes.iter().filter(|c| c.contains(what)).count();
    assert_eq!(count("Hyperlink"), 2, "{changes:?}");
    // Two tickets and the run.
    assert_eq!(count("\"Closed\""), 3, "{changes:?}");
}
