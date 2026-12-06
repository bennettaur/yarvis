//! Tests for watches. The `report_watch` cases drive the pass tool, which is
//! heads-down's (`tests/app/heads_down.rs`); here they check
//! `record_watch_check`, which that tool calls, with the same assertions.

use chrono::Duration;
use serde_json::json;
use yarvis_db::Timestamp;
use yarvis_server::features::attention::nav_target::AttentionNavTarget;
use yarvis_server::features::attention::service::{
    AttentionCategory, AttentionItem, AttentionStatus, ListAttention, list_attention,
};
use yarvis_server::features::work_streams::service::*;
use yarvis_server::features::work_streams::tools::WATCH_REPORTED_ONLY;
use yarvis_server::features::work_streams::types::*;
use yarvis_server::features::work_streams::watches::*;

use super::*;

const HOUR: i64 = 60;

fn minutes_ago(now: Timestamp, minutes: i64) -> Timestamp {
    Timestamp(now.0 - Duration::minutes(minutes))
}

async fn watch_at(
    api: &Api,
    title: &str,
    category: Option<AttentionCategory>,
    now: Timestamp,
) -> WorkStream {
    let fields = watch_fields(
        &WatchRequest {
            condition: format!("{title} happened"),
            every: Some("1h".into()),
            expires_in: Some("2d".into()),
        },
        now,
    )
    .unwrap();
    create_stream(
        api.db(),
        CreateStreamInput {
            watch: Some(fields),
            category,
            ..CreateStreamInput::new(title)
        },
    )
    .await
    .unwrap()
}

async fn watch(api: &Api, title: &str) -> WorkStream {
    watch_at(api, title, None, Timestamp::now()).await
}

async fn set(api: &Api, id: Uuid, patch: UpdateStreamInput) {
    update_stream(api.db(), id, patch, UpdateOptions::default())
        .await
        .unwrap();
}

async fn reread(api: &Api, id: Uuid) -> WorkStream {
    get_stream(api.db(), id).await.unwrap().unwrap().stream
}

