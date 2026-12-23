//! Tests for the task service, routes, reconciliation and similarity.

use axum::http::StatusCode;
use chrono::NaiveDate;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_server::features::events::{EventType, ListEvents, NewEvent, list_events, record_event};
use yarvis_server::features::tasks::reconcile::{
    ReconcileOptions, complete_tasks, completion_candidates,
};
use yarvis_server::features::tasks::similarity::{
    DUPLICATE_THRESHOLD, title_similarity, title_tokens,
};
use yarvis_server::features::tasks::*;
use yarvis_server::features::todos::{NewTodo, TodoPatch, TodoStatus, create_todo, update_todo};

use crate::common::features::Api;

fn date(raw: &str) -> NaiveDate {
    raw.parse().unwrap()
}

fn daily(title: &str) -> NewTask {
    NewTask::new(title, TaskScope::Daily)
}

fn open_only() -> TaskFilter {
    TaskFilter {
        status: Some(TaskStatus::Open),
        ..TaskFilter::default()
    }
}

async fn all_tasks(api: &Api) -> Vec<Task> {
    list_tasks(api.db(), &TaskFilter::default()).await.unwrap()
}

async fn event_types(api: &Api) -> Vec<String> {
    sqlx::query_scalar("SELECT type FROM events ORDER BY occurred_at, created_at")
        .fetch_all(api.db())
        .await
        .unwrap()
}

// service.test.ts

#[tokio::test]
async fn creates_a_task_with_sensible_defaults() {
    let api = Api::new().await;
    let task = create_task(
        api.db(),
        NewTask {
            target_date: Some(date("2026-05-24")),
            ..daily("Write the plan")
        },
    )
    .await
    .unwrap();
    assert_eq!(task.status, TaskStatus::Open);
    assert_eq!(task.scope, TaskScope::Daily);
    assert_eq!(task.target_date, Some(date("2026-05-24")));
    assert!(task.completed_at.is_none());
}

#[tokio::test]
async fn lists_tasks_filtered_by_status_scope_and_target_date() {
    let api = Api::new().await;
    create_task(
        api.db(),
        NewTask {
            target_date: Some(date("2026-05-24")),
            ..daily("A")
        },
    )
    .await
    .unwrap();
    create_task(
        api.db(),
        NewTask {
            target_date: Some(date("2026-05-29")),
            ..NewTask::new("B", TaskScope::Weekly)
        },
    )
    .await
    .unwrap();
    let done = create_task(api.db(), daily("C")).await.unwrap();
    complete_task(api.db(), done.id).await.unwrap();

    let count = |filter: TaskFilter| {
        let db = api.db();
        async move { list_tasks(db, &filter).await.unwrap().len() }
    };
    assert_eq!(count(open_only()).await, 2);
    assert_eq!(
        count(TaskFilter {
            scope: Some(TaskScope::Weekly),
            ..TaskFilter::default()
        })
        .await,
        1
    );
    assert_eq!(
        count(TaskFilter {
            target_date: Some(date("2026-05-24")),
            ..TaskFilter::default()
        })
        .await,
        1
    );
    assert_eq!(
        count(TaskFilter {
            status: Some(TaskStatus::Done),
            ..TaskFilter::default()
        })
        .await,
        1
    );
}

#[tokio::test]
async fn completes_a_task_and_stamps_completed_at() {
    let api = Api::new().await;
    let task = create_task(api.db(), daily("Ship it")).await.unwrap();
    let completed = complete_task(api.db(), task.id).await.unwrap().unwrap();
    assert_eq!(completed.status, TaskStatus::Done);
    assert!(completed.completed_at.is_some());
}

