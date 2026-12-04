//! Ported from `sidecar/src/alarms/service.test.ts` and
//! `sidecar/src/alarms/routes.test.ts`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_server::db_notify::DbNotice;
use yarvis_server::features::alarms::*;

use crate::common::features::Api;

const MISSING: &str = "00000000-0000-4000-8000-000000000000";

fn in_minutes(m: i64) -> Timestamp {
    Timestamp(chrono::Utc::now() + chrono::TimeDelta::minutes(m))
}

fn in_ms(ms: i64) -> Timestamp {
    Timestamp(chrono::Utc::now() + chrono::TimeDelta::milliseconds(ms))
}

async fn create(api: &Api, label: &str, fire_at: Timestamp, source: AlarmSource) -> AlarmRow {
    create_alarm(
        api.db(),
        NewAlarm {
            label: label.into(),
            fire_at,
            sound: None,
            meet_link: None,
            source,
        },
    )
    .await
    .unwrap()
}

async fn app_alarm(api: &Api, label: &str, fire_at: Timestamp) -> AlarmRow {
    create(api, label, fire_at, AlarmSource::App).await
}

/// A row from a status change that is expected to succeed.
fn changed(result: sqlx::Result<Result<AlarmRow, AlarmChangeError>>) -> AlarmRow {
    result.unwrap().expect("expected a row")
}

// The alarm service.

#[tokio::test]
async fn fires_each_due_alarm_once_even_when_claimed_twice() {
    let api = Api::new().await;
    let due = app_alarm(&api, "due", in_minutes(-1)).await;
    app_alarm(&api, "later", in_minutes(10)).await;

    let first = claim_due_alarms(api.db(), Timestamp::now()).await.unwrap();
    let second = claim_due_alarms(api.db(), Timestamp::now()).await.unwrap();

    assert_eq!(first.iter().map(|a| a.id).collect::<Vec<_>>(), [due.id]);
    assert_eq!(first[0].status, AlarmStatus::Fired);
    assert!(second.is_empty());
}

#[tokio::test]
async fn reports_the_next_scheduled_alarm_ignoring_ones_already_dealt_with() {
    let api = Api::new().await;
    let soon = app_alarm(&api, "soon", in_minutes(5)).await;
    let later = app_alarm(&api, "later", in_minutes(20)).await;
    assert_eq!(next_due_at(api.db()).await.unwrap(), Some(soon.fire_at));

    changed(cancel_alarm(api.db(), &api.state.events, soon.id).await);
    assert_eq!(next_due_at(api.db()).await.unwrap(), Some(later.fire_at));
}

#[tokio::test]
async fn puts_a_snoozed_alarm_back_on_the_schedule() {
    let api = Api::new().await;
    let alarm = app_alarm(&api, "a", in_minutes(-1)).await;
    claim_due_alarms(api.db(), Timestamp::now()).await.unwrap();

    let snoozed = changed(snooze_alarm(api.db(), &api.state.events, alarm.id, 5).await);

    assert_eq!(snoozed.status, AlarmStatus::Scheduled);
    assert!(snoozed.fire_at > in_minutes(4));
}

#[tokio::test]
async fn reports_an_alarm_that_doesnt_exist() {
    let api = Api::new().await;
    let id = Uuid::parse_str(MISSING).unwrap();
    assert_eq!(
        acknowledge_alarm(api.db(), &api.state.events, id)
            .await
            .unwrap()
            .unwrap_err(),
        AlarmChangeError::NotFound
    );
}

#[tokio::test]
async fn wont_bring_back_an_alarm_the_user_already_dealt_with() {
    let api = Api::new().await;
    let alarm = app_alarm(&api, "a", in_minutes(-1)).await;
    claim_due_alarms(api.db(), Timestamp::now()).await.unwrap();
    changed(cancel_alarm(api.db(), &api.state.events, alarm.id).await);

    // A stale overlay's snooze or acknowledge, after a cancel in another window.
    let conflict = AlarmChangeError::Conflict(AlarmStatus::Cancelled);
    let snooze = snooze_alarm(api.db(), &api.state.events, alarm.id, 5).await;
    assert_eq!(snooze.unwrap().unwrap_err(), conflict);
    let ack = acknowledge_alarm(api.db(), &api.state.events, alarm.id).await;
    assert_eq!(ack.unwrap().unwrap_err(), conflict);
    let current = get_alarm(api.db(), alarm.id).await.unwrap().unwrap();
    assert_eq!(current.status, AlarmStatus::Cancelled);
}