async fn pending(api: &Api) -> Vec<AttentionItem> {
    list_attention(
        api.db(),
        &ListAttention {
            status: Some(AttentionStatus::Pending),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

fn request(condition: &str, every: Option<&str>, expires_in: Option<&str>) -> WatchRequest {
    WatchRequest {
        condition: condition.into(),
        every: every.map(Into::into),
        expires_in: expires_in.map(Into::into),
    }
}

// watchFields

#[test]
fn defaults_to_hourly_checks_for_a_week() {
    let now = Timestamp::parse("2026-11-23T10:00:00Z").unwrap();
    assert_eq!(
        watch_fields(&request("  CI is green ", None, None), now),
        Ok(WatchFields {
            condition: "CI is green".into(),
            every_minutes: 60,
            expires_at: Timestamp::parse("2026-11-30T10:00:00Z").unwrap(),
        })
    );
}

#[test]
fn refuses_cadences_and_lifetimes_out_of_range() {
    let now = Timestamp::now();
    assert!(watch_fields(&request("x", Some("5m"), None), now).is_err());
    assert!(watch_fields(&request("x", Some("8d"), None), now).is_err());
    assert!(watch_fields(&request("x", None, Some("31d")), now).is_err());
    assert!(watch_fields(&request("x", Some("1d"), Some("2h")), now).is_err());
    assert!(watch_fields(&request(" ", None, None), now).is_err());
}

// creating a watch from chat

#[tokio::test]
async fn makes_a_watch_stream_that_waits_on_others_and_shows_its_condition() {
    let api = Api::new().await;
    let tools = family(&api, false);
    let created = call(
        &tools,
        "create_work_stream",
        json!({
            "title": "Alex's billing PRs",
            "category": "review",
            "watch": { "condition": "alex merged acme/billing#41 and #42", "every": "30m", "expiresIn": "3d" },
        }),
    )
    .await;
    assert_eq!(created["kind"], "watch");
    assert_eq!(created["status"], "waiting-on-others");
    let expires = Timestamp::parse(created["expiresAt"].as_str().unwrap()).unwrap();
    assert!(expires.0 > chrono::Utc::now() + Duration::hours(71));

    let listed = call(&tools, "list_work_streams", json!({})).await;
    let w = &listed["streams"][0]["watch"];
    assert_eq!(w["everyMinutes"], 30);
    assert!(
        w["condition"]
            .as_str()
            .unwrap()
            .contains("alex merged acme/billing#41")
    );
}

#[tokio::test]
async fn refuses_a_bad_duration() {
    let api = Api::new().await;
    let result = call(
        &family(&api, false),
        "create_work_stream",
        json!({ "title": "x", "watch": { "condition": "y", "every": "1m" } }),
    )
    .await;
    assert!(result["error"].is_string());
}

#[tokio::test]
async fn is_the_users_alone_a_pass_cant_set_one_up_list_one_as_work_or_change_one() {
    let api = Api::new().await;
    let pass = family(&api, true);
    assert_eq!(
        call(
            &pass,
            "create_work_stream",
            json!({ "title": "x", "watch": { "condition": "y" } })
        )
        .await,
        json!({ "error": "only the user sets up a watch" })
    );

    let w = watch(&api, "deploy").await;
    let work = create_stream(api.db(), CreateStreamInput::new("ship billing"))
        .await
        .unwrap();
    let listed = call(&pass, "list_work_streams", json!({})).await;
    let ids: Vec<&str> = listed["streams"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec![work.id.to_string()]);
    assert_eq!(
        call(
            &pass,
            "update_work_stream",
            json!({ "id": w.id, "status": "done" })
        )
        .await,
        json!({ "error": WATCH_REPORTED_ONLY })
    );
}

// dueWatches

#[tokio::test]
async fn gives_the_never_checked_first_then_the_longest_waiting_and_skips_the_rest() {
    let api = Api::new().await;
    let now = Timestamp::now();
    let checked_earlier = watch(&api, "checked earlier").await;
    set(
        &api,
        checked_earlier.id,
        UpdateStreamInput {
            wake_at: Some(Some(minutes_ago(now, HOUR))),
            ..Default::default()
        },
    )
    .await;
    let fresh = watch(&api, "fresh").await;
    let snoozed = watch(&api, "snoozed").await;
    set(
        &api,
        snoozed.id,
        UpdateStreamInput {
            wake_at: Some(Some(minutes_ago(now, -HOUR))),
            ..Default::default()
        },
    )
    .await;
    let paused = watch(&api, "paused").await;
    set(
        &api,
        paused.id,
        UpdateStreamInput {
            paused: Some(true),
            ..Default::default()
        },
    )
    .await;
    let closed = watch(&api, "closed").await;
    set(
        &api,
        closed.id,
        UpdateStreamInput {
            status: Some(WorkStreamStatus::Dropped),
            ..Default::default()
        },
    )
    .await;
    create_stream(api.db(), CreateStreamInput::new("plain work"))
        .await
        .unwrap();

    let titles: Vec<String> = due_watches(api.db(), now, MAX_WATCHES_PER_PASS)
        .await
        .unwrap()
        .into_iter()
        .map(|w| w.title)
        .collect();
    assert_eq!(titles, vec![fresh.title, checked_earlier.title]);
    assert_eq!(due_watches(api.db(), now, 1).await.unwrap().len(), 1);
}

// report_watch, through record_watch_check

fn check(met: bool, finding: &str) -> WatchCheck {
    WatchCheck {
        met,
        finding: finding.into(),
        nav_target: None,
    }
}

#[tokio::test]
async fn not_met_keeps_it_open_records_the_finding_and_moves_the_next_check_on() {
    let api = Api::new().await;
    let w = watch(&api, "deploy").await;
    let before = Timestamp::now();
    record_watch_check(
        api.db(),
        &w,
        check(false, "still rolling out"),
        Timestamp::now(),
    )
    .await
    .unwrap()
    .unwrap();
    let after = reread(&api, w.id).await;
    assert_eq!(after.status, WorkStreamStatus::WaitingOnOthers);
    assert_eq!(after.waiting_on.as_deref(), Some("still rolling out"));
    assert!(after.wake_at.unwrap().0 >= before.0 + Duration::hours(1));
    assert!(pending(&api).await.is_empty());
}

#[tokio::test]
async fn leaves_a_watch_paused_dropped_or_expired_since_the_pass_read_it_alone_and_tells_nobody() {
    let api = Api::new().await;
    let paused = watch(&api, "paused").await;
    let dropped = watch(&api, "dropped").await;
    set(
        &api,
        paused.id,
        UpdateStreamInput {
            paused: Some(true),
            ..Default::default()
        },
    )
    .await;
    set(
        &api,
        dropped.id,
        UpdateStreamInput {
            status: Some(WorkStreamStatus::Dropped),
            ..Default::default()
        },
    )
    .await;

    for w in [&paused, &dropped] {
        for met in [true, false] {
            let result = record_watch_check(api.db(), w, check(met, "seen"), Timestamp::now())
                .await
                .unwrap();
            assert!(result.is_none());
        }
    }
    let after = reread(&api, paused.id).await;
    assert_eq!(after.status, WorkStreamStatus::WaitingOnOthers);
    assert_eq!(after.waiting_on, None);
    assert_eq!(
        reread(&api, dropped.id).await.status,
        WorkStreamStatus::Dropped
    );

    let expired = watch_at(
        &api,
        "expired",
        None,
        minutes_ago(Timestamp::now(), 3 * 24 * HOUR),
    )
    .await;
    assert!(
        record_watch_check(api.db(), &expired, check(true, "late"), Timestamp::now())
            .await
            .unwrap()
            .is_none()
    );
    assert!(pending(&api).await.is_empty());
}

#[tokio::test]
async fn met_tells_the_user_under_app_text_then_closes_it() {
    let api = Api::new().await;
    let w = watch_at(
        &api,
        "Alex's PRs",
        Some(AttentionCategory::Review),
        Timestamp::now(),
    )
    .await;
    let nav = AttentionNavTarget::Pr {
        owner: "acme".into(),
        repo: "billing".into(),
        number: 41,
    };
    record_watch_check(
        api.db(),
        &w,
        WatchCheck {
            met: true,
            finding: "Both merged at 14:02".into(),
            nav_target: Some(nav),
        },
        Timestamp::now(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(reread(&api, w.id).await.status, WorkStreamStatus::Done);
    let items = pending(&api).await;
    let item = serde_json::to_value(&items[0]).unwrap();
    assert_eq!(item["kind"], "message");
    assert_eq!(item["category"], "review");
    assert_eq!(item["title"], WATCH_MET_TITLE);
    assert_eq!(item["body"], "Alex's PRs\nBoth merged at 14:02");
    assert_eq!(
        item["navTarget"],
        json!({ "type": "pr", "owner": "acme", "repo": "billing", "number": 41 })
    );

    assert!(
        record_watch_check(api.db(), &w, check(true, "again"), Timestamp::now())
            .await
            .unwrap()
            .is_none()
    );
}

// markWatchesOffered

#[tokio::test]
async fn pushes_an_offered_watchs_next_check_back_by_its_cadence() {
    let api = Api::new().await;
    let now = Timestamp::now();
    let w = watch(&api, "deploy").await;
    mark_watches_offered(api.db(), &[w.id], now).await.unwrap();
    let wake = reread(&api, w.id).await.wake_at.unwrap();
    assert_eq!(
        wake.0.timestamp_micros(),
        (now.0 + Duration::hours(1)).timestamp_micros()
    );
    assert!(
        due_watches(api.db(), now, MAX_WATCHES_PER_PASS)
            .await
            .unwrap()
            .is_empty()
    );
}

// expireWatches

#[tokio::test]
async fn closes_a_watch_past_its_expiry_once_paused_or_not_and_says_so() {
    let api = Api::new().await;
    let created = minutes_ago(Timestamp::now(), 3 * 24 * HOUR);
    let old = watch_at(&api, "old deploy", None, created).await;
    let old_paused = watch_at(&api, "old paused", None, created).await;
    set(
        &api,
        old_paused.id,
        UpdateStreamInput {
            paused: Some(true),
            ..Default::default()
        },
    )
    .await;
    let live = watch(&api, "live deploy").await;
    set(
        &api,
        live.id,
        UpdateStreamInput {
            paused: Some(true),
            ..Default::default()
        },
    )
    .await;
    assert!(
        due_watches(api.db(), Timestamp::now(), MAX_WATCHES_PER_PASS)
            .await
            .unwrap()
            .is_empty()
    );

    let mut expired: Vec<Uuid> = expire_watches(api.db(), Timestamp::now())
        .await
        .unwrap()
        .iter()
        .map(|w| w.id)
        .collect();
    expired.sort();
    let mut want = vec![old.id, old_paused.id];
    want.sort();
    assert_eq!(expired, want);
    assert_eq!(reread(&api, old.id).await.status, WorkStreamStatus::Dropped);
    assert!(
        expire_watches(api.db(), Timestamp::now())
            .await
            .unwrap()
            .is_empty()
    );

    let all = pending(&api).await;
    assert_eq!(all.len(), 2);
    let item = all
        .iter()
        .find(|i| {
            i.body
                .as_deref()
                .is_some_and(|b| b.starts_with("old deploy"))
        })
        .unwrap();
    let value = serde_json::to_value(item).unwrap();
    assert_eq!(value["kind"], "message");
    assert_eq!(value["category"], "general");
    assert_eq!(value["title"], WATCH_EXPIRED_TITLE);
    assert_eq!(value["navTarget"], json!({ "type": "heads-down" }));
    assert!(
        item.body
            .as_deref()
            .unwrap()
            .contains("old deploy happened")
    );
}
