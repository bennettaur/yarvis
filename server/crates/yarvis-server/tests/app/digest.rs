//! Tests for the digest: dangling work, dismissals, stalled-work reminders and
//! the weekly summary material. No GitHub token: the local sources still
//! answer, which is the point.

use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_forge::types::pr::PrRef;
use yarvis_server::features::attention::nav_target::pr_nav_target;
use yarvis_server::features::attention::service::AttentionCategory;
use yarvis_server::features::chat::tool_family::ToolDeps;
use yarvis_server::features::digest::dismissals::{
    clear_dismissal, dismissed_keys, record_dismissal,
};
use yarvis_server::features::digest::service::{
    DanglingItem, DanglingKind, DanglingWork, FindDanglingOptions, find_dangling_work,
    find_waiting_work, review_cadence, suggest_next_work,
};
use yarvis_server::features::digest::stalled::{
    StalledResult, StalledWorkConfig, run_stalled_work_reminders,
};
use yarvis_server::features::digest::summary::{
    SummaryWindow, week_window, weekly_summary_material,
};
use yarvis_server::features::digest::tools::tools;
use yarvis_server::features::events::{EventType, NewEvent, record_event};
use yarvis_server::features::tasks::{NewTask, TaskScope, complete_task, create_task};
use yarvis_server::features::todos::{NewTodo, create_todo};

use crate::common::features::Api;

async fn task(api: &Api, title: &str, due: &str) -> Uuid {
    create_task(
        api.db(),
        NewTask {
            target_date: Some(due.parse::<NaiveDate>().unwrap()),
            ..NewTask::new(title, TaskScope::Daily)
        },
    )
    .await
    .unwrap()
    .id
}

async fn todo(api: &Api, title: &str) -> Uuid {
    let new = NewTodo {
        title: title.into(),
        ..NewTodo::default()
    };
    create_todo(api.db(), new).await.unwrap().id
}

async fn workspace(api: &Api, name: &str, slug: &str) {
    sqlx::query(
        "INSERT INTO workspaces (name, slug, root_path, status) VALUES ($1, $2, '/tmp/ws', 'active')",
    )
    .bind(name)
    .bind(slug)
    .execute(api.db())
    .await
    .unwrap();
}

async fn dangling(api: &Api) -> DanglingWork {
    find_dangling_work(&api.state, &FindDanglingOptions::default())
        .await
        .unwrap()
}

#[tokio::test]
async fn reports_overdue_tasks_open_todos_and_active_workspaces_and_says_github_is_unavailable() {
    let api = Api::new().await;
    task(&api, "slipped task", "2026-01-01").await;
    task(&api, "future task", "2099-01-01").await;
    let finished = task(&api, "finished task", "2026-01-01").await;
    complete_task(api.db(), finished).await.unwrap();
    todo(&api, "my own follow-up").await;
    workspace(&api, "live workspace", "live-workspace").await;

    let work = dangling(&api).await;
    let titles: Vec<&str> = work.items.iter().map(|i| i.title.as_str()).collect();
    assert!(titles.contains(&"slipped task"));
    assert!(titles.contains(&"my own follow-up"));
    assert!(titles.contains(&"live workspace"));
    // Today's or tomorrow's work is the plan, not something left hanging.
    assert!(!titles.contains(&"future task"));
    assert!(!titles.contains(&"finished task"));
    assert!(work.unavailable[0].contains("github"));
}

#[tokio::test]
async fn leaves_out_anything_the_user_has_dismissed_until_the_dismissal_is_cleared() {
    let api = Api::new().await;
    let key = format!("todo:{}", todo(&api, "not doing this").await);
    record_dismissal(api.db(), &key, Some("not this week"), None)
        .await
        .unwrap();

    assert!(dangling(&api).await.items.is_empty());
    let all = FindDanglingOptions {
        include_dismissed: true,
        ..FindDanglingOptions::default()
    };
    let found = find_dangling_work(&api.state, &all).await.unwrap();
    assert_eq!(found.items.len(), 1);

    clear_dismissal(api.db(), &key).await.unwrap();
    assert_eq!(dangling(&api).await.items.len(), 1);
}

#[tokio::test]
async fn treats_an_expired_dismissal_as_lifted() {
    let api = Api::new().await;
    let key = format!("todo:{}", todo(&api, "back on the table").await);
    let a_minute_ago = yarvis_db::Timestamp(Utc::now() - Duration::minutes(1));
    record_dismissal(api.db(), &key, None, Some(a_minute_ago))
        .await
        .unwrap();
    assert!(dismissed_keys(api.db()).await.unwrap().is_empty());
    assert_eq!(dangling(&api).await.items.len(), 1);
}