#[tokio::test]
async fn only_snoozes_or_acknowledges_an_alarm_that_is_ringing() {
    let api = Api::new().await;
    let alarm = app_alarm(&api, "a", in_minutes(5)).await;

    let conflict = AlarmChangeError::Conflict(AlarmStatus::Scheduled);
    let snooze = snooze_alarm(api.db(), &api.state.events, alarm.id, 5).await;
    assert_eq!(snooze.unwrap().unwrap_err(), conflict);
    let ack = acknowledge_alarm(api.db(), &api.state.events, alarm.id).await;
    assert_eq!(ack.unwrap().unwrap_err(), conflict);
    let cancelled = changed(cancel_alarm(api.db(), &api.state.events, alarm.id).await);
    assert_eq!(cancelled.status, AlarmStatus::Cancelled);
}

#[tokio::test]
async fn matches_a_meeting_alarm_by_label_and_a_near_fire_time() {
    let api = Api::new().await;
    let fire_at = in_minutes(30);
    app_alarm(&api, "Meeting: Standup", fire_at).await;

    let near = Timestamp(fire_at.0 + chrono::TimeDelta::seconds(30));
    let found = |label: &'static str, at: Timestamp| {
        let db = api.db().clone();
        async move { find_meeting_alarm(&db, label, at).await.unwrap() }
    };
    assert!(found("Meeting: Standup", near).await.is_some());
    assert!(found("Meeting: Standup", in_minutes(60)).await.is_none());
    assert!(found("Meeting: Retro", fire_at).await.is_none());
}

#[tokio::test]
async fn still_matches_a_meeting_alarm_the_user_cancelled() {
    let api = Api::new().await;
    let fire_at = in_minutes(30);
    let alarm = app_alarm(&api, "Meeting: Standup", fire_at).await;
    changed(cancel_alarm(api.db(), &api.state.events, alarm.id).await);

    let found = find_meeting_alarm(api.db(), "Meeting: Standup", fire_at)
        .await
        .unwrap();
    assert_eq!(found.map(|a| a.id), Some(alarm.id));
}

#[tokio::test]
async fn builds_a_meeting_alarm_the_way_the_calendar_does() {
    let start = Timestamp::parse("2026-05-25T09:00:00Z").unwrap();
    assert_eq!(meeting_alarm_label("Standup"), "Meeting: Standup");
    assert_eq!(
        meeting_fire_at(start).to_js_string(),
        "2026-05-25T08:59:00.000Z"
    );
}

#[tokio::test]
async fn lists_pending_alarms_soonest_first() {
    let api = Api::new().await;
    create(&api, "later", in_minutes(20), AlarmSource::App).await;
    create(&api, "sooner", in_minutes(5), AlarmSource::Chat).await;
    let done = app_alarm(&api, "done", in_minutes(1)).await;
    changed(cancel_alarm(api.db(), &api.state.events, done.id).await);

    let labels: Vec<_> = list_pending_alarms(api.db())
        .await
        .unwrap()
        .into_iter()
        .map(|a| a.label)
        .collect();
    assert_eq!(labels, ["sooner", "later"]);
}

#[tokio::test]
async fn tells_listeners_when_the_list_changes() {
    let api = Api::new().await;
    let mut rx = api.state.db_notify.subscribe(CHANNEL);

    let alarm = app_alarm(&api, "a", in_minutes(5)).await;
    changed(cancel_alarm(api.db(), &api.state.events, alarm.id).await);
    // A change that didn't happen tells nobody.
    let _ = cancel_alarm(api.db(), &api.state.events, alarm.id).await;

    let mut heard = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        while let Ok(notice) = rx.recv().await {
            heard.push(notice);
        }
    })
    .await;
    assert_eq!(heard, [DbNotice::Changed, DbNotice::Changed]);
}

// The scheduler.

type Fired = Arc<Mutex<Vec<String>>>;

