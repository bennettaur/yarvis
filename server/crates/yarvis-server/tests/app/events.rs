//! The emission hook tests for chat sessions and tasks live with those
//! modules.

use axum::http::StatusCode;
use serde_json::{Value, json};
use yarvis_db::Timestamp;
use yarvis_server::features::events::*;

use crate::common::features::Api;

fn at(raw: &str) -> Option<Timestamp> {
    Timestamp::parse(raw)
}

fn event_type(name: &str) -> EventType {
    EventType::parse(name).unwrap_or_else(|| panic!("{name} isn't an event type"))
}

fn event_of(name: &str) -> NewEvent<'static> {
    NewEvent::new(event_type(name))
}

fn types(names: &[&str]) -> ListEvents {
    ListEvents {
        types: names.iter().map(|name| event_type(name)).collect(),
        ..ListEvents::default()
    }
}

#[tokio::test]
async fn records_and_lists_an_event() {
    let api = Api::new().await;
    let rec = record_event(
        api.db(),
        &NewEvent {
            source: Some("github"),
            payload: Some(json!({ "owner": "a", "repo": "b", "number": 1 })),
            ..event_of("pr.viewed")
        },
    )
    .await
    .unwrap();
    assert_eq!(rec.kind, "pr.viewed");
    assert!(rec.processed_at.is_none());
    let all = list_events(api.db(), &ListEvents::default()).await.unwrap();
    assert!(all.iter().any(|e| e.id == rec.id));
}