#[tokio::test]
async fn records_a_dismissal_once_per_item_keeping_the_latest_reason() {
    let api = Api::new().await;
    for reason in ["first", "second"] {
        record_dismissal(api.db(), "gh:me/app/1", Some(reason), None)
            .await
            .unwrap();
    }
    let reasons: Vec<String> = sqlx::query_scalar("SELECT reason FROM suggestion_dismissals")
        .fetch_all(api.db())
        .await
        .unwrap();
    assert_eq!(reasons, ["second"]);
}

async fn prepared_review(
    api: &Api,
    last_opened_at: Option<DateTime<Utc>>,
    raised_at: DateTime<Utc>,
) -> (Uuid, Uuid) {
    let workspace: Uuid = sqlx::query_scalar(
        "INSERT INTO review_workspaces (name, opened_by, last_opened_at)
         VALUES ('r#7', 'review-prep', $1) RETURNING id",
    )
    .bind(last_opened_at)
    .fetch_one(api.db())
    .await
    .unwrap();
    let pr_ref = json!({ "provider": "github", "owner": "o", "repo": "r", "number": 7 });
    let pr: Uuid = sqlx::query_scalar(
        "INSERT INTO review_workspace_prs
           (workspace_id, ref_key, ref, title, color_index, position, worktree_path)
         VALUES ($1, 'gh:o/r/7', $2, 'Add caching', 0, 0, '/tmp/x') RETURNING id",
    )
    .bind(workspace)
    .bind(&pr_ref)
    .fetch_one(api.db())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO review_preps
           (ref_key, ref, workspace_id, pr_id, state, attention_key, raised_at)
         VALUES ('gh:o/r/7', $1, $2, $3, 'ready', 'review-prep:gh:o/r/7', $4)",
    )
    .bind(&pr_ref)
    .bind(workspace)
    .bind(pr)
    .bind(raised_at)
    .execute(api.db())
    .await
    .unwrap();
    (workspace, pr)
}

fn at(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

#[tokio::test]
async fn lists_a_prepared_review_the_user_hasnt_opened_waiting_since_it_reached_them() {
    let api = Api::new().await;
    let raised_at = at("2026-11-20T10:00:00Z");
    let (workspace, pr) = prepared_review(&api, None, raised_at).await;
    let items = dangling(&api).await.items;
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item.key, "gh:o/r/7");
    assert_eq!(item.kind, DanglingKind::ReviewReady);
    assert_eq!(item.title, "r#7 Add caching");
    assert_eq!(item.category, Some(AttentionCategory::Review));
    assert_eq!(item.waiting_since, Some(raised_at));
    assert_eq!(
        item.nav_target.as_ref().unwrap().to_value(),
        json!({
            "type": "review-workspace", "workspaceId": workspace, "prId": pr,
            "tab": "verification"
        })
    );
}

#[tokio::test]
async fn reminders_hear_of_what_can_stall_and_that_github_couldnt_be_read() {
    let api = Api::new().await;
    prepared_review(&api, None, at("2026-11-20T10:00:00Z")).await;
    sqlx::query("INSERT INTO heads_down_questions (kind, question) VALUES ('question', 'Merge?')")
        .execute(api.db())
        .await
        .unwrap();
    task(&api, "Overdue", "2020-01-01").await;
    workspace(&api, "Live", "live").await;
    let work = find_waiting_work(&api.state).await.unwrap();
    let kinds: Vec<_> = work.items.iter().map(|i| i.kind).collect();
    assert_eq!(kinds, [DanglingKind::ReviewReady, DanglingKind::Question]);
    assert!(work.items.iter().all(|i| i.waiting_since.is_some()));
    assert_eq!(work.unavailable, ["github (no token configured)"]);
}

#[tokio::test]
async fn drops_a_prepared_review_once_the_user_has_opened_its_workspace() {
    let api = Api::new().await;
    prepared_review(
        &api,
        Some(at("2026-11-21T10:00:00Z")),
        at("2026-11-20T10:00:00Z"),
    )
    .await;
    assert!(dangling(&api).await.items.is_empty());
}