fn recording_scheduler(api: &Api, fired: &Fired) -> AlarmScheduler {
    let fired = fired.clone();
    let fire: FireFn = Arc::new(move |alarm| {
        fired.lock().unwrap().push(alarm.label);
        Box::pin(async { Ok(()) })
    });
    AlarmScheduler::new(api.state.db.clone(), api.state.db_notify.clone(), fire)
}

#[tokio::test]
async fn rings_due_alarms_and_waits_until_the_next_one() {
    let api = Api::new().await;
    app_alarm(&api, "due", in_minutes(-1)).await;
    app_alarm(&api, "soon", in_ms(10_000)).await;
    let fired = Fired::default();

    let wait = recording_scheduler(&api, &fired).tick().await;

    assert_eq!(*fired.lock().unwrap(), ["due"]);
    assert!(wait <= Duration::from_secs(10), "{wait:?}");
    assert!(wait > Duration::from_secs(5), "{wait:?}");
}

#[tokio::test]
async fn checks_again_within_the_longest_wait_when_nothing_is_scheduled() {
    let api = Api::new().await;
    let fired = Fired::default();

    let wait = recording_scheduler(&api, &fired).tick().await;

    assert!(fired.lock().unwrap().is_empty());
    assert_eq!(wait, MAX_WAIT);
}

#[tokio::test]
async fn puts_an_alarm_the_core_couldnt_ring_back_on_the_schedule_and_tries_again_soon() {
    let api = Api::new().await;
    app_alarm(&api, "due", in_minutes(-1)).await;
    let attempts = Arc::new(Mutex::new(0));
    let counter = attempts.clone();
    let fire: FireFn = Arc::new(move |_| {
        *counter.lock().unwrap() += 1;
        Box::pin(async { Err("core restarting".to_string()) })
    });
    let scheduler = AlarmScheduler::new(api.state.db.clone(), api.state.db_notify.clone(), fire);

    let wait = scheduler.tick().await;
    let listed = list_alarms(api.db()).await.unwrap();
    assert_eq!(listed[0].status, AlarmStatus::Scheduled);
    assert_eq!(wait, FIRE_RETRY);

    scheduler.tick().await;
    assert_eq!(*attempts.lock().unwrap(), 2);
}

#[tokio::test]
async fn doesnt_spin_on_an_alarm_it_cant_ring() {
    let api = Api::new().await;
    app_alarm(&api, "due", in_minutes(-1)).await;
    let attempts = Arc::new(Mutex::new(0));
    let counter = attempts.clone();
    let fire: FireFn = Arc::new(move |_| {
        *counter.lock().unwrap() += 1;
        Box::pin(async { Err("core restarting".to_string()) })
    });
    let task = tokio::spawn(
        AlarmScheduler::new(api.state.db.clone(), api.state.db_notify.clone(), fire).run(),
    );

    // Putting the alarm back notifies the scheduler, which mustn't take that
    // as a reason to try again before FIRE_RETRY.
    tokio::time::sleep(Duration::from_secs(1)).await;
    task.abort();
    let attempts = *attempts.lock().unwrap();
    assert!((1..=2).contains(&attempts), "{attempts} attempts");
}

#[tokio::test]
async fn resyncs_after_losing_the_listening_connection() {
    let api = Api::new().await;
    let mut rx = api.state.db_notify.subscribe(CHANNEL);
    // This test's own listener, so other tests' listeners keep theirs.
    let pid = api.state.db_notify.listener_pid().expect("not listening");

    sqlx::query("SELECT pg_terminate_backend($1)")
        .bind(pid)
        .execute(api.db())
        .await
        .unwrap();

    let resync = async { while rx.recv().await.unwrap() != DbNotice::Resync {} };
    tokio::time::timeout(Duration::from_secs(10), resync)
        .await
        .expect("no resync after the connection dropped");
}

/// Waits until the scheduler has rung `count` alarms.
async fn until_rung(fired: &Fired, count: usize) {
    let rang = async {
        while fired.lock().unwrap().len() < count {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), rang)
        .await
        .expect("the scheduler didn't ring in time");
}

#[tokio::test]
async fn wakes_when_the_list_changes() {
    let api = Api::new().await;
    app_alarm(&api, "first", in_minutes(-1)).await;
    let fired = Fired::default();
    let task = tokio::spawn(recording_scheduler(&api, &fired).run());

    // Once the first has rung nothing is due, so the loop sleeps the full
    // MAX_WAIT unless the new alarm wakes it.
    until_rung(&fired, 1).await;
    app_alarm(&api, "second", in_minutes(-1)).await;

    until_rung(&fired, 2).await;
    assert_eq!(*fired.lock().unwrap(), ["first", "second"]);
    task.abort();
}