#[tokio::test]
async fn filters_by_type_and_unprocessed_state() {
    let api = Api::new().await;
    record_event(api.db(), &event_of("pr.viewed"))
        .await
        .unwrap();
    let processed = record_event(api.db(), &event_of("alarm.created"))
        .await
        .unwrap();
    mark_events_processed(api.db(), &[processed.id])
        .await
        .unwrap();

    let prs = list_events(api.db(), &types(&["pr.viewed"])).await.unwrap();
    assert_eq!(prs.len(), 1);
    assert_eq!(prs[0].kind, "pr.viewed");

    let unprocessed = list_events(
        api.db(),
        &ListEvents {
            unprocessed_only: true,
            ..ListEvents::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(unprocessed.len(), 1);
    assert_ne!(unprocessed[0].id, processed.id);
}

#[tokio::test]
async fn records_an_action_with_an_external_id_only_once() {
    let api = Api::new().await;
    let event = NewEvent {
        external_id: Some("github:review:R_1"),
        ..event_of("pr.approved")
    };
    let first = record_event_once(api.db(), &event).await.unwrap();
    let again = record_event_once(api.db(), &event).await.unwrap();
    emit_event(api.db(), event.clone()).await;
    assert_eq!(
        first.unwrap().external_id.as_deref(),
        Some("github:review:R_1")
    );
    assert!(again.is_none());
    assert_eq!(
        count_events(api.db(), &types(&["pr.approved"]))
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn emit_event_swallows_failures() {
    let api = Api::new().await;
    // A constraint the insert breaks stands in for any persistence failure.
    sqlx::query("ALTER TABLE events ADD CONSTRAINT refuse CHECK (type <> 'alarm.created')")
        .execute(api.db())
        .await
        .unwrap();
    emit_event(api.db(), event_of("alarm.created")).await;
    sqlx::query("ALTER TABLE events DROP CONSTRAINT refuse")
        .execute(api.db())
        .await
        .unwrap();
    record_event(api.db(), &event_of("pr.viewed"))
        .await
        .unwrap();
    assert_eq!(
        count_events(api.db(), &ListEvents::default())
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn orders_newest_first_by_occurred_at() {
    let api = Api::new().await;
    let older = record_event(
        api.db(),
        &NewEvent {
            occurred_at: at("2020-01-01T00:00:00Z"),
            ..event_of("pr.viewed")
        },
    )
    .await
    .unwrap();
    let newer = record_event(
        api.db(),
        &NewEvent {
            occurred_at: at("2024-01-01T00:00:00Z"),
            ..event_of("pr.viewed")
        },
    )
    .await
    .unwrap();
    let all = list_events(api.db(), &types(&["pr.viewed"])).await.unwrap();
    assert_eq!(
        all.iter().map(|e| e.id).collect::<Vec<_>>(),
        [newer.id, older.id]
    );
}

#[tokio::test]
async fn pages_with_a_total_that_matches_the_filter() {
    let api = Api::new().await;
    for _ in 0..5 {
        record_event(api.db(), &event_of("pr.viewed"))
            .await
            .unwrap();
    }
    record_event(api.db(), &event_of("alarm.created"))
        .await
        .unwrap();
    let page = page_events(
        api.db(),
        &ListEvents {
            limit: Some(2),
            offset: Some(2),
            ..types(&["pr.viewed"])
        },
    )
    .await
    .unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.total, 5);
    assert_eq!(
        count_events(api.db(), &ListEvents::default())
            .await
            .unwrap(),
        6
    );
}

#[tokio::test]
async fn matches_a_search_against_type_source_and_payload() {
    let api = Api::new().await;
    record_event(
        api.db(),
        &NewEvent {
            source: Some("github"),
            payload: Some(json!({ "title": "Add pgvector index" })),
            ..event_of("pr.approved")
        },
    )
    .await
    .unwrap();
    record_event(
        api.db(),
        &NewEvent {
            source: Some("alarms"),
            ..event_of("alarm.created")
        },
    )
    .await
    .unwrap();
    let search = |q: &str| ListEvents {
        search: Some(q.to_string()),
        ..ListEvents::default()
    };
    for (q, want) in [("pgvector", 1), ("alarms", 1), ("pr.", 1), ("%", 0)] {
        let got = list_events(api.db(), &search(q)).await.unwrap().len();
        assert_eq!(got, want, "searching {q:?}");
    }
}

#[tokio::test]
async fn filters_by_several_types_and_reads_oldest_first() {
    let api = Api::new().await;
    let first = record_event(
        api.db(),
        &NewEvent {
            occurred_at: at("2026-01-01T00:00:00Z"),
            ..event_of("pr.approved")
        },
    )
    .await
    .unwrap();
    let second = record_event(
        api.db(),
        &NewEvent {
            occurred_at: at("2026-01-02T00:00:00Z"),
            ..event_of("pr.merged")
        },
    )
    .await
    .unwrap();
    record_event(api.db(), &event_of("alarm.created"))
        .await
        .unwrap();
    let rows = list_events(
        api.db(),
        &ListEvents {
            oldest_first: true,
            ..types(&["pr.approved", "pr.merged"])
        },
    )
    .await
    .unwrap();
    assert_eq!(
        rows.iter().map(|r| r.id).collect::<Vec<_>>(),
        [first.id, second.id]
    );
}

#[tokio::test]
async fn marks_a_batch_processed() {
    let api = Api::new().await;
    let a = record_event(api.db(), &event_of("pr.viewed"))
        .await
        .unwrap();
    let b = record_event(api.db(), &event_of("pr.merged"))
        .await
        .unwrap();
    assert_eq!(mark_events_processed(api.db(), &[a.id]).await.unwrap(), 1);
    assert_eq!(mark_events_processed(api.db(), &[]).await.unwrap(), 0);
    let unprocessed = list_events(
        api.db(),
        &ListEvents {
            unprocessed_only: true,
            ..ListEvents::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(unprocessed.iter().map(|r| r.id).collect::<Vec<_>>(), [b.id]);
}

#[tokio::test]
async fn counts_by_type_over_a_window() {
    let api = Api::new().await;
    record_event(
        api.db(),
        &NewEvent {
            occurred_at: at("2026-01-01T00:00:00Z"),
            ..event_of("pr.approved")
        },
    )
    .await
    .unwrap();
    record_event(api.db(), &event_of("pr.approved"))
        .await
        .unwrap();
    record_event(api.db(), &event_of("pr.merged"))
        .await
        .unwrap();
    let counts = count_events_by_type(
        api.db(),
        &ListEvents {
            since: at("2026-01-02T00:00:00Z"),
            ..ListEvents::default()
        },
    )
    .await
    .unwrap();
    let pairs: Vec<_> = counts.iter().map(|c| (c.kind.as_str(), c.count)).collect();
    assert_eq!(pairs, [("pr.approved", 1), ("pr.merged", 1)]);
}

#[tokio::test]
async fn route_records_a_ui_event_and_lists_it() {
    let api = Api::new().await;
    let (status, row) = api
        .call(
            "POST",
            "/api/events",
            Some(json!({
                "type": "pr.viewed", "source": "github",
                "payload": { "owner": "a", "repo": "b", "number": 7 }
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{row}");
    // The shape clients decode: camelCase, and dates as JavaScript wrote them.
    assert!(row["occurredAt"].as_str().unwrap().ends_with('Z'));
    assert_eq!(row["occurredAt"].as_str().unwrap().len(), 24);
    assert_eq!(row["processedAt"], Value::Null);

    let (status, page) = api.get("/api/events").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["type"], "pr.viewed");
    assert_eq!(page["limit"], 100);
    assert_eq!(page["offset"], 0);
}

#[tokio::test]
async fn route_rejects_unknown_types() {
    let api = Api::new().await;
    let (status, _) = api
        .call(
            "POST",
            "/api/events",
            Some(json!({ "type": "ui.clicked", "payload": {} })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = api.get("/api/events?type=bogus").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn route_filters_by_type() {
    let api = Api::new().await;
    for kind in ["pr.viewed", "alarm.created"] {
        api.call("POST", "/api/events", Some(json!({ "type": kind })))
            .await;
    }
    let (_, page) = api.get("/api/events?type=alarm.created").await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["type"], "alarm.created");
}

#[tokio::test]
async fn route_falls_back_to_the_default_on_a_bad_limit() {
    let api = Api::new().await;
    api.call("POST", "/api/events", Some(json!({ "type": "pr.viewed" })))
        .await;
    for limit in ["-5", "0", "abc"] {
        let (status, page) = api.get(&format!("/api/events?limit={limit}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn route_paginates_and_searches_the_payload() {
    let api = Api::new().await;
    for number in [1, 2, 3] {
        let title = if number == 2 { "Fix flaky login" } else { "x" };
        api.call(
            "POST",
            "/api/events",
            Some(json!({
                "type": "pr.viewed", "source": "github",
                "payload": { "owner": "a", "repo": "b", "number": number, "title": title }
            })),
        )
        .await;
    }
    let (_, first) = api.get("/api/events?limit=2&offset=0").await;
    assert_eq!(first["items"].as_array().unwrap().len(), 2);
    assert_eq!(first["total"], 3);
    let (_, second) = api.get("/api/events?limit=2&offset=2").await;
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert_eq!(second["total"], 3);
    let (_, found) = api.get("/api/events?q=flaky%20login").await;
    assert_eq!(found["total"], 1);
    assert_eq!(found["items"][0]["payload"]["number"], 2);
}

#[tokio::test]
async fn route_lists_the_known_types() {
    let api = Api::new().await;
    let (_, body) = api.get("/api/events/types").await;
    let types: Vec<_> = body["types"].as_array().unwrap().iter().collect();
    assert!(types.contains(&&json!("pr.approved")));
    assert!(types.contains(&&json!("workspace.archived")));
}

#[tokio::test]
async fn route_requires_authentication_and_the_proxys_scopes() {
    let api = Api::new().await;
    let (status, _) = api.call_as(None, "GET", "/api/events", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // A write needs `chat`, as it did through the proxy.
    let reader = api.token_with(&[yarvis_server::auth::Scope::Read]).await;
    let (status, _) = api.call_as(Some(&reader), "GET", "/api/events", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = api
        .call_as(
            Some(&reader),
            "POST",
            "/api/events",
            Some(json!({ "type": "pr.viewed" })),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

async fn post_event(api: &Api, body: Value) -> (StatusCode, Value) {
    api.call("POST", "/api/events", Some(body)).await
}

#[tokio::test]
async fn route_refuses_a_malformed_body() {
    let api = Api::new().await;
    for body in [
        json!({ "type": "pr.viewed", "source": "" }),
        json!({ "type": "pr.viewed", "payload": [1, 2] }),
        json!({ "type": "pr.viewed", "occurredAt": "nope" }),
    ] {
        let (status, _) = post_event(&api, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (_, page) = api.get("/api/events").await;
    assert_eq!(page["total"], 0);
}

#[tokio::test]
async fn route_stores_the_time_it_was_given() {
    let api = Api::new().await;
    let (status, row) = post_event(
        &api,
        json!({ "type": "pr.viewed", "occurredAt": "2026-01-02T03:04:05+02:00" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{row}");
    assert_eq!(row["occurredAt"], "2026-01-02T01:04:05.000Z");
    let stored: String = sqlx::query_scalar(
        "SELECT to_char(occurred_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS') FROM events",
    )
    .fetch_one(api.db())
    .await
    .unwrap();
    assert_eq!(stored, "2026-01-02T01:04:05");
}

#[tokio::test]
async fn route_lists_only_unprocessed_events_on_request() {
    let api = Api::new().await;
    let (_, done) = post_event(&api, json!({ "type": "pr.viewed" })).await;
    let (_, pending) = post_event(&api, json!({ "type": "pr.merged" })).await;
    sqlx::query("UPDATE events SET processed_at = now() WHERE id = $1::uuid")
        .bind(done["id"].as_str().unwrap())
        .execute(api.db())
        .await
        .unwrap();
    let (_, page) = api.get("/api/events?unprocessed=true").await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["id"], pending["id"]);
    let (_, page) = api.get("/api/events").await;
    assert_eq!(page["total"], 2);
}

#[tokio::test]
async fn route_filters_by_a_time_window() {
    let api = Api::new().await;
    for day in ["01", "02", "03"] {
        post_event(
            &api,
            json!({ "type": "pr.viewed", "occurredAt": format!("2026-01-{day}T00:00:00Z") }),
        )
        .await;
    }
    let (_, page) = api
        .get("/api/events?since=2026-01-01T12:00:00Z&until=2026-01-02T12:00:00Z")
        .await;
    assert_eq!(page["total"], 1);
    assert_eq!(page["items"][0]["occurredAt"], "2026-01-02T00:00:00.000Z");
    let (_, page) = api.get("/api/events?since=2026-01-01T12:00:00Z").await;
    assert_eq!(page["total"], 2);
    let (_, page) = api.get("/api/events?until=2026-01-01T12:00:00Z").await;
    assert_eq!(page["total"], 1);
}

#[tokio::test]
async fn route_leaves_out_the_before_bound_and_combines_it_with_filters() {
    let api = Api::new().await;
    for (kind, at) in [
        ("pr.viewed", "2026-01-01T09:00:00Z"),
        ("pr.viewed", "2026-01-01T09:00:59.999Z"),
        ("pr.viewed", "2026-01-01T09:01:00Z"),
        ("alarm.created", "2026-01-01T09:00:30Z"),
    ] {
        post_event(&api, json!({ "type": kind, "occurredAt": at })).await;
    }
    let (_, page) = api
        .get("/api/events?since=2026-01-01T09:00:00Z&before=2026-01-01T09:01:00Z&type=pr.viewed&limit=1&offset=1")
        .await;
    assert_eq!(page["total"], 2);
    assert_eq!(page["items"][0]["occurredAt"], "2026-01-01T09:00:00.000Z");
}

#[tokio::test]
async fn route_refuses_a_range_that_ends_before_it_starts() {
    let api = Api::new().await;
    for query in [
        "since=2026-01-02T00:00:00Z&until=2026-01-01T00:00:00Z",
        "since=2026-01-02T00:00:00Z&before=2026-01-02T00:00:00Z",
    ] {
        let (status, body) = api.get(&format!("/api/events?{query}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
        assert_eq!(body["error"], "The end of the range is before its start.");
    }
    let (status, _) = api
        .get("/api/events?since=2026-01-02T00:00:00Z&until=2026-01-02T00:00:00Z")
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn route_caps_the_page_size() {
    let api = Api::new().await;
    let (status, page) = api.get("/api/events?limit=5000").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["limit"], 1000);
}

#[tokio::test]
async fn route_filters_by_repeated_types() {
    let api = Api::new().await;
    for kind in ["pr.viewed", "pr.merged", "alarm.created"] {
        post_event(&api, json!({ "type": kind })).await;
    }
    let (_, page) = api.get("/api/events?type=pr.viewed&type=pr.merged").await;
    assert_eq!(page["total"], 2);
    let mut kinds: Vec<_> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    kinds.sort();
    assert_eq!(kinds, ["pr.merged", "pr.viewed"]);
}

#[tokio::test]
async fn route_refuses_a_revoked_device() {
    let api = Api::new().await;
    let (status, _) = api.get("/api/events").await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query("UPDATE devices SET revoked_at = $1")
        .bind(yarvis_db::testing::now_ms())
        .execute(api.state.store.db().unwrap())
        .await
        .unwrap();
    let (status, _) = api.get("/api/events").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn paths_that_only_look_like_routes_are_not_found() {
    let api = Api::new().await;
    for path in ["/api/todos/%2e%2e", "/api/events/a%2Fb"] {
        let (status, _) = api.get(path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

#[tokio::test]
async fn routes_answer_503_while_the_database_isnt_ready() {
    let api = Api::without_db().await;
    let (status, body) = api.get("/api/events").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "database_unavailable");
    let (status, body) = post_event(&api, json!({ "type": "pr.viewed" })).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "database_unavailable");
}