#[tokio::test]
async fn lists_an_unanswered_heads_down_question_under_its_streams_category() {
    let api = Api::new().await;
    let (id, created_at): (Uuid, DateTime<Utc>) = sqlx::query_as(
        "INSERT INTO heads_down_questions (kind, question) VALUES ('question', $1)
         RETURNING id, created_at",
    )
    .bind("Merge  it\nnow?")
    .fetch_one(api.db())
    .await
    .unwrap();
    let items = dangling(&api).await.items;
    assert_eq!(items.len(), 1);
    let item = &items[0];
    assert_eq!(item.key, format!("question:{id}"));
    assert_eq!(item.kind, DanglingKind::Question);
    assert_eq!(item.title, "Merge it now?");
    assert_eq!(item.category, Some(AttentionCategory::General));
    assert_eq!(item.waiting_since, Some(created_at));
    assert_eq!(
        item.nav_target.as_ref().unwrap().to_value(),
        json!({ "type": "heads-down" })
    );
}

#[tokio::test]
async fn calls_a_week_with_no_review_activity_low() {
    let api = Api::new().await;
    let cadence = review_cadence(api.db(), Utc::now()).await.unwrap();
    assert_eq!(cadence.last_week, 0);
    assert!(cadence.low_activity);
}

#[tokio::test]
async fn stops_calling_it_low_once_enough_review_events_exist() {
    let api = Api::new().await;
    for kind in [
        EventType::PrViewed,
        EventType::PrApproved,
        EventType::PrCommented,
    ] {
        record_event(api.db(), &NewEvent::new(kind)).await.unwrap();
    }
    let cadence = review_cadence(api.db(), Utc::now()).await.unwrap();
    assert_eq!(cadence.last_week, 3);
    assert!(!cadence.low_activity);
}

#[tokio::test]
async fn ignores_review_events_outside_the_week() {
    let api = Api::new().await;
    sqlx::query("INSERT INTO events (type, occurred_at) VALUES ('pr.approved', '2026-01-01Z')")
        .execute(api.db())
        .await
        .unwrap();
    let cadence = review_cadence(api.db(), Utc::now()).await.unwrap();
    assert_eq!(cadence.last_week, 0);
}

#[tokio::test]
async fn puts_started_work_above_a_task_that_was_merely_due() {
    let api = Api::new().await;
    task(&api, "overdue admin", "2026-01-01").await;
    workspace(&api, "half-finished feature", "half-finished").await;

    let next = suggest_next_work(&api.state, None).await.unwrap();
    assert_eq!(next.suggestions[0].item.title, "half-finished feature");
    assert!(next.suggestions[0].rationale.contains("already started"));
}

#[tokio::test]
async fn returns_at_most_the_requested_number() {
    let api = Api::new().await;
    for i in 0..6 {
        todo(&api, &format!("todo {i}")).await;
    }
    let three = suggest_next_work(&api.state, None).await.unwrap();
    assert_eq!(three.suggestions.len(), 3);
    let two = suggest_next_work(&api.state, Some(2)).await.unwrap();
    assert_eq!(two.suggestions.len(), 2);
}

#[tokio::test]
async fn reports_the_review_cadence_alongside_the_suggestions() {
    let api = Api::new().await;
    todo(&api, "something").await;
    let next = suggest_next_work(&api.state, None).await.unwrap();
    assert!(next.cadence.low_activity);
}

// Stalled-work reminders.

fn start() -> DateTime<Utc> {
    at("2026-11-23T09:00:00Z")
}

fn pr_target() -> yarvis_server::features::attention::nav_target::AttentionNavTarget {
    pr_nav_target(&PrRef::Github {
        owner: "o".into(),
        repo: "r".into(),
        number: 7,
    })
}

fn review() -> DanglingItem {
    DanglingItem {
        nav_target: Some(pr_target()),
        category: Some(AttentionCategory::Review),
        waiting_since: Some(start()),
        ..DanglingItem::new(
            "gh:o/r/7",
            DanglingKind::ReviewInProgress,
            "o/r#7 Add caching",
            "you looked at or commented on this but never signed it off",
        )
    }
}

struct Reminders {
    api: Api,
    work: DanglingWork,
}

impl Reminders {
    async fn new() -> Self {
        Self {
            api: Api::new().await,
            work: DanglingWork {
                items: vec![review()],
                unavailable: Vec::new(),
            },
        }
    }

    /// Runs a round `hours` after the review started waiting.
    async fn run(&self, hours: i64) -> StalledResult {
        let work = self.work.clone();
        run_stalled_work_reminders(
            self.api.db(),
            &StalledWorkConfig::default(),
            start() + Duration::hours(hours),
            async move { Ok(work) },
        )
        .await
        .unwrap()
    }