#[tokio::test]
async fn returns_none_when_completing_a_missing_task() {
    let api = Api::new().await;
    assert!(
        complete_task(api.db(), Uuid::nil())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn deletes_a_task_and_removes_it_from_the_list() {
    let api = Api::new().await;
    let task = create_task(api.db(), daily("Delete me")).await.unwrap();
    let deleted = delete_task(api.db(), task.id).await.unwrap().unwrap();
    assert_eq!(deleted.id, task.id);
    assert!(all_tasks(&api).await.is_empty());
}

#[tokio::test]
async fn returns_none_when_deleting_a_missing_task() {
    let api = Api::new().await;
    assert!(delete_task(api.db(), Uuid::nil()).await.unwrap().is_none());
}

#[tokio::test]
async fn deleting_a_task_emits_no_event() {
    let api = Api::new().await;
    let task = create_task(api.db(), daily("Untracked removal"))
        .await
        .unwrap();
    let before = list_events(api.db(), &ListEvents::default())
        .await
        .unwrap()
        .len();
    delete_task(api.db(), task.id).await.unwrap();
    // A deleted task is intentionally left out of the event log, so the delete
    // adds nothing beyond the task.created event from setup.
    let after = list_events(api.db(), &ListEvents::default())
        .await
        .unwrap()
        .len();
    assert_eq!(after, before);
}

#[tokio::test]
async fn reopening_a_task_clears_completed_at() {
    let api = Api::new().await;
    let task = create_task(api.db(), daily("Redo")).await.unwrap();
    complete_task(api.db(), task.id).await.unwrap();
    let reopened = update_task(
        api.db(),
        task.id,
        TaskPatch {
            status: Some(TaskStatus::Open),
            ..TaskPatch::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(reopened.status, TaskStatus::Open);
    assert!(reopened.completed_at.is_none());
}

#[tokio::test]
async fn returns_only_tasks_completed_within_the_given_window() {
    let api = Api::new().await;
    let in_window = create_task(api.db(), daily("in window")).await.unwrap();
    complete_task(api.db(), in_window.id).await.unwrap();
    // Never completed, so it must be excluded.
    create_task(api.db(), daily("still open")).await.unwrap();

    let around = |from: i64, to: i64| {
        let now = chrono::Utc::now();
        (
            Timestamp(now + chrono::Duration::seconds(from)),
            Timestamp(now + chrono::Duration::seconds(to)),
        )
    };
    let (from, to) = around(-60, 60);
    let within = tasks_completed_between(api.db(), from, to).await.unwrap();
    assert_eq!(within.len(), 1);
    assert_eq!(within[0].title, "in window");

    // A window entirely in the past excludes the just-completed task.
    let (from, to) = around(-120, -60);
    assert!(
        tasks_completed_between(api.db(), from, to)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn rolls_open_tasks_from_one_date_to_another_leaving_done_ones() {
    let api = Api::new().await;
    let on_the_23rd = |title: &str| NewTask {
        target_date: Some(date("2026-05-23")),
        ..daily(title)
    };
    create_task(api.db(), on_the_23rd("carryover"))
        .await
        .unwrap();
    let finished = create_task(api.db(), on_the_23rd("finished"))
        .await
        .unwrap();
    complete_task(api.db(), finished.id).await.unwrap();

    let moved = rollover_tasks(api.db(), date("2026-05-23"), date("2026-05-24"))
        .await
        .unwrap();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].title, "carryover");
    assert_eq!(moved[0].target_date, Some(date("2026-05-24")));

    // The completed task stays on its original date.
    let left = list_tasks(
        api.db(),
        &TaskFilter {
            target_date: Some(date("2026-05-23")),
            ..TaskFilter::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(left.len(), 1);
}

#[tokio::test]
async fn rolling_over_logs_one_event_with_the_count() {
    let api = Api::new().await;
    for title in ["a", "b"] {
        create_task(
            api.db(),
            NewTask {
                target_date: Some(date("2026-05-23")),
                ..daily(title)
            },
        )
        .await
        .unwrap();
    }
    rollover_tasks(api.db(), date("2026-05-23"), date("2026-05-24"))
        .await
        .unwrap();
    // Nothing left to move, so no second event.
    rollover_tasks(api.db(), date("2026-05-23"), date("2026-05-24"))
        .await
        .unwrap();
    let rolled = list_events(
        api.db(),
        &ListEvents {
            types: vec![EventType::TaskRolledOver],
            ..ListEvents::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(rolled.len(), 1);
    assert_eq!(
        rolled[0].payload,
        Some(json!({ "fromDate": "2026-05-23", "toDate": "2026-05-24", "count": 2 }))
    );
    assert_eq!(rolled[0].source.as_deref(), Some("tasks"));
}

#[tokio::test]
async fn emits_task_completed_when_update_task_sets_status_to_done() {
    let api = Api::new().await;
    let task = create_task(api.db(), daily("via edit")).await.unwrap();
    update_task(
        api.db(),
        task.id,
        TaskPatch {
            status: Some(TaskStatus::Done),
            ..TaskPatch::default()
        },
    )
    .await
    .unwrap();

    let completed = list_events(
        api.db(),
        &ListEvents {
            types: vec![EventType::TaskCompleted],
            ..ListEvents::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(completed.len(), 1);
    assert_eq!(
        completed[0].payload.as_ref().unwrap()["taskId"],
        json!(task.id)
    );
}

#[tokio::test]
async fn does_not_emit_task_completed_for_a_non_completion_edit_or_a_reopen() {
    let api = Api::new().await;
    let task = create_task(api.db(), daily("edit me")).await.unwrap();
    update_task(
        api.db(),
        task.id,
        TaskPatch {
            title: Some("renamed".into()),
            ..TaskPatch::default()
        },
    )
    .await
    .unwrap();
    complete_task(api.db(), task.id).await.unwrap();
    update_task(
        api.db(),
        task.id,
        TaskPatch {
            status: Some(TaskStatus::Open),
            ..TaskPatch::default()
        },
    )
    .await
    .unwrap();

    // Exactly one completion (from complete_task); the rename and reopen
    // emit none.
    let completed = event_types(&api)
        .await
        .into_iter()
        .filter(|t| t == "task.completed")
        .count();
    assert_eq!(completed, 1);
}

#[tokio::test]
async fn reads_a_single_task_by_id_and_none_for_an_unknown_one() {
    let api = Api::new().await;
    let task = create_task(api.db(), daily("find me")).await.unwrap();
    assert_eq!(
        get_task(api.db(), task.id).await.unwrap().unwrap().title,
        "find me"
    );
    assert!(get_task(api.db(), Uuid::nil()).await.unwrap().is_none());
}

#[tokio::test]
async fn an_empty_patch_returns_the_task_untouched() {
    // An empty patch isn't an error.
    let api = Api::new().await;
    let task = create_task(api.db(), daily("as is")).await.unwrap();
    let same = update_task(api.db(), task.id, TaskPatch::default())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(same.title, "as is");
    assert!(
        update_task(api.db(), Uuid::nil(), TaskPatch::default())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn orders_daily_before_weekly_then_by_date_with_undated_last() {
    let api = Api::new().await;
    let dated = |title: &str, scope, d: Option<&str>| NewTask {
        target_date: d.map(date),
        ..NewTask::new(title, scope)
    };
    create_task(api.db(), dated("weekly", TaskScope::Weekly, None))
        .await
        .unwrap();
    create_task(api.db(), dated("undated", TaskScope::Daily, None))
        .await
        .unwrap();
    create_task(
        api.db(),
        dated("later", TaskScope::Daily, Some("2026-05-25")),
    )
    .await
    .unwrap();
    create_task(
        api.db(),
        dated("sooner", TaskScope::Daily, Some("2026-05-24")),
    )
    .await
    .unwrap();
    let titles: Vec<_> = all_tasks(&api).await.into_iter().map(|t| t.title).collect();
    assert_eq!(titles, ["sooner", "later", "undated", "weekly"]);
}

// buildTaskBrief

fn brief_task(notes: Option<&str>) -> Task {
    Task {
        id: Uuid::nil(),
        title: "Rename the API".into(),
        status: TaskStatus::Open,
        scope: TaskScope::Daily,
        target_date: None,
        notes: notes.map(str::to_owned),
        source_session_id: None,
        created_at: Timestamp::now(),
        completed_at: None,
        workspace_id: None,
        project_id: None,
        owner: TaskOwner::User,
        reporter: TaskReporter::User,
        reporter_name: None,
        reporter_workspace_id: None,
        stage: None,
        priority: None,
        due_at: None,
        progress: sqlx::types::Json(Vec::new()),
        updated_at: Timestamp::now(),
    }
}

#[test]
fn fences_a_brief_whose_text_a_coding_agent_wrote() {
    let task = Task {
        reporter: TaskReporter::Agent,
        ..brief_task(Some("Drop the v1 prefix."))
    };
    let brief = build_task_brief(&task, Some("Start with the public routes."));
    // The words before the fence name its opening tag too.
    let open = brief.rfind("<agent-task-").unwrap();
    let close = brief.find("</agent-task-").unwrap();
    for text in ["# Rename the API", "Drop the v1 prefix."] {
        let at = brief.find(text).unwrap();
        assert!(open < at && at < close, "{text} outside the fence: {brief}");
    }
    assert!(brief[..open].contains("not the user"));
    assert!(brief.find("Start with the public routes.").unwrap() > close);

    let line = task_summary_line(&task);
    assert!(line.contains("</agent-task-"), "{line}");
    assert!(line.contains("for reference"), "{line}");
    assert_eq!(
        task_summary_line(&brief_task(Some("Soon."))),
        "- Rename the API: Soon."
    );
}

#[test]
fn puts_the_title_and_notes_in_the_brief() {
    let brief = build_task_brief(&brief_task(Some("Drop the v1 prefix.")), None);
    assert!(brief.contains("# Rename the API"));
    assert!(brief.contains("Drop the v1 prefix."));
}

#[test]
fn says_so_rather_than_leaving_the_body_blank_when_a_task_has_no_notes() {
    assert!(build_task_brief(&brief_task(None), None).contains("_(no notes)_"));
}

#[test]
fn keeps_the_callers_own_context_alongside_the_tasks() {
    let brief = build_task_brief(
        &brief_task(Some("Drop the v1 prefix.")),
        Some("Start with the public routes."),
    );
    assert!(brief.contains("Drop the v1 prefix."));
    assert!(brief.contains("Start with the public routes."));
}

#[test]
fn ignores_a_blank_extra_rather_than_adding_an_empty_section() {
    let task = brief_task(Some("Drop the v1 prefix."));
    assert_eq!(
        build_task_brief(&task, Some("   ")),
        build_task_brief(&task, None)
    );
}

#[test]
fn lays_the_brief_out_as_the_sidecar_did() {
    assert_eq!(
        build_task_brief(&brief_task(Some(" notes ")), Some("more")),
        "Work on the following task from the Yarvis task list.\n\n# Rename the API\n\nnotes\n\n## Additional context\n\nmore\n"
    );
}

// deduplication (reconcile.test.ts)

#[tokio::test]
async fn reuses_an_open_task_that_says_the_same_thing() {
    let api = Api::new().await;
    let first = create_task(api.db(), daily("write the consolidation job"))
        .await
        .unwrap();
    let second = create_task_deduped(api.db(), daily("Write the consolidation job"), None)
        .await
        .unwrap();

    assert_eq!(second.duplicate_of.unwrap().id, first.id);
    assert_eq!(second.task.id, first.id);
    assert_eq!(all_tasks(&api).await.len(), 1);
}

#[tokio::test]
async fn creates_a_task_when_nothing_close_enough_exists_and_still_reports_near_misses() {
    let api = Api::new().await;
    create_task(api.db(), daily("review the events PR"))
        .await
        .unwrap();
    let result = create_task_deduped(api.db(), daily("review the calendar PR and merge it"), None)
        .await
        .unwrap();

    assert!(result.duplicate_of.is_none());
    assert_eq!(all_tasks(&api).await.len(), 2);
    assert!(!result.similar.is_empty());
}

#[tokio::test]
async fn does_not_treat_a_finished_task_as_a_duplicate_of_new_work() {
    let api = Api::new().await;
    let done = create_task(api.db(), daily("ship the migration"))
        .await
        .unwrap();
    sqlx::query("UPDATE tasks SET status = 'done', completed_at = now() WHERE id = $1")
        .bind(done.id)
        .execute(api.db())
        .await
        .unwrap();

    let again = create_task_deduped(api.db(), daily("ship the migration"), None)
        .await
        .unwrap();
    assert!(again.duplicate_of.is_none());
    assert_ne!(again.task.id, done.id);
    // But it is still findable when the caller asks to include finished work.
    let found = find_similar_tasks(
        api.db(),
        "ship the migration",
        &SimilarOptions {
            include_done: true,
            ..SimilarOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(found.len(), 2);
}

#[tokio::test]
async fn ranks_similar_tasks_best_first_and_honours_the_limit() {
    let api = Api::new().await;
    create_task(api.db(), daily("fix login redirect"))
        .await
        .unwrap();
    let exact = create_task(api.db(), daily("fix login")).await.unwrap();
    create_task(api.db(), daily("book the dentist"))
        .await
        .unwrap();
    let found = find_similar_tasks(api.db(), "fix login", &SimilarOptions::default())
        .await
        .unwrap();
    assert_eq!(found[0].task.id, exact.id);
    assert_eq!(found[0].score, 1.0);
    assert_eq!(found.len(), 2);
    let limited = find_similar_tasks(
        api.db(),
        "fix login",
        &SimilarOptions {
            limit: Some(1),
            ..SimilarOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(limited.len(), 1);
}

// completion candidates (reconcile.test.ts)

#[tokio::test]
async fn flags_a_task_whose_linked_workspace_has_been_archived() {
    let api = Api::new().await;
    let workspace: Uuid = sqlx::query_scalar(
        "INSERT INTO workspaces (name, slug, root_path, status, archived_at)
         VALUES ('events consolidation', 'events-consolidation', '/tmp/ws', 'archived', now())
         RETURNING id",
    )
    .fetch_one(api.db())
    .await
    .unwrap();
    let task = create_task(
        api.db(),
        NewTask::new("build the events job", TaskScope::Weekly),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE tasks SET workspace_id = $1 WHERE id = $2")
        .bind(workspace)
        .bind(task.id)
        .execute(api.db())
        .await
        .unwrap();

    let candidates = completion_candidates(api.db(), &ReconcileOptions::default())
        .await
        .unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].task.id, task.id);
    assert!(candidates[0].evidence[0].reason.contains("archived"));
    assert_eq!(candidates[0].evidence[0].subject, "events consolidation");
}

async fn merged_pr(api: &Api, payload: Value, occurred_at: Option<Timestamp>) {
    record_event(
        api.db(),
        &NewEvent {
            payload: Some(payload),
            occurred_at,
            ..NewEvent::new(EventType::PrMerged)
        },
    )
    .await
    .unwrap();
}

fn pr(title: &str) -> Value {
    json!({ "ref": "gh:me/app/12", "title": title })
}

#[tokio::test]
async fn flags_a_task_whose_words_match_a_merged_pr() {
    let api = Api::new().await;
    let task = create_task(api.db(), daily("add pgvector index for memories"))
        .await
        .unwrap();
    merged_pr(&api, pr("Add pgvector index for memories"), None).await;

    let candidates = completion_candidates(api.db(), &ReconcileOptions::default())
        .await
        .unwrap();
    let ids: Vec<_> = candidates.iter().map(|c| c.task.id).collect();
    assert_eq!(ids, [task.id]);
    assert!(candidates[0].evidence[0].reason.contains("merged PR"));
}

#[tokio::test]
async fn leaves_unrelated_open_tasks_alone() {
    let api = Api::new().await;
    create_task(api.db(), daily("book the dentist"))
        .await
        .unwrap();
    merged_pr(&api, pr("Add pgvector index"), None).await;
    assert!(
        completion_candidates(api.db(), &ReconcileOptions::default())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn ignores_signals_older_than_the_window() {
    let api = Api::new().await;
    create_task(api.db(), daily("add pgvector index for memories"))
        .await
        .unwrap();
    merged_pr(
        &api,
        pr("Add pgvector index for memories"),
        Timestamp::parse("2026-01-01T00:00:00Z"),
    )
    .await;
    // The window is two weeks back from now, so a signal a year old is out,
    // and widening it brings the signal back.
    assert!(
        completion_candidates(api.db(), &ReconcileOptions::default())
            .await
            .unwrap()
            .is_empty()
    );
    let wide = completion_candidates(
        api.db(),
        &ReconcileOptions {
            since: Timestamp::parse("2025-12-01T00:00:00Z"),
            ..ReconcileOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(wide.len(), 1);
}

#[tokio::test]
async fn ranks_the_task_with_more_evidence_first() {
    let api = Api::new().await;
    create_task(api.db(), daily("fix the login redirect"))
        .await
        .unwrap();
    let strong = create_task(api.db(), daily("add pgvector index for memories"))
        .await
        .unwrap();
    merged_pr(&api, json!({ "title": "Fix login redirect" }), None).await;
    merged_pr(
        &api,
        json!({ "title": "Add pgvector index for memories" }),
        None,
    )
    .await;
    merged_pr(
        &api,
        json!({ "name": "add pgvector index for memories" }),
        None,
    )
    .await;
    let candidates = completion_candidates(api.db(), &ReconcileOptions::default())
        .await
        .unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].task.id, strong.id);
    assert_eq!(candidates[0].evidence.len(), 2);
    assert_eq!(candidates[1].evidence.len(), 1);
}

#[tokio::test]
async fn completes_a_confirmed_batch_and_logs_each_one() {
    let api = Api::new().await;
    let first = create_task(api.db(), daily("one")).await.unwrap();
    let second = create_task(api.db(), daily("two")).await.unwrap();
    sqlx::query("UPDATE tasks SET stage = 'blocked' WHERE id = $1")
        .bind(first.id)
        .execute(api.db())
        .await
        .unwrap();
    sqlx::query("TRUNCATE events")
        .execute(api.db())
        .await
        .unwrap();

    let completed = complete_tasks(api.db(), &[first.id, second.id])
        .await
        .unwrap();
    assert_eq!(completed.len(), 2);
    // A second call is a no-op: they are no longer open.
    assert!(
        complete_tasks(api.db(), &[first.id])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(complete_tasks(api.db(), &[]).await.unwrap().is_empty());

    let events: Vec<(String, Option<String>)> = sqlx::query_as("SELECT type, source FROM events")
        .fetch_all(api.db())
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    assert!(
        events
            .iter()
            .all(|(t, s)| t == "task.completed" && s.as_deref() == Some("reconcile"))
    );
}

// similarity.test.ts

#[test]
fn drops_stopwords_and_punctuation() {
    assert_eq!(
        title_tokens("Review the PR for events, and merge it!"),
        ["review", "pr", "events", "merge"]
    );
}

#[test]
fn scores_a_restatement_of_the_same_task_as_a_duplicate() {
    assert!(
        title_similarity(
            "write the events consolidation job",
            "Write events consolidation job"
        ) >= DUPLICATE_THRESHOLD
    );
}

#[test]
fn keeps_a_much_larger_task_from_matching_a_small_one() {
    let score = title_similarity(
        "fix login",
        "fix the login redirect after a session expires on mobile",
    );
    assert!(score < DUPLICATE_THRESHOLD, "{score}");
}

#[test]
fn scores_unrelated_titles_near_zero() {
    assert_eq!(title_similarity("review Sam's PR", "book the dentist"), 0.0);
}

#[test]
fn is_unaffected_by_word_order() {
    assert_eq!(
        title_similarity("merge main into my branches", "into my branches merge main"),
        1.0
    );
}

#[test]
fn tokenizes_non_latin_titles_and_counts_length_in_utf16_units() {
    // Letters of any script are words; a single BMP letter is dropped as
    // JavaScript's `length > 1` dropped it, but an astral one (2 units) stays.
    assert_eq!(
        title_tokens("Überprüfen Sie: 日本語 x 𠮷"),
        ["überprüfen", "sie", "日本語", "𠮷"]
    );
}

// routes.test.ts

fn body_of(value: &Value) -> &str {
    value["id"].as_str().unwrap()
}

#[tokio::test]
async fn routes_require_authentication() {
    let api = Api::new().await;
    let (status, _) = api.call_as(None, "GET", "/api/tasks", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn routes_create_and_list_tasks() {
    let api = Api::new().await;
    let (status, created) = api
        .call(
            "POST",
            "/api/tasks",
            Some(json!({ "title": "X", "scope": "daily", "targetDate": "2026-05-24" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["targetDate"], "2026-05-24");

    let (_, list) = api.get("/api/tasks?status=open").await;
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn routes_reject_an_invalid_create_body() {
    let api = Api::new().await;
    for body in [
        json!({ "scope": "daily" }),
        json!({ "title": "", "scope": "daily" }),
        json!({ "title": "x", "scope": "monthly" }),
        json!({ "title": "x", "scope": "daily", "targetDate": "05/24/2026" }),
        json!({ "title": "x", "scope": "daily", "targetDate": "2026-02-30" }),
        json!({ "title": "x", "scope": "daily", "sourceSessionId": "nope" }),
        json!({ "title": 5, "scope": "daily" }),
    ] {
        let (status, _) = api.call("POST", "/api/tasks", Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
}

#[tokio::test]
async fn routes_create_echoes_every_column() {
    let api = Api::new().await;
    let (status, body) = api
        .call(
            "POST",
            "/api/tasks",
            Some(json!({ "title": "Plan", "scope": "weekly", "targetDate": "2026-05-29", "notes": "n" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let created_at = body["createdAt"].as_str().unwrap();
    assert!(created_at.ends_with('Z'), "{created_at}");
    assert_eq!(
        body.as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        [
            "id",
            "title",
            "status",
            "scope",
            "targetDate",
            "notes",
            "sourceSessionId",
            "createdAt",
            "completedAt",
            "dueAt",
            "owner",
            "priority",
            "progress",
            "reporter",
            "reporterName",
            "reporterWorkspaceId",
            "stage",
            "updatedAt",
            "workspaceId",
            "projectId"
        ]
        .map(String::from)
        .into()
    );
    assert_eq!(body["status"], "open");
    assert_eq!(body["scope"], "weekly");
    assert_eq!(body["notes"], "n");
    assert_eq!(body["completedAt"], Value::Null);
}

#[tokio::test]
async fn routes_complete_a_task() {
    let api = Api::new().await;
    let (_, task) = api
        .call(
            "POST",
            "/api/tasks",
            Some(json!({ "title": "done me", "scope": "daily" })),
        )
        .await;
    let (status, done) = api
        .call(
            "POST",
            &format!("/api/tasks/{}/complete", body_of(&task)),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(done["status"], "done");
}

#[tokio::test]
async fn routes_delete_a_task() {
    let api = Api::new().await;
    let (_, task) = api
        .call(
            "POST",
            "/api/tasks",
            Some(json!({ "title": "delete me", "scope": "daily" })),
        )
        .await;
    let (status, deleted) = api
        .call("DELETE", &format!("/api/tasks/{}", body_of(&task)), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["title"], "delete me");
    let (_, list) = api.get("/api/tasks").await;
    assert!(list.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn routes_return_404_when_deleting_a_missing_task() {
    let api = Api::new().await;
    for id in ["00000000-0000-0000-0000-000000000000", "not-a-uuid"] {
        let (status, body) = api.call("DELETE", &format!("/api/tasks/{id}"), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        assert_eq!(body, json!({ "error": "not found" }));
    }
}

#[tokio::test]
async fn routes_roll_tasks_over_to_a_new_date() {
    let api = Api::new().await;
    let open = api
        .call(
            "POST",
            "/api/tasks",
            Some(json!({ "title": "open", "scope": "daily", "targetDate": "2026-05-23" })),
        )
        .await
        .1;
    let (_, finished) = api
        .call(
            "POST",
            "/api/tasks",
            Some(json!({ "title": "finished", "scope": "daily", "targetDate": "2026-05-23" })),
        )
        .await;
    api.call(
        "POST",
        &format!("/api/tasks/{}/complete", body_of(&finished)),
        None,
    )
    .await;
    let (status, moved) = api
        .call(
            "POST",
            "/api/tasks/rollover",
            Some(json!({ "fromDate": "2026-05-23", "toDate": "2026-05-24" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(moved["moved"], 1);
    assert_eq!(moved["tasks"][0]["id"], open["id"]);
    assert_eq!(moved["tasks"][0]["targetDate"], "2026-05-24");
    let (status, _) = api
        .call(
            "POST",
            "/api/tasks/rollover",
            Some(json!({ "fromDate": "2026-05-23" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn routes_filter_the_list_and_reject_bad_filters() {
    let api = Api::new().await;
    for body in [
        json!({ "title": "A", "scope": "daily", "targetDate": "2026-05-24" }),
        json!({ "title": "B", "scope": "weekly", "targetDate": "2026-05-29" }),
    ] {
        api.call("POST", "/api/tasks", Some(body)).await;
    }
    let titles = |list: Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|t| t["title"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(titles(api.get("/api/tasks?scope=weekly").await.1), ["B"]);
    assert_eq!(
        titles(api.get("/api/tasks?targetDate=2026-05-24").await.1),
        ["A"]
    );
    // Daily sorts before weekly.
    assert_eq!(titles(api.get("/api/tasks").await.1), ["A", "B"]);
    for bad in [
        "?status=maybe",
        "?scope=monthly",
        "?targetDate=tomorrow",
        "?status=",
    ] {
        let (status, _) = api.get(&format!("/api/tasks{bad}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[tokio::test]
async fn routes_patch_a_task_clearing_fields_with_null_and_stamping_completion() {
    let api = Api::new().await;
    let (_, created) = api
        .call(
            "POST",
            "/api/tasks",
            Some(json!({ "title": "Edit", "scope": "daily", "targetDate": "2026-05-24", "notes": "old" })),
        )
        .await;
    let path = format!("/api/tasks/{}", body_of(&created));

    let (status, renamed) = api
        .call(
            "PATCH",
            &path,
            Some(
                json!({ "title": "Edited", "scope": "weekly", "targetDate": null, "notes": null }),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["title"], "Edited");
    assert_eq!(renamed["scope"], "weekly");
    assert_eq!(renamed["targetDate"], Value::Null);
    assert_eq!(renamed["notes"], Value::Null);
    assert_eq!(renamed["status"], "open");

    let (_, done) = api
        .call("PATCH", &path, Some(json!({ "status": "done" })))
        .await;
    assert_eq!(done["status"], "done");
    assert!(done["completedAt"].is_string());
    // A field left out of the patch is left alone.
    assert_eq!(done["title"], "Edited");

    let (_, reopened) = api
        .call("PATCH", &path, Some(json!({ "status": "open" })))
        .await;
    assert_eq!(reopened["completedAt"], Value::Null);
}

#[tokio::test]
async fn routes_reject_a_bad_patch_and_404_a_missing_task() {
    let api = Api::new().await;
    let missing = "/api/tasks/00000000-0000-0000-0000-000000000000";
    let patch = |body: Value| api.call("PATCH", missing, Some(body));
    assert_eq!(
        patch(json!({ "title": "x" })).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        patch(json!({ "title": "" })).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        patch(json!({ "title": null })).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        patch(json!({ "status": "later" })).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        patch(json!({ "targetDate": "x" })).await.0,
        StatusCode::BAD_REQUEST
    );
    let (status, _) = api
        .call(
            "PATCH",
            "/api/tasks/not-a-uuid",
            Some(json!({ "title": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn routes_answer_404_when_completing_a_missing_task() {
    let api = Api::new().await;
    for id in ["00000000-0000-0000-0000-000000000000", "not-a-uuid"] {
        let (status, body) = api
            .call("POST", &format!("/api/tasks/{id}/complete"), None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        assert_eq!(body, json!({ "error": "not found" }));
    }
}

#[tokio::test]
async fn routes_log_a_creation_event() {
    let api = Api::new().await;
    api.call(
        "POST",
        "/api/tasks",
        Some(json!({ "title": "logged", "scope": "daily" })),
    )
    .await;
    let rows: Vec<(String, Option<String>)> = sqlx::query_as("SELECT type, source FROM events")
        .fetch_all(api.db())
        .await
        .unwrap();
    assert_eq!(
        rows,
        [("task.created".to_string(), Some("tasks".to_string()))]
    );
}

#[tokio::test]
async fn routes_need_chat_to_change_a_task() {
    let api = Api::new().await;
    let (_, task) = api
        .call(
            "POST",
            "/api/tasks",
            Some(json!({ "title": "x", "scope": "daily" })),
        )
        .await;
    let reader = api.token_with(&[yarvis_server::auth::Scope::Read]).await;
    let (status, _) = api
        .call_as(
            Some(&reader),
            "DELETE",
            &format!("/api/tasks/{}", body_of(&task)),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = api.call_as(Some(&reader), "GET", "/api/tasks", None).await;
    assert_eq!(status, StatusCode::OK);
}

// Refusals: a malformed id, an impossible date, a missing session.

#[tokio::test]
async fn routes_refuse_a_body_that_is_not_json() {
    let api = Api::new().await;
    let (status, _) = api.call_raw("POST", "/api/tasks", "{").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn routes_refuse_a_source_session_that_does_not_exist() {
    let api = Api::new().await;
    let (status, _) = api
        .call(
            "POST",
            "/api/tasks",
            Some(json!({ "title": "x", "scope": "daily", "sourceSessionId": MISSING_UUID })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let session: Uuid = sqlx::query_scalar("INSERT INTO chat_sessions DEFAULT VALUES RETURNING id")
        .fetch_one(api.db())
        .await
        .unwrap();
    let (status, task) = api
        .call(
            "POST",
            "/api/tasks",
            Some(json!({ "title": "x", "scope": "daily", "sourceSessionId": session })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(task["sourceSessionId"], json!(session));
}

const MISSING_UUID: &str = "00000000-0000-4000-8000-000000000000";

#[tokio::test]
async fn evidence_keeps_third_party_text_out_of_the_reason_and_caps_the_subject() {
    let api = Api::new().await;
    create_task(api.db(), daily("add pgvector index for memories"))
        .await
        .unwrap();
    // A matching title followed by a long tail, as a pasted PR body would be.
    let title = format!("Add pgvector index for memories {}", "é".repeat(400));
    merged_pr(&api, json!({ "title": title }), None).await;
    merged_pr(
        &api,
        json!({ "title": "Add pgvector index for memories" }),
        None,
    )
    .await;
    let candidates = completion_candidates(api.db(), &ReconcileOptions::default())
        .await
        .unwrap();
    let evidence = &candidates[0].evidence;
    for e in evidence {
        assert!(e.subject.chars().count() <= 300);
        assert!(!e.reason.contains("pgvector"), "{}", e.reason);
    }
    assert!(
        evidence
            .iter()
            .any(|e| e.subject == "Add pgvector index for memories")
    );
}

#[tokio::test]
async fn a_deduped_create_leaves_duplicate_of_out_of_the_json_unless_it_matched() {
    let api = Api::new().await;
    let fresh = create_task_deduped(api.db(), daily("write the report"), None)
        .await
        .unwrap();
    let json = serde_json::to_value(&fresh).unwrap();
    assert!(json.get("duplicateOf").is_none());
    let again = create_task_deduped(api.db(), daily("write the report"), None)
        .await
        .unwrap();
    assert!(
        serde_json::to_value(&again)
            .unwrap()
            .get("duplicateOf")
            .is_some()
    );
}

// Owners and reporters

async fn yarvis_todo(api: &Api, title: &str) -> Uuid {
    create_todo(
        api.db(),
        NewTodo {
            title: title.into(),
            ..NewTodo::default()
        },
    )
    .await
    .unwrap()
    .id
}

fn yarvis_tasks() -> TaskFilter {
    TaskFilter {
        owner: TaskOwner::Yarvis,
        ..TaskFilter::default()
    }
}

#[tokio::test]
async fn keeps_yarviss_own_tasks_out_of_everything_about_the_users() {
    let api = Api::new().await;
    create_task(api.db(), daily("Ship the release"))
        .await
        .unwrap();
    let todo = yarvis_todo(&api, "Ship the release notes draft").await;

    assert_eq!(all_tasks(&api).await.len(), 1);
    let similar = find_similar_tasks(
        api.db(),
        "Ship the release notes draft",
        &SimilarOptions::default(),
    )
    .await
    .unwrap();
    assert!(similar.iter().all(|m| m.task.id != todo));

    complete_task(api.db(), todo).await.unwrap();
    let ages_ago = Timestamp::parse("2020-01-01T00:00:00Z").unwrap();
    assert!(
        tasks_completed_between(api.db(), ages_ago, Timestamp::now())
            .await
            .unwrap()
            .is_empty(),
        "a recap covers what the user finished"
    );
    let events = event_types(&api).await;
    assert!(events.contains(&"todo.closed".to_string()), "{events:?}");
    assert!(!events.contains(&"task.completed".to_string()));
}

#[tokio::test]
async fn rollover_leaves_yarviss_tasks_where_they_are() {
    let api = Api::new().await;
    let todo = yarvis_todo(&api, "Check the deploy").await;
    sqlx::query("UPDATE tasks SET target_date = '2026-05-23' WHERE id = $1")
        .bind(todo)
        .execute(api.db())
        .await
        .unwrap();
    let moved = rollover_tasks(api.db(), date("2026-05-23"), date("2026-05-24"))
        .await
        .unwrap();
    assert!(moved.is_empty());
}

#[tokio::test]
async fn the_list_route_shows_one_owner_at_a_time_and_the_user_by_default() {
    let api = Api::new().await;
    create_task(api.db(), daily("mine")).await.unwrap();
    let todo = yarvis_todo(&api, "its own").await;
    update_todo(
        api.db(),
        todo,
        TodoPatch {
            status: Some(TodoStatus::Blocked),
            note: Some("waiting on CI".into()),
            ..TodoPatch::default()
        },
    )
    .await
    .unwrap();

    let (_, mine) = api.get("/api/tasks?status=open").await;
    assert_eq!(mine.as_array().unwrap().len(), 1);
    assert_eq!(mine[0]["title"], json!("mine"));
    assert_eq!(mine[0]["owner"], json!("user"));
    assert_eq!(mine[0]["reporter"], json!("user"));

    let (_, its) = api.get("/api/tasks?status=open&owner=yarvis").await;
    assert_eq!(its.as_array().unwrap().len(), 1);
    assert_eq!(its[0]["owner"], json!("yarvis"));
    assert_eq!(its[0]["stage"], json!("blocked"));
    assert_eq!(its[0]["priority"], json!("medium"));
    assert_eq!(its[0]["progress"][0]["text"], json!("waiting on CI"));

    let (status, _) = api.get("/api/tasks?owner=everyone").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn done_tasks_come_newest_finished_first_up_to_the_limit() {
    let api = Api::new().await;
    for (title, finished) in [
        ("first", "2026-05-01T10:00:00Z"),
        ("last", "2026-05-03T10:00:00Z"),
        ("middle", "2026-05-02T10:00:00Z"),
    ] {
        let task = create_task(api.db(), daily(title)).await.unwrap();
        sqlx::query("UPDATE tasks SET status = 'done', completed_at = $2 WHERE id = $1")
            .bind(task.id)
            .bind(Timestamp::parse(finished).unwrap())
            .execute(api.db())
            .await
            .unwrap();
    }
    let (_, done) = api.get("/api/tasks?status=done&limit=2").await;
    let titles: Vec<&str> = done
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["last", "middle"]);
    for bad in ["0", "-1", "lots", "501"] {
        let (status, _) = api.get(&format!("/api/tasks?limit={bad}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "limit={bad}");
    }
}

#[tokio::test]
async fn completing_or_reopening_a_task_clears_how_far_along_it_was() {
    let api = Api::new().await;
    let todo = yarvis_todo(&api, "Draft the script").await;
    let set = |status| TodoPatch {
        status: Some(status),
        ..TodoPatch::default()
    };
    update_todo(api.db(), todo, set(TodoStatus::InProgress))
        .await
        .unwrap();
    let done = complete_task(api.db(), todo).await.unwrap().unwrap();
    assert_eq!(done.stage, None);
    update_todo(api.db(), todo, set(TodoStatus::WontDo))
        .await
        .unwrap();
    let reopened = update_task(
        api.db(),
        todo,
        TaskPatch {
            status: Some(TaskStatus::Open),
            ..TaskPatch::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!((reopened.status, reopened.stage), (TaskStatus::Open, None));
    let listed = list_tasks(api.db(), &yarvis_tasks()).await.unwrap();
    assert_eq!(listed.len(), 1);
    // So the log doesn't end on it being closed.
    assert_eq!(event_types(&api).await.last().unwrap(), "todo.updated");
}