#[tokio::test]
async fn wakes_for_an_alarm_another_process_writes() {
    let api = Api::new().await;
    app_alarm(&api, "first", in_minutes(-1)).await;
    let fired = Fired::default();
    let task = tokio::spawn(recording_scheduler(&api, &fired).run());
    until_rung(&fired, 1).await;

    // The way the sidecar's chat tools write: straight to the table, with
    // nothing in this process told.
    sqlx::query("INSERT INTO alarms (label, fire_at) VALUES ('from chat', now())")
        .execute(api.db())
        .await
        .unwrap();

    // until_rung gives up after 5 s, well within MAX_WAIT.
    until_rung(&fired, 2).await;
    assert_eq!(fired.lock().unwrap()[1], "from chat");
    task.abort();
}

#[tokio::test]
async fn waits_the_longest_without_a_database() {
    let api = Api::without_db().await;
    assert_eq!(AlarmScheduler::for_state(&api.state).tick().await, MAX_WAIT);
}

#[tokio::test]
async fn leaves_an_alarm_whose_join_link_isnt_a_web_link_fired_without_retrying() {
    let api = Api::new().await;
    let alarm = create_alarm(
        api.db(),
        NewAlarm {
            label: "bad link".into(),
            fire_at: in_minutes(-1),
            sound: None,
            meet_link: Some("file:///etc/passwd".into()),
            source: AlarmSource::Chat,
        },
    )
    .await
    .unwrap();
    let fired = Fired::default();
    let scheduler = recording_scheduler(&api, &fired);

    let wait = scheduler.tick().await;

    assert!(fired.lock().unwrap().is_empty());
    let current = get_alarm(api.db(), alarm.id).await.unwrap().unwrap();
    assert_eq!(current.status, AlarmStatus::Fired);
    assert_eq!(wait, MAX_WAIT);
}

#[tokio::test]
async fn rings_a_snoozed_alarm_again() {
    let api = Api::new().await;
    let alarm = app_alarm(&api, "nap", in_minutes(-1)).await;
    let fired = Fired::default();
    let scheduler = recording_scheduler(&api, &fired);
    scheduler.tick().await;

    changed(snooze_alarm(api.db(), &api.state.events, alarm.id, 1).await);
    // Skip the minute.
    sqlx::query("UPDATE alarms SET fire_at = now() - interval '1 second' WHERE id = $1")
        .bind(alarm.id)
        .execute(api.db())
        .await
        .unwrap();
    scheduler.tick().await;

    assert_eq!(*fired.lock().unwrap(), ["nap", "nap"]);
    let current = get_alarm(api.db(), alarm.id).await.unwrap().unwrap();
    assert_eq!(current.status, AlarmStatus::Fired);
}

// Ringing on the clients, through the event log.

async fn event_kinds(api: &Api) -> Vec<(String, Value)> {
    api.state
        .events
        .since(0)
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind.starts_with("alarm."))
        .map(|e| (e.kind, e.data))
        .collect()
}

#[tokio::test]
async fn asks_the_clients_to_ring_a_due_alarm_then_to_stop_once_the_user_deals_with_it() {
    let api = Api::new().await;
    let alarm = create_alarm(
        api.db(),
        NewAlarm {
            label: "Standup".into(),
            fire_at: in_minutes(-1),
            sound: None,
            meet_link: Some("https://meet.google.com/abc".into()),
            source: AlarmSource::App,
        },
    )
    .await
    .unwrap();

    AlarmScheduler::for_state(&api.state).tick().await;
    changed(acknowledge_alarm(api.db(), &api.state.events, alarm.id).await);

    let events = event_kinds(&api).await;
    assert_eq!(
        events.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        ["alarm.fire", "alarm.release"]
    );
    let rung = &events[0].1;
    assert_eq!(rung["id"], alarm.id.to_string());
    assert_eq!(rung["label"], "Standup");
    assert_eq!(rung["meetLink"], "https://meet.google.com/abc");
    assert_eq!(rung["status"], "fired");
    assert_eq!(rung["fireAtMs"], alarm.fire_at.0.timestamp_millis());
    assert_eq!(events[1].1, json!({ "id": alarm.id.to_string() }));
}