    async fn statuses(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT status::text FROM attention_items")
            .fetch_all(self.api.db())
            .await
            .unwrap()
    }

    async fn rows(&self) -> Vec<(String, String, i32)> {
        sqlx::query_as("SELECT item_key, kind, count FROM stall_reminders ORDER BY item_key")
            .fetch_all(self.api.db())
            .await
            .unwrap()
    }
}

const REVIEW_KEY: &str = "gh:o/r/7";

#[tokio::test]
async fn reminds_once_the_categorys_threshold_has_passed_linking_back_to_the_item() {
    let reminders = Reminders::new().await;
    assert!(reminders.run(23).await.reminded.is_empty());
    assert_eq!(reminders.run(25).await.reminded, [REVIEW_KEY]);
    let (kind, category, title, body, nav_target): (String, String, String, String, Value) =
        sqlx::query_as(
            "SELECT kind::text, category::text, title, body, nav_target FROM attention_items",
        )
        .fetch_one(reminders.api.db())
        .await
        .unwrap();
    assert_eq!(kind, "action");
    assert_eq!(category, "review");
    assert_eq!(title, "A review you started is unfinished");
    assert_eq!(
        body,
        "o/r#7 Add caching\nYou looked at or commented on this but never signed it off. Waiting for 1 day."
    );
    assert_eq!(nav_target, pr_target().to_value());
}

#[tokio::test]
async fn waits_longer_before_each_later_reminder_and_stops_after_three() {
    let reminders = Reminders::new().await;
    reminders.run(24).await;
    // The second waits three thresholds after the first, the third nine.
    assert!(reminders.run(24 + 71).await.reminded.is_empty());
    assert_eq!(reminders.run(24 + 72).await.reminded, [REVIEW_KEY]);
    assert!(reminders.run(96 + 215).await.reminded.is_empty());
    assert_eq!(reminders.run(96 + 216).await.reminded, [REVIEW_KEY]);
    assert!(reminders.run(10_000).await.reminded.is_empty());
    assert_eq!(reminders.rows().await[0].2, 3);
}

#[tokio::test]
async fn stops_for_good_once_the_user_dismisses_a_reminder() {
    let mut reminders = Reminders::new().await;
    reminders.run(24).await;
    sqlx::query("UPDATE attention_items SET status = 'dismissed'")
        .execute(reminders.api.db())
        .await
        .unwrap();
    let result = reminders.run(1_000).await;
    assert!(result.reminded.is_empty());
    assert_eq!(result.stopped, [REVIEW_KEY]);
    // Coming back to the item later doesn't start them again.
    reminders.work.items[0].waiting_since = Some(start() + Duration::hours(1_000));
    assert!(reminders.run(2_000).await.reminded.is_empty());
}

#[tokio::test]
async fn starts_over_and_settles_the_old_reminder_when_the_user_comes_back_to_it() {
    let mut reminders = Reminders::new().await;
    reminders.run(24).await;
    reminders.work.items[0].waiting_since = Some(start() + Duration::hours(30));
    assert!(reminders.run(30).await.reminded.is_empty());
    assert_eq!(reminders.statuses().await, ["resolved"]);
    assert_eq!(reminders.run(30 + 24).await.reminded, [REVIEW_KEY]);
    assert_eq!(reminders.rows().await[0].2, 1);
}

#[tokio::test]
async fn clears_a_finished_items_reminders_but_not_while_its_source_cant_be_read() {
    let mut reminders = Reminders::new().await;
    reminders.run(24).await;
    reminders.work = DanglingWork {
        items: Vec::new(),
        unavailable: vec!["github (rate limited)".into()],
    };
    assert_eq!(reminders.run(24).await.cleared, 0);
    reminders.work.unavailable.clear();
    assert_eq!(reminders.run(24).await.cleared, 1);
    assert!(reminders.rows().await.is_empty());
    assert_eq!(reminders.statuses().await, ["resolved"]);
}

#[tokio::test]
async fn keeps_the_count_of_an_item_still_dangling_but_no_longer_counted_as_waiting() {
    let mut reminders = Reminders::new().await;
    reminders.run(24).await;
    reminders.work.items[0].waiting_since = None;
    assert_eq!(reminders.run(24).await.cleared, 0);
    reminders.work.items = vec![review()];
    assert!(reminders.run(24 + 71).await.reminded.is_empty());
    assert_eq!(reminders.rows().await[0].2, 1);
}