#[tokio::test]
async fn doesnt_ask_the_clients_about_a_change_that_didnt_happen() {
    let api = Api::new().await;
    let alarm = app_alarm(&api, "a", in_minutes(5)).await;

    let _ = snooze_alarm(api.db(), &api.state.events, alarm.id, 5).await;

    assert!(event_kinds(&api).await.is_empty());
}

// The routes.

async fn post(api: &Api, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    api.call("POST", &format!("/api/alarms{path}"), body).await
}

async fn create_route(api: &Api, body: Value) -> Value {
    let (status, alarm) = post(api, "", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{alarm}");
    alarm
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Marks every alarm due as fired, as the scheduler would.
async fn ring_due(api: &Api) {
    claim_due_alarms(api.db(), Timestamp::now()).await.unwrap();
}

#[tokio::test]
async fn creates_an_alarm_from_the_app_ringing_with_sound_by_default() {
    let api = Api::new().await;
    let fire_at_ms = now_ms() + 60_000;
    let alarm = create_route(&api, json!({ "label": "  Tea  ", "fireAtMs": fire_at_ms })).await;

    assert_eq!(alarm["label"], "Tea");
    assert_eq!(alarm["fireAtMs"], fire_at_ms);
    assert_eq!(alarm["sound"], true);
    assert_eq!(alarm["meetLink"], Value::Null);
    assert_eq!(alarm["status"], "scheduled");
    assert_eq!(alarm["source"], "app");
    assert_eq!(alarm["id"].as_str().unwrap().len(), 36);
}

#[tokio::test]
async fn keeps_a_meeting_link_and_a_silent_alarm() {
    let api = Api::new().await;
    let alarm = create_route(
        &api,
        json!({
            "label": "Standup",
            "fireAtMs": now_ms() + 60_000,
            "sound": false,
            "meetLink": "https://meet.google.com/abc",
        }),
    )
    .await;
    assert_eq!(alarm["sound"], false);
    assert_eq!(alarm["meetLink"], "https://meet.google.com/abc");
}

#[tokio::test]
async fn lists_alarms_in_the_order_they_were_made() {
    let api = Api::new().await;
    create_route(
        &api,
        json!({ "label": "first", "fireAtMs": now_ms() + 120_000 }),
    )
    .await;
    create_route(
        &api,
        json!({ "label": "second", "fireAtMs": now_ms() + 60_000 }),
    )
    .await;

    let (status, list) = api.get("/api/alarms").await;
    assert_eq!(status, StatusCode::OK);
    let labels: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["label"].clone())
        .collect();
    assert_eq!(labels, [json!("first"), json!("second")]);
}

#[tokio::test]
async fn refuses_an_alarm_it_cant_ring() {
    let api = Api::new().await;
    let at = now_ms() + 60_000;
    let long_link = format!("https://x.example/{}", "a".repeat(2000));
    for body in [
        json!({ "label": "", "fireAtMs": at }),
        json!({ "label": "   ", "fireAtMs": at }),
        json!({ "label": "x".repeat(301), "fireAtMs": at }),
        json!({ "label": "a", "fireAtMs": 0 }),
        json!({ "label": "a", "fireAtMs": 1.5 }),
        json!({ "label": "a" }),
        json!({ "label": "a", "fireAtMs": at, "sound": "yes" }),
        json!({ "label": "a", "fireAtMs": at, "meetLink": "javascript:alert(1)" }),
        json!({ "label": "a", "fireAtMs": at, "meetLink": "not a url" }),
        json!({ "label": "a", "fireAtMs": at, "meetLink": long_link }),
    ] {
        let (status, error) = post(&api, "", Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(error["error"].is_string(), "{body}");
    }
    assert_eq!(post(&api, "", None).await.0, StatusCode::BAD_REQUEST);
    assert!(list_alarms(api.db()).await.unwrap().is_empty());
}

#[tokio::test]
async fn takes_a_whole_number_written_with_a_fraction() {
    let api = Api::new().await;
    let at = (now_ms() + 60_000) as f64;
    let alarm = create_route(&api, json!({ "label": "a", "fireAtMs": at })).await;
    assert_eq!(alarm["fireAtMs"], at as i64);
}

#[tokio::test]
async fn acknowledges_a_ringing_alarm_once() {
    let api = Api::new().await;
    let alarm = create_route(&api, json!({ "label": "a", "fireAtMs": now_ms() - 1000 })).await;
    ring_due(&api).await;
    let path = format!("/{}/acknowledge", alarm["id"].as_str().unwrap());

    let (status, acked) = post(&api, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(acked["status"], "acknowledged");

    let (status, error) = post(&api, &path, None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        error,
        json!({ "error": "the alarm is already acknowledged" })
    );
}

#[tokio::test]
async fn wont_acknowledge_or_snooze_an_alarm_that_hasnt_rung() {
    let api = Api::new().await;
    let alarm = create_route(&api, json!({ "label": "a", "fireAtMs": now_ms() + 60_000 })).await;
    let id = alarm["id"].as_str().unwrap();

    let (status, error) = post(&api, &format!("/{id}/acknowledge"), None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error, json!({ "error": "the alarm is already scheduled" }));
    let snooze = post(
        &api,
        &format!("/{id}/snooze"),
        Some(json!({ "minutes": 5 })),
    )
    .await;
    assert_eq!(snooze.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn cancels_a_scheduled_alarm_and_not_twice() {
    let api = Api::new().await;
    let alarm = create_route(&api, json!({ "label": "a", "fireAtMs": now_ms() + 60_000 })).await;
    let path = format!("/{}/cancel", alarm["id"].as_str().unwrap());

    let (status, cancelled) = post(&api, &path, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(post(&api, &path, None).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn snoozes_a_ringing_alarm_back_onto_the_schedule() {
    let api = Api::new().await;
    let alarm = create_route(&api, json!({ "label": "a", "fireAtMs": now_ms() - 1000 })).await;
    ring_due(&api).await;

    let before = now_ms();
    let path = format!("/{}/snooze", alarm["id"].as_str().unwrap());
    let (status, snoozed) = post(&api, &path, Some(json!({ "minutes": 10 }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(snoozed["status"], "scheduled");
    let at = snoozed["fireAtMs"].as_i64().unwrap();
    assert!(at >= before + 10 * 60_000);
    assert!(at < before + 11 * 60_000);
}

#[tokio::test]
async fn checks_the_snooze_length_before_the_alarm() {
    let api = Api::new().await;
    for minutes in [json!(0), json!(1441), json!(1.5), json!("5")] {
        let (status, _) = post(
            &api,
            &format!("/{MISSING}/snooze"),
            Some(json!({ "minutes": minutes })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{minutes}");
    }
    let (status, _) = post(&api, "/not-a-uuid/snooze", Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn answers_404_for_an_alarm_that_doesnt_exist() {
    let api = Api::new().await;
    for path in [
        format!("/{MISSING}/acknowledge"),
        format!("/{MISSING}/cancel"),
        "/not-a-uuid/acknowledge".into(),
        "/not-a-uuid/cancel".into(),
    ] {
        let (status, error) = post(&api, &path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(error, json!({ "error": "no alarm with that id" }));
    }
    let snooze = Some(json!({ "minutes": 5 }));
    assert_eq!(
        post(&api, "/not-a-uuid/snooze", snooze.clone()).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        post(&api, &format!("/{MISSING}/snooze"), snooze).await.0,
        StatusCode::NOT_FOUND
    );
}

/// Opens the alarm stream and returns its body.
async fn open_stream(api: &Api) -> Body {
    let request = Request::get("/api/sidecar/api/alarms/stream")
        .header("host", "localhost")
        .header("authorization", format!("Bearer {}", api.token))
        .body(Body::empty())
        .unwrap();
    let response = yarvis_server::app(api.state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let kind = response.headers()["content-type"].to_str().unwrap();
    assert!(kind.contains("text/event-stream"), "{kind}");
    response.into_body()
}

/// The stream's first event.
async fn first_event(mut body: Body) -> String {
    let mut text = String::new();
    let read = async {
        while !text.contains("\n\n") {
            let Some(frame) = body.frame().await else {
                break;
            };
            if let Ok(data) = frame.unwrap().into_data() {
                text.push_str(&String::from_utf8_lossy(&data));
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), read)
        .await
        .expect("no event on the stream");
    text
}

#[tokio::test]
async fn streams_a_change_when_the_scheduler_rings_an_alarm() {
    let api = Api::new().await;
    app_alarm(&api, "due", in_minutes(-1)).await;
    let body = open_stream(&api).await;

    recording_scheduler(&api, &Fired::default()).tick().await;

    let text = first_event(body).await;
    assert!(text.contains(r#"data: {"type":"changed"}"#), "{text}");
}

#[tokio::test]
async fn streams_a_change_when_an_alarm_is_made_once() {
    let api = Api::new().await;
    let mut body = open_stream(&api).await;

    create_route(&api, json!({ "label": "a", "fireAtMs": now_ms() + 60_000 })).await;

    assert_eq!(changes_streamed(&mut body).await, 1);
}

/// How many `changed` frames the stream sends in the next second.
async fn changes_streamed(body: &mut Body) -> usize {
    let mut text = String::new();
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        while let Some(frame) = body.frame().await {
            if let Ok(data) = frame.unwrap().into_data() {
                text.push_str(&String::from_utf8_lossy(&data));
            }
        }
    })
    .await;
    text.matches(r#"data: {"type":"changed"}"#).count()
}

async fn notify(api: &Api, payload: &str) {
    sqlx::query("SELECT pg_notify($1, $2)")
        .bind(CHANNEL)
        .bind(payload)
        .execute(api.db())
        .await
        .unwrap();
}

#[tokio::test]
async fn ignores_a_change_to_another_schemas_alarms() {
    let api = Api::new().await;
    let mut body = open_stream(&api).await;

    notify(&api, "some_other_schema").await;
    assert_eq!(changes_streamed(&mut body).await, 0);

    notify(&api, api.state.db.schema()).await;
    assert_eq!(changes_streamed(&mut body).await, 1);
}

#[tokio::test]
async fn streams_a_burst_of_changes_as_one() {
    let api = Api::new().await;
    let mut seen = api.state.db_notify.subscribe(CHANNEL);
    // Subscribed, but nothing runs the stream until the body is read.
    let mut body = open_stream(&api).await;

    let schema = api.state.db.schema().to_string();
    for _ in 0..3 {
        notify(&api, &schema).await;
    }
    // Once a second subscriber has all three, the stream's queue does too.
    for _ in 0..3 {
        assert_eq!(seen.recv().await.unwrap(), DbNotice::Changed);
    }

    assert_eq!(changes_streamed(&mut body).await, 1);
}

#[tokio::test]
async fn answers_503_without_a_database() {
    let api = Api::without_db().await;
    let (status, _) = api.get("/api/alarms").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

// Scopes.

/// The status alone: a stream's body never ends.
async fn status_as(api: &Api, token: Option<&str>, method: &str, path: &str) -> StatusCode {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/api/sidecar{path}"))
        .header("host", "localhost")
        .header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    yarvis_server::app(api.state.clone())
        .oneshot(request.body(Body::from("{}")).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn a_read_only_device_can_watch_alarms_but_not_change_them() {
    use yarvis_server::auth::Scope;
    let api = Api::new().await;
    let alarm = app_alarm(&api, "a", in_minutes(-1)).await;
    ring_due(&api).await;
    let reader = api.token_with(&[Scope::Read]).await;
    let reader = Some(reader.as_str());

    assert_eq!(
        status_as(&api, reader, "GET", "/api/alarms").await,
        StatusCode::OK
    );
    assert_eq!(
        status_as(&api, reader, "GET", "/api/alarms/stream").await,
        StatusCode::OK
    );
    for path in [
        "/api/alarms".to_string(),
        format!("/api/alarms/{}/acknowledge", alarm.id),
        format!("/api/alarms/{}/cancel", alarm.id),
        format!("/api/alarms/{}/snooze", alarm.id),
    ] {
        assert_eq!(
            status_as(&api, reader, "POST", &path).await,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    let current = get_alarm(api.db(), alarm.id).await.unwrap().unwrap();
    assert_eq!(current.status, AlarmStatus::Fired);
}

#[tokio::test]
async fn the_stream_needs_a_device() {
    let api = Api::new().await;
    assert_eq!(
        status_as(&api, None, "GET", "/api/alarms/stream").await,
        StatusCode::UNAUTHORIZED
    );
}