#[tokio::test]
async fn uses_each_categorys_own_threshold_and_ignores_items_that_cant_stall() {
    let mut reminders = Reminders::new().await;
    reminders.work.items = vec![
        DanglingItem {
            key: "question:1".into(),
            kind: DanglingKind::Question,
            category: Some(AttentionCategory::Slack),
            ..review()
        },
        DanglingItem {
            key: "task:1".into(),
            kind: DanglingKind::Task,
            waiting_since: None,
            ..review()
        },
    ];
    assert_eq!(reminders.run(8).await.reminded, ["question:1"]);
    assert_eq!(
        reminders.rows().await,
        [("question:1".to_string(), "question".to_string(), 1)]
    );
}

// Weekly summary material.

#[tokio::test]
async fn keeps_to_its_window_at_both_ends() {
    let api = Api::new().await;
    sqlx::query(
        "INSERT INTO memories (content, kind, created_at) VALUES
           ('Monday: wrote the consolidation job', 'day-summary', '2026-08-19T18:00:00Z'),
           ('this week: something else entirely', 'day-summary', now())",
    )
    .execute(api.db())
    .await
    .unwrap();
    let window = SummaryWindow {
        from: at("2026-08-17T00:00:00Z"),
        to: at("2026-08-24T00:00:00Z"),
    };
    let material = weekly_summary_material(&api.state, window).await.unwrap();
    let contents: Vec<&str> = material
        .day_summaries
        .iter()
        .map(|d| d.content.as_str())
        .collect();
    assert_eq!(contents, ["Monday: wrote the consolidation job"]);
}

#[tokio::test]
async fn gathers_the_weeks_activity_verdicts_and_finished_tasks() {
    let api = Api::new().await;
    for (kind, pr) in [
        (EventType::PrApproved, "gh:me/app/12"),
        (EventType::PrViewed, "gh:me/app/13"),
    ] {
        let event = NewEvent {
            payload: Some(json!({ "ref": pr })),
            ..NewEvent::new(kind)
        };
        record_event(api.db(), &event).await.unwrap();
    }
    let new = NewTask::new("ship the migration", TaskScope::Weekly);
    let task = create_task(api.db(), new).await.unwrap();
    complete_task(api.db(), task.id).await.unwrap();

    let material = weekly_summary_material(&api.state, week_window(Utc::now(), 0))
        .await
        .unwrap();
    let approved = material
        .activity
        .iter()
        .find(|a| serde_json::to_value(a).unwrap()["type"] == "pr.approved")
        .unwrap();
    assert_eq!(approved.count, 1);
    let given: Vec<&str> = material
        .reviews_given
        .iter()
        .map(|r| r.pr.as_str())
        .collect();
    assert_eq!(given, ["gh:me/app/12"]);
    let done: Vec<&str> = material
        .tasks_completed
        .iter()
        .map(|t| t.title.as_str())
        .collect();
    assert_eq!(done, ["ship the migration"]);
    // No GitHub token in this app, so the summary says so rather than lying.
    assert!(material.unavailable[0].contains("github"));
}

#[tokio::test]
async fn reads_a_structured_pr_viewed_ref_as_the_same_key_a_dismissal_would_use() {
    let api = Api::new().await;
    let event = NewEvent {
        payload: Some(json!({
            "ref": { "provider": "github", "owner": "me", "repo": "app", "number": 7 }
        })),
        ..NewEvent::new(EventType::PrCommented)
    };
    record_event(api.db(), &event).await.unwrap();
    let material = weekly_summary_material(&api.state, week_window(Utc::now(), 0))
        .await
        .unwrap();
    let given: Vec<&str> = material
        .reviews_given
        .iter()
        .map(|r| r.pr.as_str())
        .collect();
    assert_eq!(given, ["gh:me/app/7"]);
}

#[tokio::test]
async fn digest_tool_schemas_match_the_sidecars() {
    let api = Api::without_db().await;
    let family = tools(&ToolDeps::for_metadata(&api.state));
    let actual: serde_json::Map<_, _> = family
        .tools
        .iter()
        .map(|t| {
            let spec = t.tool.spec();
            (
                spec.name.clone(),
                json!({ "description": spec.description, "inputSchema": spec.input_schema }),
            )
        })
        .collect();
    let fixture: Value =
        serde_json::from_str(include_str!("../fixtures/tool_schemas/digest.json")).unwrap();
    for (name, expected) in fixture.as_object().unwrap() {
        assert_eq!(&actual[name], expected, "{name}");
    }
    assert_eq!(actual.len(), fixture.as_object().unwrap().len());
}
