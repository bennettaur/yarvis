//! Tests for the heads-down loop.
//! The policy cases ("what a pass may do", merge calls, reverts and deploys)
//! are `heads_down_policy`'s.

use chrono::{Duration, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use yarvis_server::features::heads_down::attention::dismiss_open_questions;
use yarvis_server::features::heads_down::decision_memory::save_due_decisions;
use yarvis_server::features::heads_down::service::{
    AnswerError, AnswerInput, HeadsDownQuestion, QuestionInput, QuestionKind, QuestionStatus,
    StopAtChange, add_message, add_stream_comment, answer_question, ask_question,
    claim_stream_comments, comments_by_stream, dismiss_question, earlier_messages,
    earlier_stream_comments, get_active_run, last_user_activity_at, mark_messages_seen,
    may_run_passes, pause_run, resume_run, set_stop_at, spend_approval, start_run, stop_run,
    undelivered_replies, unseen_messages,
};
use yarvis_server::features::mcp::chat_tools::{ReviewDecision, ToolReviewOutcome};
use yarvis_server::features::memory::MemoryKind;
use yarvis_server::features::memory::decisions::read_decision;
use yarvis_server::features::memory::store::{MemoryListOptions, MemoryRecord, MemoryStore};
use yarvis_server::features::work_streams::service::{
    CreateStreamInput, UpdateOptions, UpdateStreamInput, create_stream, get_stream, update_stream,
};
use yarvis_server::features::work_streams::types::WorkStreamStatus;

use crate::common::features::Api;

const WORKSPACE_ID: &str = "11111111-1111-4111-8111-111111111111";

async fn answer(
    db: &PgPool,
    id: uuid::Uuid,
    input: AnswerInput,
) -> Result<HeadsDownQuestion, AnswerError> {
    answer_question(db, id, &input).await
}

async fn decision_memories(db: &PgPool) -> Vec<MemoryRecord> {
    MemoryStore::new(db.clone())
        .list(&MemoryListOptions {
            kinds: vec![MemoryKind::Decision],
            ..Default::default()
        })
        .await
        .unwrap()
}

fn choice(choice: &str) -> AnswerInput {
    AnswerInput {
        choice: Some(choice.into()),
        answer: None,
    }
}

fn approval(action: &str, args: Value) -> QuestionInput {
    QuestionInput {
        kind: QuestionKind::Approval,
        action: Some(action.into()),
        tool_args: Some(args),
        ..QuestionInput::question(format!("Heads-down mode wants to run {action}."))
    }
}

mod runs_and_messages {
    use super::*;

    #[tokio::test]
    async fn keeps_one_run_going_and_updates_its_focus_when_started_again() {
        let api = Api::new().await;
        let db = api.db();
        let first = start_run(db, Some("ship billing"), StopAtChange::Keep)
            .await
            .unwrap();
        let again = start_run(db, Some("ship billing, then docs"), StopAtChange::Keep)
            .await
            .unwrap();
        assert_eq!(again.id, first.id);
        assert_eq!(
            get_active_run(db).await.unwrap().unwrap().focus.as_deref(),
            Some("ship billing, then docs")
        );
        stop_run(db).await.unwrap();
        assert!(get_active_run(db).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn keeps_the_stop_time_when_started_again_without_one_and_clears_it_on_null() {
        let api = Api::new().await;
        let db = api.db();
        let stop_at = (Utc::now() + Duration::hours(1)).trunc_subsecs_micros();
        start_run(db, Some("ship billing"), StopAtChange::Set(Some(stop_at)))
            .await
            .unwrap();
        let kept = start_run(db, Some("ship docs"), StopAtChange::Keep)
            .await
            .unwrap();
        assert_eq!(kept.stop_at.map(|t| t.0), Some(stop_at));
        let cleared = start_run(db, None, StopAtChange::Set(None)).await.unwrap();
        assert_eq!(cleared.stop_at, None);
    }

    #[tokio::test]
    async fn keeps_a_paused_run_as_the_active_one_so_starting_again_doesnt_open_another() {
        let api = Api::new().await;
        let db = api.db();
        let run = start_run(db, None, StopAtChange::Keep).await.unwrap();
        let paused = pause_run(db).await.unwrap();
        assert!(paused.unwrap().paused_at.is_some());
        assert!(!may_run_passes(db, run.id).await.unwrap());
        assert_eq!(
            start_run(db, None, StopAtChange::Keep).await.unwrap().id,
            run.id
        );

        resume_run(db).await.unwrap();
        assert!(may_run_passes(db, run.id).await.unwrap());
    }

    #[tokio::test]
    async fn resumes_only_a_paused_run() {
        let api = Api::new().await;
        let db = api.db();
        start_run(db, None, StopAtChange::Keep).await.unwrap();
        assert!(resume_run(db).await.unwrap().is_none());
        pause_run(db).await.unwrap();
        assert_eq!(resume_run(db).await.unwrap().unwrap().paused_at, None);
    }

    #[tokio::test]
    async fn lets_a_runs_passes_go_on_only_until_its_stop_time() {
        let api = Api::new().await;
        let db = api.db();
        let run = start_run(
            db,
            None,
            StopAtChange::Set(Some(Utc::now() + Duration::hours(1))),
        )
        .await
        .unwrap();
        assert!(may_run_passes(db, run.id).await.unwrap());
        set_stop_at(db, Some(Utc::now() - Duration::seconds(1)))
            .await
            .unwrap();
        assert!(!may_run_passes(db, run.id).await.unwrap());
    }

    #[tokio::test]
    async fn hands_each_message_to_a_pass_until_it_is_marked_seen() {
        let api = Api::new().await;
        let db = api.db();
        let message = add_message(db, "When Alex asks if X is ready, send him the PR link")
            .await
            .unwrap();
        let unseen: Vec<_> = unseen_messages(db, 20)
            .await
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(unseen, vec![message.id]);

        mark_messages_seen(db, &[message.id]).await.unwrap();
        assert!(unseen_messages(db, 20).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn counts_a_message_or_an_answer_as_the_users_latest_activity() {
        let api = Api::new().await;
        let db = api.db();
        start_run(db, None, StopAtChange::Keep).await.unwrap();
        sqlx::query("UPDATE heads_down_runs SET started_at = now() - interval '3 hours'")
            .execute(db)
            .await
            .unwrap();
        let message = add_message(db, "keep going").await.unwrap();

        let run = get_active_run(db).await.unwrap().unwrap();
        let latest = last_user_activity_at(db, &run).await.unwrap();
        assert_eq!(latest, message.created_at.0);
    }
}

mod questions {
    use super::*;

    #[tokio::test]
    async fn returns_the_open_question_instead_of_asking_it_twice() {
        let api = Api::new().await;
        let db = api.db();
        let input = QuestionInput::question("Where should I ask for review?");
        let first = ask_question(db, &input).await.unwrap();
        assert_eq!(ask_question(db, &input).await.unwrap().id, first.id);
    }

    #[tokio::test]
    async fn stores_the_users_answer_as_a_decision_memory_it_can_weigh_later() {
        let api = Api::new().await;
        let db = api.db();
        let question = ask_question(
            db,
            &QuestionInput {
                situation: Some("PR acme/api#12 is ready in the billing project".into()),
                options: vec!["#billing-reviews".into(), "ask Sam directly".into()],
                ..QuestionInput::question("Where should I ask for review?")
            },
        )
        .await
        .unwrap();

        let answered = answer(db, question.id, choice("#billing-reviews"))
            .await
            .unwrap();
        assert_eq!(answered.status, QuestionStatus::Answered);
        assert_eq!(answered.choice.as_deref(), Some("#billing-reviews"));

        save_due_decisions(&api.state).await;
        let stored = decision_memories(db).await;
        assert_eq!(stored.len(), 1);
        let stored = &stored[0];
        assert_eq!(stored.created_at, answered.answered_at.unwrap());
        let decision = read_decision(stored.kind, stored.metadata.as_ref()).unwrap();
        assert_eq!(
            decision.situation,
            "PR acme/api#12 is ready in the billing project"
        );
        assert_eq!(decision.choice, "#billing-reviews");
        assert_eq!(
            stored.source_ref,
            Some(json!({ "type": "heads-down-question", "questionId": question.id }))
        );
        let since: Vec<_> = undelivered_replies(db, chrono::DateTime::UNIX_EPOCH)
            .await
            .unwrap()
            .into_iter()
            .map(|q| q.id)
            .collect();
        assert_eq!(since, vec![question.id]);
    }

    #[tokio::test]
    async fn keeps_an_approval_of_one_call_out_of_decision_memory() {
        let api = Api::new().await;
        let db = api.db();
        let args = json!({ "workspaceId": WORKSPACE_ID });
        let question = ask_question(db, &approval("archive_workspace", args))
            .await
            .unwrap();
        let answered = answer(db, question.id, choice("approve")).await.unwrap();
        assert_eq!(answered.status, QuestionStatus::Answered);

        save_due_decisions(&api.state).await;
        assert!(decision_memories(db).await.is_empty());
    }

    #[tokio::test]
    async fn doesnt_remember_an_answer_twice_when_a_save_died_before_recording_it() {
        let api = Api::new().await;
        let db = api.db();
        let question = ask_question(db, &QuestionInput::question("Which repo?"))
            .await
            .unwrap();
        answer(db, question.id, choice("api")).await.unwrap();
        save_due_decisions(&api.state).await;
        sqlx::query("UPDATE heads_down_questions SET decision_due_at = now()")
            .execute(db)
            .await
            .unwrap();
        save_due_decisions(&api.state).await;
        assert_eq!(decision_memories(db).await.len(), 1);
        let owed: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM heads_down_questions WHERE decision_due_at IS NOT NULL",
        )
        .fetch_one(db)
        .await
        .unwrap();
        assert_eq!(owed, 0);
    }

    #[tokio::test]
    async fn dismissing_the_last_question_on_a_stream_stops_it_waiting_on_the_user() {
        let api = Api::new().await;
        let db = api.db();
        let stream = create_stream(db, CreateStreamInput::new("Ship billing"))
            .await
            .unwrap()
            .id;
        let mut asked = Vec::new();
        for text in ["Which channel?", "Which reviewer?"] {
            let input = QuestionInput {
                stream_id: Some(stream),
                ..QuestionInput::question(text)
            };
            asked.push(ask_question(db, &input).await.unwrap().id);
        }
        let waiting = UpdateStreamInput {
            status: Some(WorkStreamStatus::WaitingOnUser),
            waiting_on: Some(Some("Which reviewer?".into())),
            ..Default::default()
        };
        update_stream(db, stream, waiting, UpdateOptions::default())
            .await
            .unwrap();
        let now = || async { get_stream(db, stream).await.unwrap().unwrap().stream };

        assert!(dismiss_question(db, asked[0]).await.unwrap());
        assert_eq!(now().await.status, WorkStreamStatus::WaitingOnUser);
        assert!(dismiss_question(db, asked[1]).await.unwrap());
        assert_eq!(now().await.status, WorkStreamStatus::Active);
        assert_eq!(now().await.waiting_on, None);
        assert!(!dismiss_question(db, asked[1]).await.unwrap());
    }

    #[tokio::test]
    async fn gives_each_stream_its_own_question_when_they_ask_the_same_thing() {
        let api = Api::new().await;
        let db = api.db();
        let mut asked = Vec::new();
        for title in ["Ship billing", "Ship search"] {
            let stream = create_stream(db, CreateStreamInput::new(title))
                .await
                .unwrap()
                .id;
            let input = QuestionInput {
                stream_id: Some(stream),
                ..QuestionInput::question("Which channel?")
            };
            let question = ask_question(db, &input).await.unwrap();
            assert_eq!(question.stream_id, Some(stream));
            assert_eq!(ask_question(db, &input).await.unwrap().id, question.id);
            asked.push(question.id);
        }
        assert_ne!(asked[0], asked[1]);
    }

    #[tokio::test]
    async fn dismissing_a_question_leaves_a_stream_waiting_on_something_else_alone() {
        let api = Api::new().await;
        let db = api.db();
        let stream = create_stream(db, CreateStreamInput::new("Ship billing"))
            .await
            .unwrap()
            .id;
        let input = QuestionInput {
            stream_id: Some(stream),
            ..QuestionInput::question("Which channel?")
        };
        let question = ask_question(db, &input).await.unwrap();
        let waiting = UpdateStreamInput {
            status: Some(WorkStreamStatus::WaitingOnUser),
            waiting_on: Some(Some("You: merge failed on acme/api#7".into())),
            ..Default::default()
        };
        update_stream(db, stream, waiting, UpdateOptions::default())
            .await
            .unwrap();
        dismiss_question(db, question.id).await.unwrap();
        let stream = get_stream(db, stream).await.unwrap().unwrap().stream;
        assert_eq!(stream.status, WorkStreamStatus::WaitingOnUser);
        assert_eq!(
            stream.waiting_on.as_deref(),
            Some("You: merge failed on acme/api#7")
        );
    }

    #[tokio::test]
    async fn stopping_leaves_streams_waiting_and_tells_no_later_pass() {
        let api = Api::new().await;
        let db = api.db();
        let stream = create_stream(db, CreateStreamInput::new("Ship billing"))
            .await
            .unwrap()
            .id;
        let input = QuestionInput {
            stream_id: Some(stream),
            ..QuestionInput::question("Which repo?")
        };
        ask_question(db, &input).await.unwrap();
        let waiting = UpdateStreamInput {
            status: Some(WorkStreamStatus::WaitingOnUser),
            waiting_on: Some(Some("Which repo?".into())),
            ..Default::default()
        };
        update_stream(db, stream, waiting, UpdateOptions::default())
            .await
            .unwrap();
        dismiss_open_questions(db).await.unwrap();
        let stream = get_stream(db, stream).await.unwrap().unwrap().stream;
        assert_eq!(stream.status, WorkStreamStatus::WaitingOnUser);
        assert_eq!(stream.waiting_on.as_deref(), Some("Which repo?"));
        let told = undelivered_replies(db, chrono::DateTime::UNIX_EPOCH).await;
        assert!(told.unwrap().is_empty());
    }

    #[tokio::test]
    async fn wont_answer_a_question_twice() {
        let api = Api::new().await;
        let db = api.db();
        let question = ask_question(db, &QuestionInput::question("Which repo?"))
            .await
            .unwrap();
        let by_answer = |text: &str| AnswerInput {
            choice: None,
            answer: Some(text.into()),
        };
        answer(db, question.id, by_answer("api")).await.unwrap();
        let again = answer(db, question.id, by_answer("web")).await;
        assert!(
            matches!(again, Err(AnswerError::Refused(m)) if m == "no open question with that id")
        );
    }

    #[tokio::test]
    async fn lets_an_approved_call_run_once_with_exactly_the_arguments_approved() {
        let api = Api::new().await;
        let db = api.db();
        let args = json!({ "workspaceId": WORKSPACE_ID, "archiveBranches": true });
        let question = ask_question(db, &approval("archive_workspace", args.clone()))
            .await
            .unwrap();
        let maybe = answer(db, question.id, choice("maybe")).await;
        assert!(matches!(maybe, Err(AnswerError::Refused(m)) if m.contains("approve or deny")));
        answer(db, question.id, choice("approve")).await.unwrap();

        let since = chrono::DateTime::UNIX_EPOCH;
        let other = json!({ "workspaceId": WORKSPACE_ID, "archiveBranches": false });
        assert!(
            !spend_approval(db, "archive_workspace", None, &other, since)
                .await
                .unwrap()
        );
        // Key order doesn't make it a different call.
        let reordered = json!({ "archiveBranches": true, "workspaceId": WORKSPACE_ID });
        assert!(
            spend_approval(db, "archive_workspace", None, &reordered, since)
                .await
                .unwrap()
        );
        assert!(
            !spend_approval(db, "archive_workspace", None, &args, since)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn wont_spend_an_approval_given_before_the_time_asked_about() {
        let api = Api::new().await;
        let db = api.db();
        let args = json!({ "workspaceId": WORKSPACE_ID });
        let question = ask_question(db, &approval("archive_workspace", args.clone()))
            .await
            .unwrap();
        answer(db, question.id, choice("approve")).await.unwrap();
        let later = Utc::now() + Duration::minutes(1);
        assert!(
            !spend_approval(db, "archive_workspace", None, &args, later)
                .await
                .unwrap()
        );
    }
}

/// Postgres keeps microseconds, so a time compared after a round trip is cut
/// to them first.
trait TruncMicros {
    fn trunc_subsecs_micros(self) -> Self;
}

impl TruncMicros for chrono::DateTime<Utc> {
    fn trunc_subsecs_micros(self) -> Self {
        chrono::SubsecRound::trunc_subsecs(self, 6)
    }
}

mod the_loop {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration as StdDuration;

    use chrono::Local;
    use yarvis_server::features::chat::service::create_session;
    use yarvis_server::features::chat::tool_family::ScheduledTaskOrigin;
    use yarvis_server::features::heads_down::attention::ask_user;
    use yarvis_server::features::heads_down::config::{
        HeadsDownConfig, get_heads_down_config, save_heads_down_config,
    };
    use yarvis_server::features::heads_down::control::stop_heads_down;
    use yarvis_server::features::heads_down::r#loop::{
        HeadsDownLoop, IDLE_CHECK, LoopDeps, RunPass, Timer, until_next_day,
    };
    use yarvis_server::features::heads_down::pass::PassResult;
    use yarvis_server::features::heads_down::service::{
        ListQuestionsOptions, RunStatus, list_questions, start_pass,
    };
    use yarvis_server::features::scheduled_tasks::service::{
        ScheduleTaskInput, list_pending_wakes, schedule_task,
    };

    use super::*;

    const MIN_SLEEP: StdDuration = StdDuration::from_secs(5 * 60);
    const PASS_TIMEOUT_MINUTES: i64 = 90;

    fn mins(n: u64) -> StdDuration {
        StdDuration::from_secs(n * 60)
    }

    fn result(minutes: i64) -> PassResult {
        PassResult {
            pass_id: uuid::Uuid::nil(),
            sleep_minutes: minutes,
            sleep_reason: "test".into(),
            failure: None,
        }
    }

    /// A pass that counts its runs and asks to sleep `minutes`.
    fn counting(minutes: i64) -> (RunPass, Arc<AtomicUsize>) {
        let passes = Arc::new(AtomicUsize::new(0));
        let count = passes.clone();
        let run: RunPass = Arc::new(move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(result(minutes)) })
        });
        (run, passes)
    }

    /// A loop whose timers are recorded rather than run, and whose pass is a
    /// stub.
    fn test_loop(
        api: &Api,
        run_pass: RunPass,
        config: HeadsDownConfig,
    ) -> (HeadsDownLoop, Arc<Mutex<Vec<StdDuration>>>) {
        let scheduled = Arc::new(Mutex::new(Vec::new()));
        let heads_down = HeadsDownLoop::new(LoopDeps {
            state: api.state.clone(),
            db: api.db().clone(),
            run_pass,
            timer: Timer::Recorded(scheduled.clone()),
            config: Some(HeadsDownConfig {
                pass_timeout_minutes: PASS_TIMEOUT_MINUTES,
                ..config
            }),
        });
        (heads_down, scheduled)
    }

    fn delays(scheduled: &Arc<Mutex<Vec<StdDuration>>>) -> Vec<StdDuration> {
        scheduled.lock().unwrap().clone()
    }

    async fn lease(db: &PgPool) -> (Option<chrono::DateTime<Utc>>, Option<String>) {
        sqlx::query_as("SELECT lease_until, last_status FROM job_runs WHERE name = 'heads-down'")
            .fetch_one(db)
            .await
            .unwrap()
    }

    async fn start(db: &PgPool) -> yarvis_server::features::heads_down::service::HeadsDownRun {
        start_run(db, None, StopAtChange::Keep).await.unwrap()
    }

    #[tokio::test]
    async fn checks_back_later_and_runs_no_pass_while_heads_down_mode_is_off() {
        let api = Api::new().await;
        let (run, passes) = counting(10);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        assert_eq!(passes.load(Ordering::SeqCst), 0);
        assert_eq!(delays(&scheduled), vec![IDLE_CHECK]);
        l.stop();
    }

    #[tokio::test]
    async fn saves_answers_still_owed_a_memory_even_while_heads_down_mode_is_off() {
        let api = Api::new().await;
        let db = api.db();
        let question = ask_question(db, &QuestionInput::question("Which repo?"))
            .await
            .unwrap();
        answer(db, question.id, choice("api")).await.unwrap();
        let (run, _) = counting(10);
        let (l, _) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        crate::common::until("the decision memory", || async {
            (decision_memories(db).await.len() == 1).then_some(())
        })
        .await;
        l.stop();
    }

    #[tokio::test]
    async fn sleeps_for_as_long_as_the_pass_decided_and_releases_the_lease() {
        let api = Api::new().await;
        start(api.db()).await;
        let (run, _) = counting(10);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        assert_eq!(delays(&scheduled), vec![mins(10)]);
        assert_eq!(lease(api.db()).await, (None, Some("ok".into())));
        l.stop();
    }

    #[tokio::test]
    async fn gives_the_pass_the_configured_timeout_and_holds_the_lease_past_it() {
        let api = Api::new().await;
        start(api.db()).await;
        let seen = Arc::new(Mutex::new((StdDuration::ZERO, 0i64)));
        let (db, record) = (api.db().clone(), seen.clone());
        let run: RunPass = Arc::new(move |_, timeout| {
            let (db, record) = (db.clone(), record.clone());
            Box::pin(async move {
                let (until, _) = lease(&db).await;
                let lease_ms = (until.unwrap() - Utc::now()).num_milliseconds();
                *record.lock().unwrap() = (timeout, lease_ms);
                Ok(result(10))
            })
        });
        let (l, _) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        let (timeout, lease_ms) = *seen.lock().unwrap();
        assert_eq!(timeout, mins(PASS_TIMEOUT_MINUTES as u64));
        assert!(lease_ms > PASS_TIMEOUT_MINUTES * 60_000);
        l.stop();
    }

    #[tokio::test]
    async fn looks_again_soon_when_woken_during_a_pass() {
        let api = Api::new().await;
        start(api.db()).await;
        let waker: Arc<Mutex<Option<HeadsDownLoop>>> = Arc::default();
        let w = waker.clone();
        let run: RunPass = Arc::new(move |_, _| {
            if let Some(l) = w.lock().unwrap().as_ref() {
                l.wake();
            }
            Box::pin(async move { Ok(result(60)) })
        });
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        *waker.lock().unwrap() = Some(l.clone());
        l.cycle().await;
        assert_eq!(delays(&scheduled), vec![MIN_SLEEP]);
        l.stop();
    }

    #[tokio::test]
    async fn does_nothing_on_a_merge_or_attention_while_heads_down_mode_is_off() {
        let api = Api::new().await;
        let (run, _) = counting(10);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.wake_for_merge().await;
        l.wake_for_attention().await;
        assert!(delays(&scheduled).is_empty());
        l.stop();
    }

    #[tokio::test]
    async fn wakes_for_a_merge_at_once_then_delays_one_inside_the_shortest_sleep() {
        let api = Api::new().await;
        start(api.db()).await;
        let (run, _) = counting(60);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.wake_for_merge().await;
        assert_eq!(delays(&scheduled), vec![StdDuration::ZERO]);
        // The woken pass sleeps an hour; a second merge cuts that to the end
        // of the first wake's window rather than waking now or being dropped.
        l.cycle().await;
        l.wake_for_merge().await;
        let after = delays(&scheduled);
        assert_eq!(after.len(), 3);
        assert_eq!(after[1], mins(60));
        assert!(about_min_sleep(after[2]), "{after:?}");
        // A third is covered by the wake already set for then.
        l.wake_for_merge().await;
        assert_eq!(delays(&scheduled).len(), 3);
        l.stop();
    }

    #[tokio::test]
    async fn shares_the_shortest_sleep_between_attention_and_merge_wakes() {
        let api = Api::new().await;
        start(api.db()).await;
        let (run, _) = counting(60);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.wake_for_attention().await;
        assert_eq!(delays(&scheduled), vec![StdDuration::ZERO]);
        l.cycle().await;
        // Attention inside the window is dropped.
        l.wake_for_attention().await;
        assert_eq!(delays(&scheduled), vec![StdDuration::ZERO, mins(60)]);
        // A merge inside it waits for the window to end.
        l.wake_for_merge().await;
        let after = delays(&scheduled);
        assert_eq!(after.len(), 3);
        assert!(about_min_sleep(after[2]), "{after:?}");
        l.stop();
    }

    /// Somewhere just short of the shortest sleep: the end of a throttle
    /// window that opened a moment ago.
    fn about_min_sleep(delay: StdDuration) -> bool {
        delay > MIN_SLEEP - mins(1) && delay <= MIN_SLEEP
    }

    #[tokio::test]
    async fn keeps_a_put_off_merge_wake_when_the_stop_time_is_rescheduled() {
        let api = Api::new().await;
        start(api.db()).await;
        let (run, _) = counting(60);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.wake_for_merge().await;
        l.cycle().await;
        l.wake_for_merge().await;
        set_stop_at(api.db(), Some(Utc::now() + Duration::hours(2)))
            .await
            .unwrap();
        l.reschedule().await;
        let after = delays(&scheduled);
        assert_eq!(after.len(), 4);
        assert!(about_min_sleep(after[3]), "{after:?}");
        l.stop();
    }

    #[tokio::test]
    async fn sleeps_no_later_than_a_merge_put_off_while_its_pass_ran() {
        let api = Api::new().await;
        start(api.db()).await;
        let waker: Arc<Mutex<Option<HeadsDownLoop>>> = Arc::default();
        let w = waker.clone();
        let run: RunPass = Arc::new(move |_, _| {
            let l = w.lock().unwrap().clone();
            Box::pin(async move {
                if let Some(l) = l {
                    l.wake_for_merge().await;
                }
                Ok(result(60))
            })
        });
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.wake_for_merge().await;
        *waker.lock().unwrap() = Some(l.clone());
        l.cycle().await;
        let after = delays(&scheduled);
        assert_eq!(after.len(), 2);
        assert!(about_min_sleep(after[1]), "{after:?}");
        l.stop();
    }

    #[tokio::test]
    async fn sleeps_as_the_pass_chose_once_a_pass_started_after_a_put_off_merge() {
        let api = Api::new().await;
        start(api.db()).await;
        let (run, _) = counting(60);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.wake_for_merge().await;
        l.cycle().await;
        l.wake_for_merge().await;
        // Something else ran a pass before the window ended; it saw the merge.
        l.cycle().await;
        assert_eq!(delays(&scheduled).last(), Some(&mins(60)));
        l.stop();
    }

    #[tokio::test]
    async fn keeps_going_after_a_pass_throws_and_records_the_failure_on_the_lease() {
        let api = Api::new().await;
        start(api.db()).await;
        let run: RunPass = Arc::new(|_, _| Box::pin(async { Err("provider down".to_string()) }));
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        assert_eq!(delays(&scheduled), vec![IDLE_CHECK]);
        assert_eq!(lease(api.db()).await.1.as_deref(), Some("error"));
        l.stop();
    }

    #[tokio::test]
    async fn runs_no_pass_while_paused_and_checks_back_later() {
        let api = Api::new().await;
        start(api.db()).await;
        pause_run(api.db()).await.unwrap();
        let (run, passes) = counting(10);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        assert_eq!(passes.load(Ordering::SeqCst), 0);
        assert_eq!(delays(&scheduled), vec![IDLE_CHECK]);
        l.stop();
    }

    #[tokio::test]
    async fn stops_the_run_once_its_stop_time_has_come_without_a_pass() {
        let api = Api::new().await;
        start(api.db()).await;
        set_stop_at(api.db(), Some(Utc::now() - Duration::seconds(1)))
            .await
            .unwrap();
        let (run, passes) = counting(10);
        let (l, _) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        assert_eq!(passes.load(Ordering::SeqCst), 0);
        assert!(get_active_run(api.db()).await.unwrap().is_none());
        l.stop();
    }

    #[tokio::test]
    async fn stops_a_paused_run_once_its_stop_time_has_passed_dismissing_its_questions() {
        let api = Api::new().await;
        let db = api.db();
        start(db).await;
        ask_user(db, &QuestionInput::question("Which repo?"), None)
            .await
            .unwrap();
        pause_run(db).await.unwrap();
        set_stop_at(db, Some(Utc::now() - Duration::seconds(1)))
            .await
            .unwrap();
        let (run, _) = counting(10);
        let (l, _) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        assert!(get_active_run(db).await.unwrap().is_none());
        assert!(
            list_questions(db, &ListQuestionsOptions::default())
                .await
                .unwrap()
                .is_empty()
        );
        l.stop();
    }

    #[tokio::test]
    async fn counts_a_stop_time_a_moment_away_as_come_rather_than_starting_a_pass() {
        let api = Api::new().await;
        start_run(
            api.db(),
            None,
            StopAtChange::Set(Some(Utc::now() + Duration::milliseconds(500))),
        )
        .await
        .unwrap();
        let (run, passes) = counting(10);
        let (l, _) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        assert_eq!(passes.load(Ordering::SeqCst), 0);
        assert!(get_active_run(api.db()).await.unwrap().is_none());
        l.stop();
    }

    #[tokio::test]
    async fn sleeps_no_later_than_the_stop_time() {
        let api = Api::new().await;
        start_run(
            api.db(),
            None,
            StopAtChange::Set(Some(Utc::now() + Duration::minutes(3))),
        )
        .await
        .unwrap();
        let (run, _) = counting(60);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        let first = delays(&scheduled)[0];
        assert!(first <= mins(3) && first > mins(2), "{first:?}");
        l.stop();
    }

    #[tokio::test]
    async fn wakes_in_time_for_a_stop_time_set_while_it_sleeps_without_a_pass() {
        let api = Api::new().await;
        start(api.db()).await;
        let (run, passes) = counting(60);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;
        assert_eq!(delays(&scheduled), vec![mins(60)]);

        set_stop_at(api.db(), Some(Utc::now() + Duration::minutes(5)))
            .await
            .unwrap();
        l.reschedule().await;
        assert_eq!(passes.load(Ordering::SeqCst), 1);
        let second = delays(&scheduled)[1];
        assert!(second <= mins(5) && second > mins(4), "{second:?}");
        l.stop();
    }

    #[tokio::test]
    async fn goes_back_to_the_sleep_the_pass_chose_when_the_stop_time_moves_later_again() {
        let api = Api::new().await;
        start(api.db()).await;
        let (run, _) = counting(60);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.cycle().await;

        set_stop_at(api.db(), Some(Utc::now() + Duration::minutes(5)))
            .await
            .unwrap();
        l.reschedule().await;
        assert!(delays(&scheduled)[1] <= mins(5));

        set_stop_at(api.db(), Some(Utc::now() + Duration::hours(3)))
            .await
            .unwrap();
        l.reschedule().await;
        let third = delays(&scheduled)[2];
        assert!(third <= mins(60) && third > mins(59), "{third:?}");
        l.stop();
    }

    #[tokio::test]
    async fn schedules_nothing_once_stopped() {
        let api = Api::new().await;
        start(api.db()).await;
        let (run, _) = counting(10);
        let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
        l.stop();
        l.cycle().await;
        assert!(delays(&scheduled).is_empty());
    }

    mod always_on {
        use super::*;

        #[tokio::test]
        async fn starts_a_run_with_no_focus_when_none_is_going_and_runs_a_pass_in_it() {
            let api = Api::new().await;
            let (run, passes) = counting(10);
            let (l, _) = test_loop(
                &api,
                run,
                HeadsDownConfig {
                    always_on: true,
                    ..Default::default()
                },
            );
            l.cycle().await;
            let active = get_active_run(api.db()).await.unwrap().unwrap();
            assert_eq!(active.focus, None);
            assert_eq!(active.status, RunStatus::Active);
            assert_eq!(passes.load(Ordering::SeqCst), 1);
            l.stop();
        }

        #[tokio::test]
        async fn starts_nothing_while_it_is_off() {
            let api = Api::new().await;
            let (run, _) = counting(10);
            let (l, _) = test_loop(&api, run, HeadsDownConfig::default());
            l.cycle().await;
            assert!(get_active_run(api.db()).await.unwrap().is_none());
            l.stop();
        }

        #[tokio::test]
        async fn is_turned_off_by_stopping_the_run_so_the_loop_doesnt_start_another() {
            let api = Api::new().await;
            let settings = &api.state.settings;
            save_heads_down_config(
                settings,
                HeadsDownConfig {
                    always_on: true,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            start(api.db()).await;
            stop_heads_down(&api.state, api.db()).await.unwrap();
            assert!(!get_heads_down_config(settings).await.unwrap().always_on);
        }
    }

    mod the_daily_pass_limit {
        use super::*;

        #[tokio::test]
        async fn runs_no_pass_once_todays_passes_reach_it_and_looks_again_after_midnight() {
            let api = Api::new().await;
            let db = api.db();
            let run_row = start(db).await;
            for _ in 0..3 {
                let session = create_session(db, None, false).await.unwrap();
                start_pass(db, run_row.id, session.id, &[]).await.unwrap();
            }
            let (run, passes) = counting(10);
            let (l, scheduled) = test_loop(
                &api,
                run,
                HeadsDownConfig {
                    max_passes_per_day: Some(3),
                    ..Default::default()
                },
            );
            l.cycle().await;
            assert_eq!(passes.load(Ordering::SeqCst), 0);
            let first = delays(&scheduled)[0];
            let to_midnight = until_next_day(&Local::now());
            assert!(first > to_midnight.saturating_sub(mins(1)), "{first:?}");
            assert!(
                first <= to_midnight + StdDuration::from_secs(2),
                "{first:?}"
            );
            l.stop();
        }

        #[tokio::test]
        async fn runs_passes_while_under_it() {
            let api = Api::new().await;
            let db = api.db();
            let run_row = start(db).await;
            let session = create_session(db, None, false).await.unwrap();
            start_pass(db, run_row.id, session.id, &[]).await.unwrap();
            let (run, passes) = counting(10);
            let (l, _) = test_loop(
                &api,
                run,
                HeadsDownConfig {
                    max_passes_per_day: Some(3),
                    ..Default::default()
                },
            );
            l.cycle().await;
            assert_eq!(passes.load(Ordering::SeqCst), 1);
            l.stop();
        }
    }

    mod wake_ups {
        use super::*;

        async fn schedule_wake(db: &PgPool, delay_minutes: i64) {
            let session = create_session(db, None, false).await.unwrap();
            schedule_task(
                db,
                ScheduleTaskInput {
                    session_id: session.id,
                    title: "Check PR 42".into(),
                    prompt: "Check whether PR 42 is green.".into(),
                    delay_minutes,
                    origin: ScheduledTaskOrigin::HeadsDown,
                    provider: None,
                    model: None,
                    attempt: 1,
                    parent_id: None,
                    wakes_pass: true,
                },
                Utc::now(),
            )
            .await
            .unwrap();
        }

        #[tokio::test]
        async fn sleeps_no_later_than_the_next_wake_up_a_pass_scheduled() {
            let api = Api::new().await;
            start(api.db()).await;
            schedule_wake(api.db(), 20).await;
            let (run, _) = counting(60);
            let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
            l.cycle().await;
            let first = delays(&scheduled)[0];
            assert!(first <= mins(20) && first > mins(19), "{first:?}");
            l.stop();
        }

        #[tokio::test]
        async fn never_wake_the_loop_sooner_than_the_shortest_sleep() {
            let api = Api::new().await;
            start(api.db()).await;
            schedule_wake(api.db(), 20).await;
            sqlx::query("UPDATE chat_scheduled_tasks SET due_at = now() + interval '1 minute'")
                .execute(api.db())
                .await
                .unwrap();
            let (run, _) = counting(60);
            let (l, scheduled) = test_loop(&api, run, HeadsDownConfig::default());
            l.cycle().await;
            assert_eq!(delays(&scheduled)[0], MIN_SLEEP);
            l.stop();
        }

        #[tokio::test]
        async fn are_cancelled_when_heads_down_mode_stops() {
            let api = Api::new().await;
            start(api.db()).await;
            schedule_wake(api.db(), 20).await;
            stop_heads_down(&api.state, api.db()).await.unwrap();
            assert!(list_pending_wakes(api.db()).await.unwrap().is_empty());
        }
    }
}

mod routes {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::http::StatusCode;
    use chrono::SecondsFormat;
    use yarvis_llm::registry::default_provider_model;
    use yarvis_server::features::chat::service::create_session;
    use yarvis_server::features::heads_down::attention::ask_user;
    use yarvis_server::features::heads_down::config::HeadsDownConfig;
    use yarvis_server::features::heads_down::control::PASS_LEASE_NAME;
    use yarvis_server::features::heads_down::service::{
        AutoApprovalInput, record_auto_approval, start_pass,
    };
    use yarvis_server::features::jobs::store::{DEFAULT_LEASE, claim_job};
    use yarvis_server::features::llm::provider_context;
    use yarvis_server::features::memory::embeddings_config::{
        EmbeddingsConfig, delete_embeddings_config, upsert_embeddings_config,
    };

    use super::*;

    const BASE: &str = "/api/heads-down";

    async fn post(api: &Api, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        api.call("POST", &format!("{BASE}{path}"), body).await
    }

    async fn put(api: &Api, path: &str, body: Value) -> (StatusCode, Value) {
        api.call("PUT", &format!("{BASE}{path}"), Some(body)).await
    }

    async fn get(api: &Api, path: &str) -> Value {
        api.get(&format!("{BASE}{path}")).await.1
    }

    fn iso(at: chrono::DateTime<Utc>) -> String {
        at.to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    /// A finished pass of the active run that chose to sleep `minutes`.
    async fn seed_finished_pass(db: &PgPool, minutes: i32) {
        sqlx::query(
            "INSERT INTO heads_down_passes (run_id, finished_at, sleep_minutes)
             SELECT id, now(), $1 FROM heads_down_runs WHERE status = 'active'",
        )
        .bind(minutes)
        .execute(db)
        .await
        .unwrap();
    }

    async fn item_statuses(db: &PgPool) -> Vec<String> {
        sqlx::query_scalar("SELECT status::text FROM attention_items")
            .fetch_all(db)
            .await
            .unwrap()
    }

    async fn which_repo(db: &PgPool) -> HeadsDownQuestion {
        ask_user(db, &QuestionInput::question("Which repo?"), None)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn turns_heads_down_mode_on_and_off() {
        let api = Api::new().await;
        let (status, _) = post(&api, "/start", Some(json!({ "focus": "ship billing" }))).await;
        assert_eq!(status, StatusCode::OK);
        let run = &get(&api, "").await["run"];
        assert_eq!(run["focus"], "ship billing");
        assert_eq!(run["status"], "active");

        which_repo(api.db()).await;
        post(&api, "/stop", None).await;
        assert_eq!(get(&api, "").await["run"], Value::Null);
        // Nothing is left in the bell asking for an answer no pass will read.
        assert_eq!(get(&api, "/questions").await, json!([]));
        assert_eq!(item_statuses(api.db()).await, ["resolved"]);
    }

    #[tokio::test]
    async fn totals_what_todays_passes_used_and_what_it_cost_where_prices_are_known() {
        let api = Api::new().await;
        let db = api.db();
        let run = start_run(db, None, StopAtChange::Keep).await.unwrap();
        assert_eq!(get(&api, "").await["usageToday"], Value::Null);
        let pass_using = async |model: &str| {
            let session = create_session(db, None, true).await.unwrap().id;
            let pass = start_pass(db, run.id, session, &[]).await.unwrap();
            sqlx::query(
                "INSERT INTO chat_turn_usage
                     (session_id, model, steps, input_tokens, output_tokens, cache_read_tokens,
                      cache_write_tokens, tools_offered)
                 VALUES ($1, $2, 1, 1000000, 0, 0, 0, 5)",
            )
            .bind(session)
            .bind(model)
            .execute(db)
            .await
            .unwrap();
            pass.id
        };
        let yesterday = pass_using("claude-opus-5-5").await;
        sqlx::query(
            "UPDATE heads_down_passes SET started_at = now() - interval '2 days' WHERE id = $1",
        )
        .bind(yesterday)
        .execute(db)
        .await
        .unwrap();
        pass_using("claude-opus-5-5").await;
        let today = get(&api, "").await["usageToday"].clone();
        assert_eq!(today["inputTokens"], 1_000_000);
        assert_eq!(today["costUsd"], 4.0);

        // With no price for one model, the cost of the rest would mislead.
        pass_using("qwen3:32b").await;
        let today = get(&api, "").await["usageToday"].clone();
        assert_eq!(today["inputTokens"], 2_000_000);
        assert_eq!(today["costUsd"], Value::Null);
    }

    /// A finished pass that made these calls, given as (tool, status, result).
    async fn seed_pass_with_calls(
        db: &PgPool,
        run: uuid::Uuid,
        calls: &[(&str, &str, &str)],
        error: Option<&str>,
    ) -> uuid::Uuid {
        let session = create_session(db, None, true).await.unwrap().id;
        let pass = start_pass(db, run, session, &[]).await.unwrap();
        sqlx::query("UPDATE heads_down_passes SET finished_at = now(), error = $2 WHERE id = $1")
            .bind(pass.id)
            .bind(error)
            .execute(db)
            .await
            .unwrap();
        // Cut off, as long arguments are.
        let calls: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(i, (name, status, result))| {
                json!({ "id": i.to_string(), "name": name, "status": status, "result": result,
                        "args": "{\"id\":\"1\",\"note\":\"Shipped…" })
            })
            .collect();
        // A pass whose model never answered leaves no transcript.
        if calls.is_empty() {
            return session;
        }
        sqlx::query(
            "INSERT INTO chat_messages (session_id, role, content, tool_calls)
             VALUES ($1, 'assistant', 'Done.', $2)",
        )
        .bind(session)
        .bind(json!(calls))
        .execute(db)
        .await
        .unwrap();
        session
    }

    async fn record_use(db: &PgPool, session: uuid::Uuid, tokens: i64) {
        sqlx::query(
            "INSERT INTO chat_turn_usage
                 (session_id, model, steps, input_tokens, output_tokens, cache_read_tokens,
                  cache_write_tokens, tools_offered)
             VALUES ($1, 'qwen3:32b', 1, $2, 0, 0, 0, 5)",
        )
        .bind(session)
        .bind(tokens)
        .execute(db)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn the_scorecard_tells_what_passes_did_from_their_transcripts() {
        let api = Api::new().await;
        let db = api.db();
        let run = start_run(db, None, StopAtChange::Keep).await.unwrap().id;
        let held = json!({
            "ok": false,
            "message": "Not announced: the PR has open review feedback, so the merge won't run yet. If the merging rules let the merge go ahead, make the merge call: it is checked then, and goes to the PR's workspace or the user.",
        });
        // Cut off, as long results are.
        let held = format!("{}…", &held.to_string()[..100]);
        let refused = json!({ "ok": false, "error": "That name is taken." }).to_string();
        let looked = seed_pass_with_calls(
            db,
            run,
            &[
                ("list_tasks", "ok", "[]"),
                ("recall", "ok", "[]"),
                (
                    "create_task",
                    "error",
                    "Invalid input for tool: missing title",
                ),
                // Refused, or a question the user already has.
                ("mcp:slack:post_message", "denied", "Not run"),
                ("ask_user", "ok", "{}"),
                ("announce_merge", "ok", &held),
                ("create_routine", "ok", &refused),
                ("finish_pass", "ok", "{}"),
            ],
            None,
        )
        .await;
        let asked = seed_pass_with_calls(
            db,
            run,
            &[("mcp:slack:post_message", "denied", "Not run")],
            None,
        )
        .await;
        ask_question(
            db,
            &approval("mcp:slack:post_message", json!({ "text": "hi" })),
        )
        .await
        .unwrap();
        sqlx::query("UPDATE heads_down_passes SET finished_at = now() WHERE chat_session_id = $1")
            .bind(asked)
            .execute(db)
            .await
            .unwrap();
        let closed = r#"{"id":"1","priority":"normal","status":"done"}"#;
        let closing =
            seed_pass_with_calls(db, run, &[("update_work_stream", "ok", closed)], None).await;
        let overloaded =
            seed_pass_with_calls(db, run, &[("list_tasks", "ok", "[]")], Some("Overloaded")).await;
        seed_pass_with_calls(db, run, &[], Some("No such model")).await;
        let stopped = seed_pass_with_calls(db, run, &[], None).await;
        sqlx::query(
            "UPDATE heads_down_passes SET sleep_reason = 'stopped by you' WHERE chat_session_id = $1",
        )
        .bind(stopped)
        .execute(db)
        .await
        .unwrap();
        let old = seed_pass_with_calls(db, run, &[], None).await;
        sqlx::query(
            "UPDATE heads_down_passes SET started_at = now() - interval '60 days'
             WHERE chat_session_id = $1",
        )
        .bind(old)
        .execute(db)
        .await
        .unwrap();
        for status in [WorkStreamStatus::Done, WorkStreamStatus::Dropped] {
            let stream = create_stream(db, CreateStreamInput::new("ship billing"))
                .await
                .unwrap();
            let patch = UpdateStreamInput {
                status: Some(status),
                ..Default::default()
            };
            update_stream(db, stream.id, patch, UpdateOptions::default())
                .await
                .unwrap();
        }

        record_use(db, looked, 1000).await;
        let card = get(&api, "/scorecard").await;
        let weeks = card["weeks"].as_array().unwrap();
        assert_eq!(weeks.len(), 4);
        assert_eq!(weeks[0]["passes"], 0);
        let week = &weeks[3];
        assert_eq!(week["passes"], 6);
        assert_eq!(week["failedPasses"], 2);
        assert_eq!(week["idlePasses"], 1);
        assert_eq!(week["calls"], 11);
        assert_eq!(week["invalidCalls"], 1);
        assert_eq!(week["streamsClosed"], 1);
        // Nothing says what the pass that asked used, so the week has no total.
        assert_eq!(week["tokens"], Value::Null);
        record_use(db, asked, 500).await;
        record_use(db, closing, 0).await;
        // The failed pass called a tool, so its model used something. The one
        // that failed before its model answered used nothing.
        let tokens = async || get(&api, "/scorecard").await["weeks"][3]["tokens"].clone();
        assert_eq!(tokens().await, Value::Null);
        record_use(db, overloaded, 200).await;
        assert_eq!(tokens().await, 1700);
    }

    #[tokio::test]
    async fn the_scorecard_puts_old_rows_in_their_week_and_leaves_out_older_ones() {
        let api = Api::new().await;
        let db = api.db();
        let run = start_run(db, None, StopAtChange::Keep).await.unwrap().id;
        for (days, action) in [
            (7, "mcp:slack:post_message"),
            (60, "mcp:slack:add_reaction"),
        ] {
            let session = seed_pass_with_calls(db, run, &[("list_tasks", "ok", "[]")], None).await;
            let input = QuestionInput {
                decision_review: Some(ToolReviewOutcome {
                    decision: ReviewDecision::Approve,
                    reason: "fits".into(),
                }),
                ..approval(action, json!({ "text": "hi" }))
            };
            let question = ask_question(db, &input).await.unwrap().id;
            answer(db, question, choice("deny")).await.unwrap();
            let stream = create_stream(db, CreateStreamInput::new("ship billing"))
                .await
                .unwrap()
                .id;
            let patch = UpdateStreamInput {
                status: Some(WorkStreamStatus::Done),
                ..Default::default()
            };
            update_stream(db, stream, patch, UpdateOptions::default())
                .await
                .unwrap();
            for (sql, id) in [
                (
                    "UPDATE heads_down_passes SET started_at = started_at - make_interval(days => $2),
                         finished_at = finished_at - make_interval(days => $2)
                     WHERE chat_session_id = $1",
                    session,
                ),
                (
                    "UPDATE heads_down_questions SET created_at = created_at - make_interval(days => $2),
                         answered_at = answered_at - make_interval(days => $2)
                     WHERE id = $1",
                    question,
                ),
                (
                    "UPDATE work_streams SET closed_at = closed_at - make_interval(days => $2)
                     WHERE id = $1",
                    stream,
                ),
            ] {
                let moved = sqlx::query(sql).bind(id).bind(days).execute(db).await;
                assert_eq!(moved.unwrap().rows_affected(), 1);
            }
        }

        let card = get(&api, "/scorecard").await;
        for (i, week) in card["weeks"].as_array().unwrap().iter().enumerate() {
            let expected = i32::from(i == 2);
            for count in [
                "passes",
                "calls",
                "questions",
                "answers",
                "modelApproved",
                "modelApprovedAnswered",
                "modelApprovedDenied",
                "streamsClosed",
            ] {
                assert_eq!(week[count], expected, "{count} in week {i}");
            }
        }
        let none = json!({ "answered": 0, "denied": 0 });
        assert_eq!(
            card["tools"],
            json!([{
                "tool": "mcp:slack:post_message",
                "weeks": [none, none, { "answered": 1, "denied": 1 }, none],
            }])
        );
    }

    #[tokio::test]
    async fn the_scorecard_counts_a_pass_cut_off_by_a_crash_as_failed() {
        let api = Api::new().await;
        let db = api.db();
        let run = start_run(db, None, StopAtChange::Keep).await.unwrap().id;
        let unfinished = async || {
            let session = create_session(db, None, true).await.unwrap().id;
            start_pass(db, run, session, &[]).await.unwrap();
        };
        let counts = async || {
            let week = get(&api, "/scorecard").await["weeks"][3].clone();
            (week["passes"].clone(), week["failedPasses"].clone())
        };
        claim_job(db, PASS_LEASE_NAME, DEFAULT_LEASE).await.unwrap();
        unfinished().await;
        assert_eq!(counts().await, (json!(0), json!(0)), "still running");
        unfinished().await;
        assert_eq!(counts().await, (json!(1), json!(1)), "another has started");
        sqlx::query("UPDATE job_runs SET lease_until = now() - interval '1 minute'")
            .execute(db)
            .await
            .unwrap();
        assert_eq!(counts().await, (json!(2), json!(2)), "its lease ran out");
    }

    #[tokio::test]
    async fn the_scorecard_sets_the_decision_models_approvals_beside_the_users_answers() {
        let api = Api::new().await;
        let db = api.db();
        let calls = [
            (Some(ReviewDecision::Approve), Some("deny")),
            (Some(ReviewDecision::Approve), Some("approve")),
            (Some(ReviewDecision::Approve), None),
            (Some(ReviewDecision::Ask), Some("deny")),
            (Some(ReviewDecision::NoAnswer), Some("deny")),
            (None, Some("deny")),
        ];
        for (i, (verdict, reply)) in calls.into_iter().enumerate() {
            let input = QuestionInput {
                decision_review: verdict.map(|decision| ToolReviewOutcome {
                    decision,
                    reason: "fits".into(),
                }),
                ..approval("mcp:slack:post_message", json!({ "text": i }))
            };
            let question = ask_question(db, &input).await.unwrap();
            if let Some(reply) = reply {
                answer(db, question.id, choice(reply)).await.unwrap();
            }
        }
        let week = get(&api, "/scorecard").await["weeks"][3].clone();
        assert_eq!(week["modelApproved"], 3);
        assert_eq!(week["modelAsked"], 1);
        assert_eq!(week["modelApprovedAnswered"], 2);
        assert_eq!(week["modelApprovedDenied"], 1);
    }

    #[tokio::test]
    async fn the_scorecard_counts_only_the_users_own_answers() {
        let api = Api::new().await;
        let db = api.db();
        let post = || approval("mcp:slack:post_message", json!({ "text": "hi" }));
        for reply in ["deny", "approve"] {
            let question = ask_question(db, &post()).await.unwrap();
            sqlx::query(
                "UPDATE heads_down_questions SET created_at = created_at - interval '10 seconds'
                 WHERE id = $1",
            )
            .bind(question.id)
            .execute(db)
            .await
            .unwrap();
            answer(db, question.id, choice(reply)).await.unwrap();
        }
        ask_question(
            db,
            &approval("mcp:slack:post_message", json!({ "text": "bye" })),
        )
        .await
        .unwrap();
        record_auto_approval(
            db,
            &AutoApprovalInput {
                action: "mcp:slack:post_message".into(),
                args: json!({ "text": "hi" }),
                question: "Heads-down mode wants to run it.".into(),
                situation: String::new(),
                reason: "fits".into(),
            },
        )
        .await
        .unwrap();

        let card = get(&api, "/scorecard").await;
        let week = &card["weeks"][3];
        assert_eq!(week["questions"], 3);
        assert_eq!(week["repeatQuestions"], 1);
        assert_eq!(week["answers"], 2);
        let median = week["medianAnswerSeconds"].as_f64().unwrap();
        assert!((10.0..60.0).contains(&median), "{median}");
        let none = json!({ "answered": 0, "denied": 0 });
        assert_eq!(
            card["tools"],
            json!([{
                "tool": "mcp:slack:post_message",
                "weeks": [none, none, none, { "answered": 2, "denied": 1 }],
            }])
        );
    }

    #[tokio::test]
    async fn pauses_and_resumes_without_dropping_the_questions_it_asked() {
        let api = Api::new().await;
        assert_eq!(post(&api, "/pause", None).await.0, StatusCode::CONFLICT);
        post(&api, "/start", Some(json!({}))).await;
        which_repo(api.db()).await;
        seed_finished_pass(api.db(), 30).await;
        assert!(get(&api, "").await["nextPassAt"].is_string());
        assert_eq!(post(&api, "/resume", None).await.0, StatusCode::CONFLICT);

        assert_eq!(post(&api, "/pause", None).await.0, StatusCode::OK);
        // No pass is due while paused.
        let status = get(&api, "").await;
        assert_eq!(status["run"]["status"], "active");
        assert_eq!(status["nextPassAt"], Value::Null);
        assert!(!status["run"]["pausedAt"].is_null());
        let questions = get(&api, "/questions").await;
        assert_eq!(questions[0]["question"], "Which repo?");
        assert_eq!(questions.as_array().unwrap().len(), 1);

        assert_eq!(post(&api, "/resume", None).await.0, StatusCode::OK);
        assert_eq!(get(&api, "").await["run"]["pausedAt"], Value::Null);
    }

    #[tokio::test]
    async fn wakes_the_loop_on_request_only_when_a_pass_could_start() {
        let api = Api::new().await;
        let wakes = Arc::new(AtomicUsize::new(0));
        let count = wakes.clone();
        api.state
            .heads_down
            .set_wake_handler(Some(Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            })));
        assert_eq!(post(&api, "/wake", None).await.0, StatusCode::CONFLICT);
        assert_eq!(wakes.load(Ordering::SeqCst), 0);

        post(&api, "/start", Some(json!({}))).await;
        wakes.store(0, Ordering::SeqCst);
        assert_eq!(post(&api, "/wake", None).await.0, StatusCode::OK);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        post(&api, "/pause", None).await;
        wakes.store(0, Ordering::SeqCst);
        assert_eq!(post(&api, "/wake", None).await.0, StatusCode::CONFLICT);
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
        post(&api, "/resume", None).await;

        claim_job(api.db(), PASS_LEASE_NAME, DEFAULT_LEASE)
            .await
            .unwrap();
        wakes.store(0, Ordering::SeqCst);
        assert_eq!(post(&api, "/wake", None).await.0, StatusCode::CONFLICT);
        assert_eq!(wakes.load(Ordering::SeqCst), 0);

        seed_finished_pass(api.db(), 30).await;
        let limit = with(&valid(), json!({ "maxPassesPerDay": 1 }));
        assert_eq!(put_config(&api, limit).await, StatusCode::OK);
        wakes.store(0, Ordering::SeqCst);
        assert_eq!(post(&api, "/wake", None).await.0, StatusCode::CONFLICT);
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn shows_no_next_pass_when_the_run_stops_before_it() {
        let api = Api::new().await;
        let stop_at = iso(Utc::now() + Duration::minutes(10));
        post(&api, "/start", Some(json!({ "stopAt": stop_at }))).await;
        seed_finished_pass(api.db(), 30).await;
        assert_eq!(get(&api, "").await["nextPassAt"], Value::Null);
    }

    #[tokio::test]
    async fn looks_again_sooner_for_a_wake_up_but_never_under_the_shortest_sleep() {
        let api = Api::new().await;
        post(&api, "/start", Some(json!({}))).await;
        seed_finished_pass(api.db(), 120).await;
        let minutes_away = || async {
            let next = get(&api, "").await["nextPassAt"]
                .as_str()
                .unwrap()
                .to_owned();
            let next = chrono::DateTime::parse_from_rfc3339(&next).unwrap();
            (next.to_utc() - Utc::now()).num_seconds() as f64 / 60.0
        };
        assert!(minutes_away().await > 115.0);
        let session = create_session(api.db(), None, false).await.unwrap();
        let wake = |delay: i32| {
            sqlx::query(
                "INSERT INTO chat_scheduled_tasks (session_id, title, prompt, wakes_pass, due_at)
                 VALUES ($1, 'Check the deploy', 'look', true, now() + $2 * interval '1 minute')",
            )
            .bind(session.id)
            .bind(delay)
            .execute(api.db())
        };
        // Due after the sleep ends, so it moves nothing.
        wake(300).await.unwrap();
        assert!((115.0..121.0).contains(&minutes_away().await));
        wake(60).await.unwrap();
        let next = minutes_away().await;
        assert!((55.0..61.0).contains(&next), "{next}");
        let shortest = HeadsDownConfig::default().min_sleep_minutes as f64;
        wake(-5).await.unwrap();
        let next = minutes_away().await;
        assert!((shortest - 1.0..=shortest).contains(&next), "{next}");
    }

    #[tokio::test]
    async fn sets_and_clears_the_stop_time_and_refuses_one_already_passed() {
        let api = Api::new().await;
        let later = iso(Utc::now() + Duration::hours(1));
        let earlier = iso(Utc::now() - Duration::minutes(1));
        assert_eq!(
            put(&api, "/stop-at", json!({ "stopAt": later })).await.0,
            StatusCode::CONFLICT
        );

        let start = |stop_at: &str| json!({ "stopAt": stop_at });
        assert_eq!(
            post(&api, "/start", Some(start(&earlier))).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            post(&api, "/start", Some(start("7pm"))).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            post(&api, "/start", Some(start(&later))).await.0,
            StatusCode::OK
        );
        assert_eq!(get(&api, "").await["run"]["stopAt"], later.as_str());
        assert_eq!(
            put(&api, "/stop-at", json!({ "stopAt": earlier })).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            put(&api, "/stop-at", json!({ "stopAt": null })).await.0,
            StatusCode::OK
        );
        assert_eq!(get(&api, "").await["run"]["stopAt"], Value::Null);
        // A local time is its next occurrence.
        assert_eq!(
            put(&api, "/stop-at", json!({ "stopAt": "23:59" })).await.0,
            StatusCode::OK
        );
        let stop_at: chrono::DateTime<Utc> = get(&api, "").await["run"]["stopAt"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(stop_at > Utc::now());
    }

    #[tokio::test]
    async fn takes_a_message_for_the_next_pass_and_refuses_an_empty_one() {
        let api = Api::new().await;
        let body = |text: &str| Some(json!({ "body": text }));
        assert_eq!(
            post(&api, "/messages", body("Send Alex the PR link"))
                .await
                .0,
            StatusCode::CREATED
        );
        assert_eq!(
            post(&api, "/messages", body("  ")).await.0,
            StatusCode::BAD_REQUEST
        );
        let messages = get(&api, "/messages").await;
        assert_eq!(messages.as_array().unwrap().len(), 1);
        assert_eq!(messages[0]["body"], "Send Alex the PR link");
        assert_eq!(messages[0]["seenAt"], Value::Null);
    }

    async fn seed_stream(api: &Api, paused: bool) -> uuid::Uuid {
        sqlx::query_scalar(
            "INSERT INTO work_streams (title, paused_at)
             VALUES ('Ship billing', CASE WHEN $1 THEN now() END) RETURNING id",
        )
        .bind(paused)
        .fetch_one(api.db())
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn shows_a_comment_on_its_stream_and_not_among_the_runs_messages() {
        let api = Api::new().await;
        let stream = seed_stream(&api, false).await;
        let (status, comment) = post(
            &api,
            "/messages",
            Some(json!({ "body": " Ask Sam ", "streamId": stream })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(comment["body"], "Ask Sam");
        assert_eq!(get(&api, "/messages").await, json!([]));
        let streams = api.get("/api/work-streams").await.1;
        assert_eq!(streams[0]["comments"], json!([comment]));

        for (stream, expected) in [
            (json!(uuid::Uuid::new_v4()), StatusCode::NOT_FOUND),
            (json!("nope"), StatusCode::BAD_REQUEST),
        ] {
            let body = json!({ "body": "hi", "streamId": stream });
            assert_eq!(post(&api, "/messages", Some(body)).await.0, expected);
        }
    }

    #[tokio::test]
    async fn drops_unread_comments_when_the_user_closes_the_stream() {
        let api = Api::new().await;
        let db = api.db();
        let stream = seed_stream(&api, false).await;
        add_stream_comment(db, stream, "read").await.unwrap();
        claim_stream_comments(db, 20).await.unwrap();
        add_stream_comment(db, stream, "unread").await.unwrap();
        let path = format!("/api/work-streams/{stream}");
        api.call("PATCH", &path, Some(json!({ "priority": "low" })))
            .await;
        assert_eq!(bodies(db, stream).await, ["unread", "read"]);
        api.call("PATCH", &path, Some(json!({ "status": "dropped" })))
            .await;
        assert_eq!(bodies(db, stream).await, ["read"]);
    }

    async fn bodies(db: &PgPool, stream: uuid::Uuid) -> Vec<String> {
        let mut shown = comments_by_stream(db, &[stream], 10).await.unwrap();
        let comments = shown.remove(&stream).unwrap_or_default();
        comments.into_iter().map(|c| c.body).collect()
    }

    /// A comment `minute` minutes into the hour.
    async fn comment_at(db: &PgPool, stream: uuid::Uuid, body: &str, minute: i32, read: bool) {
        sqlx::query(
            "INSERT INTO heads_down_messages (body, stream_id, created_at, seen_at)
             VALUES ($1, $2, date_trunc('hour', now()) + make_interval(mins => $3),
                     CASE WHEN $4 THEN now() END)",
        )
        .bind(body)
        .bind(stream)
        .bind(minute)
        .bind(read)
        .execute(db)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn limits_comments_per_stream_and_never_hides_an_unread_one() {
        let api = Api::new().await;
        let db = api.db();
        let busy = seed_stream(&api, false).await;
        let quiet = seed_stream(&api, false).await;
        comment_at(db, quiet, "quiet", 0, true).await;
        comment_at(db, busy, "old unread", 1, false).await;
        comment_at(db, busy, "old read", 2, true).await;
        comment_at(db, busy, "new read", 3, true).await;

        let shown = comments_by_stream(db, &[busy, quiet], 1).await.unwrap();
        let bodies: Vec<_> = shown[&busy].iter().map(|c| c.body.as_str()).collect();
        assert_eq!(bodies, ["new read", "old unread"]);
        assert_eq!(shown[&quiet].len(), 1);

        let earlier = earlier_stream_comments(db, 1).await.unwrap();
        let bodies: Vec<_> = earlier.iter().map(|c| c.message.body.as_str()).collect();
        assert_eq!(bodies, ["new read", "quiet"]);
    }

    #[tokio::test]
    async fn claims_the_oldest_comments_first_and_leaves_the_rest_unread() {
        let api = Api::new().await;
        let db = api.db();
        let stream = seed_stream(&api, false).await;
        for (minute, body) in [(3, "third"), (1, "first"), (2, "second")] {
            comment_at(db, stream, body, minute, false).await;
        }
        for expected in [vec!["first", "second"], vec!["third"], vec![]] {
            let claimed = claim_stream_comments(db, 2).await.unwrap();
            let bodies: Vec<_> = claimed.iter().map(|c| c.message.body.as_str()).collect();
            assert_eq!(bodies, expected);
        }
    }

    /// Auto-approval judges a call against the messages these two return.
    #[tokio::test]
    async fn keeps_comments_out_of_what_auto_approval_reads() {
        let api = Api::new().await;
        let db = api.db();
        let stream = seed_stream(&api, false).await;
        comment_at(db, stream, "merge it", 1, true).await;
        comment_at(db, stream, "merge it", 2, false).await;
        assert!(unseen_messages(db, 20).await.unwrap().is_empty());
        let since = Utc::now() - Duration::days(1);
        assert!(earlier_messages(db, since, 20).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn wakes_for_a_comment_unless_its_stream_is_paused() {
        let api = Api::new().await;
        let wakes = Arc::new(AtomicUsize::new(0));
        let counted = wakes.clone();
        api.state
            .heads_down
            .set_wake_handler(Some(Arc::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
            })));
        for (paused, expected) in [(true, 0), (false, 1)] {
            let stream = seed_stream(&api, paused).await;
            let body = json!({ "body": "Ask Sam", "streamId": stream });
            post(&api, "/messages", Some(body)).await;
            assert_eq!(wakes.load(Ordering::SeqCst), expected, "paused: {paused}");
        }
    }

    #[tokio::test]
    async fn deletes_a_comment_only_until_a_pass_reads_it() {
        let api = Api::new().await;
        let db = api.db();
        let stream = seed_stream(&api, false).await;
        let unread = add_stream_comment(db, stream, "one").await.unwrap();
        let path = format!("{BASE}/messages/{}", unread.id);
        assert_eq!(api.call("DELETE", &path, None).await.0, StatusCode::OK);
        assert_eq!(
            api.call("DELETE", &path, None).await.0,
            StatusCode::NOT_FOUND
        );

        let read = add_stream_comment(db, stream, "two").await.unwrap();
        claim_stream_comments(db, 20).await.unwrap();
        let path = format!("{BASE}/messages/{}", read.id);
        assert_eq!(
            api.call("DELETE", &path, None).await.0,
            StatusCode::CONFLICT
        );

        let for_the_run = add_message(db, "keep going").await.unwrap();
        let path = format!("{BASE}/messages/{}", for_the_run.id);
        assert_eq!(
            api.call("DELETE", &path, None).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(get(&api, "/messages").await.as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn answers_a_question_once_and_clears_it_from_the_attention_bell() {
        let api = Api::new().await;
        let question = ask_user(
            api.db(),
            &QuestionInput {
                options: vec!["#billing-reviews".into()],
                ..QuestionInput::question("Where should I ask for review?")
            },
            None,
        )
        .await
        .unwrap();
        let path = format!("/questions/{}/answer", question.id);
        let body = json!({ "choice": "#billing-reviews" });
        assert_eq!(
            post(&api, &path, Some(body.clone())).await.0,
            StatusCode::OK
        );
        assert_eq!(post(&api, &path, Some(body)).await.0, StatusCode::CONFLICT);
        assert_eq!(get(&api, "/questions").await, json!([]));
        let items: Vec<(String, Value)> =
            sqlx::query_as("SELECT status::text, nav_target FROM attention_items")
                .fetch_all(api.db())
                .await
                .unwrap();
        assert_eq!(
            items,
            [("resolved".to_string(), json!({ "type": "heads-down" }))]
        );
    }

    /// The user can stop heads-down mode, or answer, just as the item is written.
    #[tokio::test]
    async fn leaves_nothing_in_the_bell_for_a_question_that_closed_as_it_was_raised() {
        let api = Api::new().await;
        sqlx::raw_sql(
            "CREATE FUNCTION close_question() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
                 UPDATE heads_down_questions SET status = 'dismissed', dismissed_at = now();
                 RETURN NEW;
             END $$;
             CREATE TRIGGER close_question BEFORE INSERT ON attention_items
                 FOR EACH ROW EXECUTE FUNCTION close_question();",
        )
        .execute(api.db())
        .await
        .unwrap();
        ask_user(api.db(), &QuestionInput::question("Which repo?"), None)
            .await
            .unwrap();
        let statuses: Vec<String> = sqlx::query_scalar("SELECT status::text FROM attention_items")
            .fetch_all(api.db())
            .await
            .unwrap();
        assert_eq!(statuses, ["resolved"]);
    }

    #[tokio::test]
    async fn takes_an_answer_while_embeddings_are_down() {
        let api = Api::new().await;
        let db = api.db();
        break_embeddings(&api).await;
        let wakes = Arc::new(AtomicUsize::new(0));
        let counted = wakes.clone();
        api.state
            .heads_down
            .set_wake_handler(Some(Arc::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
            })));
        let question = which_repo(db).await;

        let path = format!("/questions/{}/answer", question.id);
        let (status, answered) = post(&api, &path, Some(json!({ "choice": "api" }))).await;
        assert_eq!(status, StatusCode::OK, "{answered}");
        assert_eq!(item_statuses(db).await, ["resolved"]);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn remembers_an_answer_once_embeddings_are_back() {
        let api = Api::new().await;
        let db = api.db();
        break_embeddings(&api).await;
        let question = which_repo(db).await;
        answer(db, question.id, choice("api")).await.unwrap();
        save_due_decisions(&api.state).await;
        assert!(decision_memories(db).await.is_empty());

        delete_embeddings_config(&api.state.settings).await.unwrap();
        sqlx::query("UPDATE heads_down_questions SET decision_due_at = now()")
            .execute(db)
            .await
            .unwrap();
        save_due_decisions(&api.state).await;
        assert_eq!(decision_memories(db).await.len(), 1);
    }

    async fn break_embeddings(api: &Api) {
        upsert_embeddings_config(
            &api.state.settings,
            EmbeddingsConfig {
                base_url: "http://127.0.0.1:9".into(),
                model: "wrong-size".into(),
                api_kind: "openai".into(),
                dimensions: 1,
                header_names: vec![],
                extra: Default::default(),
            },
        )
        .await
        .unwrap();
    }

    mod routines {
        use std::path::PathBuf;

        use yarvis_server::features::heads_down::routines::Routines;
        use yarvis_server::features::heads_down::service::start_run;

        use super::*;

        fn with_routines_dir(api: &mut Api) -> PathBuf {
            let dir = tempfile::Builder::new()
                .prefix("heads-down-routines-")
                .tempdir()
                .unwrap()
                .keep();
            api.state.heads_down.routines = Routines::with_dir(dir.clone());
            dir
        }

        fn named<'a>(body: &'a Value, name: &str) -> Option<&'a Value> {
            body["routines"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["name"] == name)
        }

        #[tokio::test]
        async fn lists_the_routines_with_when_each_was_last_done_and_reloads_the_files() {
            let mut api = Api::new().await;
            let dir = with_routines_dir(&mut api);
            let db = api.db().clone();
            // Two runs' worth of passes: the latest one that did it counts, even
            // from a run that has since stopped, and an empty list counts for nothing.
            let earlier = start_run(&db, None, StopAtChange::Keep).await.unwrap();
            stop_run(&db).await.unwrap();
            let current = start_run(&db, None, StopAtChange::Keep).await.unwrap();
            // Relative to now: history only reaches back as far as the longest cadence.
            let hours_ago = |h: f64| Utc::now() - Duration::milliseconds((h * 3_600_000.0) as i64);
            let done_last = hours_ago(1.0).trunc_subsecs_micros();
            sqlx::query(
                "INSERT INTO heads_down_passes (run_id, started_at, routines_done)
                 VALUES ($1, $3, '[\"meeting-alarms\"]'), ($2, $4, '[\"meeting-alarms\"]'),
                        ($1, $5, '[]')",
            )
            .bind(current.id)
            .bind(earlier.id)
            .bind(hours_ago(4.0))
            .bind(done_last)
            .bind(hours_ago(0.5))
            .execute(&db)
            .await
            .unwrap();

            let body = get(&api, "/routines").await;
            assert_eq!(body["problems"], json!([]));
            assert_eq!(body["userDir"], json!(dir));
            let alarms = named(&body, "meeting-alarms").unwrap();
            assert!(alarms["description"].is_string());
            assert!(alarms["body"].as_str().unwrap().contains("alarm"));
            let mut alarms = alarms.clone();
            alarms["description"] = json!("");
            alarms["body"] = json!("");
            assert_eq!(
                alarms,
                json!({
                    "name": "meeting-alarms",
                    "description": "",
                    "everyMinutes": 180,
                    "workingHoursOnly": false,
                    "nightShift": "run",
                    "enabled": true,
                    "enabledByDefault": true,
                    "switchedTo": null,
                    "once": false,
                    "source": "builtin",
                    "path": null,
                    "tools": [],
                    "config": {},
                    "body": "",
                    "lastDoneAt": iso(done_last),
                    "nextPass": false,
                    "queued": false,
                    "dueAt": iso(done_last + Duration::minutes(180)),
                    "heldBy": null,
                })
            );
            let notes = named(&body, "meeting-notes").unwrap();
            assert_eq!(notes["enabled"], false);
            assert_eq!(notes["lastDoneAt"], Value::Null);
            assert_eq!(notes["heldBy"], "off");
            assert_eq!(notes["dueAt"], Value::Null);

            std::fs::write(
                dir.join("standup.md"),
                "---\nname: standup\ndescription: Standup notes\nevery: 1d\ntools: [post_message]\nconfig:\n  channel: eng\n---\n\nWrite them.\n",
            )
            .unwrap();
            std::fs::write(dir.join("broken.md"), "no frontmatter").unwrap();
            // Served from the cache until reloaded.
            assert!(named(&get(&api, "/routines").await, "standup").is_none());
            let (_, reloaded) = post(&api, "/routines/reload", None).await;
            let standup = named(&reloaded, "standup").unwrap();
            assert_eq!(standup["source"], "user");
            assert_eq!(standup["everyMinutes"], 24 * 60);
            assert_eq!(standup["tools"], json!(["post_message"]));
            assert_eq!(standup["config"], json!({ "channel": "eng" }));
            assert_eq!(standup["path"], json!(dir.join("standup.md")));
            let problems: Vec<&Value> = reloaded["problems"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| &p["path"])
                .collect();
            assert_eq!(problems, [&json!(dir.join("broken.md"))]);
        }

        #[tokio::test]
        async fn adds_a_routine_turns_routines_on_and_off_and_deletes_the_users_own() {
            let mut api = Api::new().await;
            let dir = with_routines_dir(&mut api);
            let (status, created) = post(
                &api,
                "/routines",
                Some(json!({
                    "name": "check-release",
                    "description": "Checks the release channel",
                    "once": true,
                    "body": "Look at the release channel and tell me what shipped.",
                })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
            let routine = named(&created, "check-release").unwrap();
            assert_eq!(routine["once"], true);
            assert_eq!(routine["source"], "user");
            assert_eq!(routine["nextPass"], true);
            assert_eq!(routine["path"], json!(dir.join("check-release.md")));
            // Neither a cadence nor a one-off: refused before anything is written.
            let no_cadence = post(
                &api,
                "/routines",
                Some(json!({ "name": "x", "description": "x", "body": "x" })),
            )
            .await;
            assert_eq!(no_cadence.0, StatusCode::BAD_REQUEST);
            // A name in use needs replace.
            let taken = post(
                &api,
                "/routines",
                Some(json!({ "name": "check-release", "description": "again", "every": "1d", "body": "x" })),
            )
            .await;
            assert_eq!(taken.0, StatusCode::BAD_REQUEST);

            // A switch in the settings: the shipped routine stays shipped, and no file is written.
            let (status, on) = put(
                &api,
                "/routines/review-prep/enabled",
                json!({ "enabled": true }),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let prep = named(&on, "review-prep").unwrap();
            assert_eq!(
                (
                    &prep["enabled"],
                    &prep["enabledByDefault"],
                    &prep["switchedTo"],
                    &prep["source"]
                ),
                (&json!(true), &json!(false), &json!(true), &json!("builtin"))
            );
            let files: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(files, ["check-release.md"]);
            assert_eq!(
                get(&api, "/config").await["routines"],
                json!({ "review-prep": true })
            );

            // Deleting the user's file leaves its switch alone.
            put(
                &api,
                "/routines/check-release/enabled",
                json!({ "enabled": false }),
            )
            .await;
            let (_, deleted) = api
                .call("DELETE", &format!("{BASE}/routines/check-release"), None)
                .await;
            assert!(named(&deleted, "check-release").is_none());
            for name in ["review-prep", "meeting-alarms", "nope"] {
                let (status, _) = api
                    .call("DELETE", &format!("{BASE}/routines/{name}"), None)
                    .await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
            }
            let unknown = put(&api, "/routines/nope/enabled", json!({ "enabled": true })).await;
            assert_eq!(
                unknown,
                (
                    StatusCode::BAD_REQUEST,
                    json!({ "error": "no routine named 'nope'" })
                )
            );
            let not_bool = put(
                &api,
                "/routines/review-prep/enabled",
                json!({ "enabled": "yes" }),
            )
            .await;
            assert_eq!(not_bool.0, StatusCode::BAD_REQUEST);
        }
    }

    mod clearing {
        use yarvis_db::Timestamp;
        use yarvis_server::features::work_streams::service::{
            CreateStreamInput, WatchFields, create_stream,
        };
        use yarvis_server::features::work_streams::types::WorkStreamStatus;

        use super::*;

        async fn stream(db: &PgPool, input: CreateStreamInput) {
            create_stream(db, input).await.unwrap();
        }

        async fn stream_statuses(db: &PgPool) -> Vec<String> {
            sqlx::query_scalar("SELECT status::text FROM work_streams ORDER BY title")
                .fetch_all(db)
                .await
                .unwrap()
        }

        #[tokio::test]
        async fn clears_work_streams_messages_and_questions_while_heads_down_mode_is_off() {
            let api = Api::new().await;
            let db = api.db();
            stream(db, CreateStreamInput::new("Ship billing")).await;
            stream(
                db,
                CreateStreamInput {
                    status: Some(WorkStreamStatus::WaitingOnOthers),
                    ..CreateStreamInput::new("Chase review")
                },
            )
            .await;
            stream(
                db,
                CreateStreamInput {
                    status: Some(WorkStreamStatus::Done),
                    ..CreateStreamInput::new("Old fix")
                },
            )
            .await;
            stream(
                db,
                CreateStreamInput {
                    watch: Some(WatchFields {
                        condition: "billing shipped".into(),
                        every_minutes: 60,
                        expires_at: Timestamp(Utc::now() + Duration::milliseconds(100_000_000)),
                    }),
                    ..CreateStreamInput::new("Tell me when billing ships")
                },
            )
            .await;
            let watch: uuid::Uuid =
                sqlx::query_scalar("SELECT id FROM work_streams WHERE kind = 'watch'")
                    .fetch_one(db)
                    .await
                    .unwrap();
            add_stream_comment(db, watch, "ignore drafts")
                .await
                .unwrap();
            post(
                &api,
                "/messages",
                Some(json!({ "body": "watch #billing-intake" })),
            )
            .await;
            which_repo(db).await;

            let (status, body) = post(&api, "/clear", None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body, json!({ "droppedStreams": 2, "deletedMessages": 1 }));
            let kept = comments_by_stream(db, &[watch], 10).await.unwrap();
            assert_eq!(kept[&watch][0].body, "ignore drafts");

            // A watch is the user's request to hear about something, so it stays.
            assert_eq!(
                stream_statuses(db).await,
                ["dropped", "done", "dropped", "waiting-on-others"]
            );
            let unclosed: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM work_streams
                 WHERE status <> 'waiting-on-others' AND closed_at IS NULL",
            )
            .fetch_one(db)
            .await
            .unwrap();
            assert_eq!(unclosed, 0);
            assert_eq!(get(&api, "/messages").await, json!([]));
            assert_eq!(get(&api, "/questions").await, json!([]));
            assert_eq!(item_statuses(db).await, ["resolved"]);
            let closed: i64 =
                sqlx::query_scalar("SELECT count(*) FROM events WHERE type = 'work_stream.closed'")
                    .fetch_one(db)
                    .await
                    .unwrap();
            assert_eq!(closed, 2);
        }

        #[tokio::test]
        async fn clears_a_paused_runs_work_and_keeps_the_run() {
            let api = Api::new().await;
            stream(api.db(), CreateStreamInput::new("Ship billing")).await;
            post(&api, "/start", Some(json!({}))).await;
            post(&api, "/pause", None).await;
            assert_eq!(
                post(&api, "/clear", None).await.1,
                json!({ "droppedStreams": 1, "deletedMessages": 0 })
            );
            assert_eq!(get(&api, "").await["run"]["status"], "active");
        }

        #[tokio::test]
        async fn changes_nothing_while_a_run_is_going_or_a_pass_holds_the_lease() {
            let api = Api::new().await;
            let db = api.db();
            stream(db, CreateStreamInput::new("Ship billing")).await;
            post(
                &api,
                "/messages",
                Some(json!({ "body": "watch #billing-intake" })),
            )
            .await;

            post(&api, "/start", Some(json!({}))).await;
            assert_eq!(post(&api, "/clear", None).await.0, StatusCode::CONFLICT);
            post(&api, "/stop", None).await;

            sqlx::query(
                "INSERT INTO job_runs (name, lease_until) VALUES ('heads-down', now() + interval '5 minutes')
                 ON CONFLICT (name) DO UPDATE SET lease_until = excluded.lease_until",
            )
            .execute(db)
            .await
            .unwrap();
            assert_eq!(post(&api, "/clear", None).await.0, StatusCode::CONFLICT);
            sqlx::query("UPDATE job_runs SET lease_until = NULL WHERE name = 'heads-down'")
                .execute(db)
                .await
                .unwrap();

            assert_eq!(stream_statuses(db).await, ["active"]);
            assert_eq!(get(&api, "/messages").await.as_array().unwrap().len(), 1);
        }
    }

    fn valid() -> Value {
        json!({
            "minSleepMinutes": 5,
            "maxSleepMinutes": 120,
            "idleSleepMinutes": 60,
            "workingHours": null,
            "userAwayAfterMinutes": 120,
            "provider": null,
            "model": null,
        })
    }

    fn with(base: &Value, extra: Value) -> Value {
        let mut out = base.clone();
        for (k, v) in extra.as_object().unwrap() {
            out[k] = v.clone();
        }
        out
    }

    async fn put_config(api: &Api, body: Value) -> StatusCode {
        put(api, "/config", body).await.0
    }

    #[tokio::test]
    async fn saves_working_hours_and_refuses_a_min_sleep_above_the_max() {
        let api = Api::new().await;
        let valid = with(
            &valid(),
            json!({
                "workingHours": { "days": [1, 2, 3, 4, 5], "start": "09:00", "end": "17:00" },
                "passTimeoutMinutes": 20,
            }),
        );
        let put_ = |extra: Value| put_config(&api, with(&valid, extra));

        assert_eq!(put_(json!({ "workingHours": null })).await, StatusCode::OK);
        assert_eq!(get(&api, "/config").await["workingHours"], Value::Null);
        assert_eq!(
            put_(json!({ "minSleepMinutes": 200 })).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            put_(json!({ "passTimeoutMinutes": 0 })).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            put_(json!({ "passTimeoutMinutes": 5 * 60 })).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            put_(json!({ "passTimeoutMinutes": 90 })).await,
            StatusCode::OK
        );
        assert_eq!(get(&api, "/config").await["passTimeoutMinutes"], 90);
        // A client that doesn't send it keeps the saved one.
        let mut without_timeout = valid.clone();
        without_timeout
            .as_object_mut()
            .unwrap()
            .remove("passTimeoutMinutes");
        assert_eq!(
            put_config(
                &api,
                with(&without_timeout, json!({ "passTimeoutMinutes": 90 }))
            )
            .await,
            StatusCode::OK
        );
        assert_eq!(put_config(&api, without_timeout).await, StatusCode::OK);
        assert_eq!(get(&api, "/config").await["passTimeoutMinutes"], 90);
        assert_eq!(
            put_(json!({ "workingHours": { "days": [1, 2, 3, 4, 5], "start": "9am", "end": "17:00" } }))
                .await,
            StatusCode::BAD_REQUEST
        );

        // The page names the model passes run on, and whether it was saved or
        // is the default.
        assert_eq!(
            put_(json!({ "provider": "anthropic", "model": "claude-test" })).await,
            StatusCode::OK
        );
        assert_eq!(
            get(&api, "").await["model"],
            json!({ "provider": "anthropic", "model": "claude-test", "source": "saved" })
        );
        put_config(&api, valid.clone()).await;
        // With none saved, the same default chat model a pass would fall back to.
        let ctx = provider_context(&api.state.secrets, &api.state.settings)
            .await
            .unwrap();
        let expected = default_provider_model(&ctx)
            .map(|d| json!({ "provider": d.provider, "model": d.model, "source": "default" }));
        assert_eq!(
            get(&api, "").await["model"],
            expected.unwrap_or(Value::Null)
        );
    }

    #[tokio::test]
    async fn saves_the_standing_guidance_and_treats_a_blank_one_as_none() {
        let api = Api::new().await;
        let put_ = |extra: Value| put_config(&api, with(&valid(), extra));
        assert_eq!(
            put_(json!({ "guidance": "  Merging is fine on my repos.  " })).await,
            StatusCode::OK
        );
        assert_eq!(
            get(&api, "/config").await["guidance"],
            "Merging is fine on my repos."
        );
        assert_eq!(put_(json!({ "guidance": "   " })).await, StatusCode::OK);
        assert_eq!(get(&api, "/config").await["guidance"], Value::Null);
        assert_eq!(
            put_(json!({ "guidance": "x".repeat(4001) })).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(put_(json!({ "guidance": null })).await, StatusCode::OK);
        // A client that doesn't send it can still save.
        assert_eq!(put_config(&api, valid()).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn saves_how_many_routines_a_pass_takes_on_0_to_10() {
        let api = Api::new().await;
        let put_ = |extra: Value| put_config(&api, with(&valid(), extra));
        assert_eq!(
            put_(json!({ "maxRoutinesPerPass": 0 })).await,
            StatusCode::OK
        );
        assert_eq!(get(&api, "/config").await["maxRoutinesPerPass"], 0);
        assert_eq!(
            put_(json!({ "maxRoutinesPerPass": 10 })).await,
            StatusCode::OK
        );
        for bad in [json!(11), json!(-1), json!(1.5)] {
            assert_eq!(
                put_(json!({ "maxRoutinesPerPass": bad })).await,
                StatusCode::BAD_REQUEST
            );
        }
        // A client that doesn't know about the setting keeps the stored value.
        assert_eq!(put_config(&api, valid()).await, StatusCode::OK);
        assert_eq!(get(&api, "/config").await["maxRoutinesPerPass"], 10);
    }

    mod always_on_night_shift_and_the_pass_limit {
        use super::*;

        /// An api whose loop wake-ups are counted, starting from a config
        /// with all three off.
        async fn counting_wakes() -> (Api, Arc<AtomicUsize>) {
            let api = Api::new().await;
            let wakes = Arc::new(AtomicUsize::new(0));
            let count = wakes.clone();
            api.state
                .heads_down
                .set_wake_handler(Some(Arc::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                })));
            put_config(
                &api,
                with(
                    &valid(),
                    json!({ "alwaysOn": false, "nightShift": null, "maxPassesPerDay": null }),
                ),
            )
            .await;
            wakes.store(0, Ordering::SeqCst);
            (api, wakes)
        }

        #[tokio::test]
        async fn keeps_them_when_a_client_doesnt_send_them_and_clears_night_shift_and_the_limit_with_null()
         {
            let (api, _) = counting_wakes().await;
            let set = json!({
                "alwaysOn": true,
                "nightShift": { "start": "23:00", "end": "07:00" },
                "nightShiftMinSleepMinutes": 90,
                "maxPassesPerDay": 40,
            });
            assert_eq!(
                put_config(&api, with(&valid(), set.clone())).await,
                StatusCode::OK
            );
            assert_eq!(put_config(&api, valid()).await, StatusCode::OK);
            let config = get(&api, "/config").await;
            for (k, v) in set.as_object().unwrap() {
                assert_eq!(&config[k], v, "{k}");
            }
            assert_eq!(
                put_config(
                    &api,
                    with(
                        &valid(),
                        json!({ "nightShift": null, "maxPassesPerDay": null })
                    )
                )
                .await,
                StatusCode::OK
            );
            let config = get(&api, "/config").await;
            assert_eq!(config["nightShift"], Value::Null);
            assert_eq!(config["maxPassesPerDay"], Value::Null);
        }

        #[tokio::test]
        async fn refuses_values_it_cant_use() {
            let (api, _) = counting_wakes().await;
            for bad in [
                json!({ "maxPassesPerDay": 0 }),
                json!({ "maxPassesPerDay": 1441 }),
                json!({ "maxPassesPerDay": 1.5 }),
                json!({ "nightShiftMinSleepMinutes": 0 }),
                json!({ "nightShift": { "start": "9pm", "end": "07:00" } }),
                json!({ "alwaysOn": "yes" }),
            ] {
                assert_eq!(
                    put_config(&api, with(&valid(), bad.clone())).await,
                    StatusCode::BAD_REQUEST,
                    "{bad}"
                );
            }
        }

        #[tokio::test]
        async fn wakes_the_loop_when_always_on_is_turned_on_and_not_for_other_changes() {
            let (api, wakes) = counting_wakes().await;
            put_config(&api, with(&valid(), json!({ "alwaysOn": true }))).await;
            assert_eq!(wakes.load(Ordering::SeqCst), 1);
            put_config(&api, with(&valid(), json!({ "alwaysOn": true }))).await;
            put_config(&api, with(&valid(), json!({ "guidance": "be brief" }))).await;
            assert_eq!(wakes.load(Ordering::SeqCst), 1);
        }

        #[tokio::test]
        async fn wakes_the_loop_when_a_raised_limit_lets_it_run_again_and_counts_todays_passes() {
            let (api, wakes) = counting_wakes().await;
            let db = api.db();
            let run = start_run(db, None, StopAtChange::Keep).await.unwrap();
            for _ in 0..3 {
                let session = create_session(db, None, false).await.unwrap();
                start_pass(db, run.id, session.id, &[]).await.unwrap();
            }
            let session = create_session(db, None, false).await.unwrap();
            let yesterday = start_pass(db, run.id, session.id, &[]).await.unwrap();
            sqlx::query(
                "UPDATE heads_down_passes SET started_at = now() - interval '1 day' WHERE id = $1",
            )
            .bind(yesterday.id)
            .execute(db)
            .await
            .unwrap();
            put_config(&api, with(&valid(), json!({ "maxPassesPerDay": 3 }))).await;
            let status = get(&api, "").await;
            assert_eq!(status["passesToday"], 3);
            assert_eq!(status["maxPassesPerDay"], 3);

            put_config(&api, with(&valid(), json!({ "maxPassesPerDay": 2 }))).await;
            assert_eq!(wakes.load(Ordering::SeqCst), 0);
            put_config(&api, with(&valid(), json!({ "maxPassesPerDay": 5 }))).await;
            assert_eq!(wakes.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn allows_an_mcp_tool_for_heads_down_mode_and_refuses_a_tool_that_isnt_one() {
        let api = Api::new().await;
        sqlx::query(
            "INSERT INTO agent_tools (id, source, name, content_hash)
             VALUES ('mcp:slack:post_message', 'mcp', 'post_message', 'h'),
                    ('builtin:archive_workspace', 'builtin', 'archive_workspace', 'h')",
        )
        .execute(api.db())
        .await
        .unwrap();
        let allow = |id: &str| {
            let path = format!(
                "/allowed-tools/{}",
                url::form_urlencoded::byte_serialize(id.as_bytes()).collect::<String>()
            );
            let api = &api;
            async move { put(api, &path, json!({ "allowed": true })).await.0 }
        };
        assert_eq!(allow("mcp:slack:post_message").await, StatusCode::OK);
        assert_eq!(
            get(&api, "/allowed-tools").await,
            json!([{ "id": "mcp:slack:post_message", "name": "post_message" }])
        );
        // A built-in's go-ahead comes from the pass policy, never from this list.
        assert_eq!(
            allow("builtin:archive_workspace").await,
            StatusCode::NOT_FOUND
        );
    }

    /// The user may not have read a call that was already waiting, so allowing
    /// its tool doesn't answer it.
    #[tokio::test]
    async fn a_call_already_waiting_still_asks_after_its_tool_is_allowed() {
        use yarvis_server::features::heads_down::policy::{
            CallDecision, DecideOptions, decide_call,
        };
        use yarvis_server::features::heads_down::service::hash_args;

        let api = Api::new().await;
        let db = api.db();
        let run = start_run(db, None, StopAtChange::Keep).await.unwrap();
        let tool = "mcp:notion:create_page";
        let waiting = json!({ "text": "hello" });
        sqlx::query(
            "INSERT INTO agent_tools (id, source, name, content_hash, unattended, risk_confirmed)
             VALUES ($1, 'mcp', 'create_page', 'h', true, 'write')",
        )
        .bind(tool)
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO heads_down_questions (kind, question, options, action, tool_args, args_hash)
             VALUES ('approval', 'Post it?', '[]', $1, $2, $3)",
        )
        .bind(tool)
        .bind(&waiting)
        .bind(hash_args(&waiting))
        .execute(db)
        .await
        .unwrap();
        let decide = |args: Value| {
            let (api, run) = (&api, &run);
            async move {
                decide_call(
                    &api.state,
                    db,
                    run,
                    tool,
                    Some("h"),
                    &args,
                    DecideOptions::default(),
                )
                .await
                .unwrap()
            }
        };
        assert_eq!(decide(waiting.clone()).await, CallDecision::Ask);
        assert_eq!(decide(json!({ "text": "bye" })).await, CallDecision::Run);

        sqlx::query("UPDATE heads_down_questions SET status = 'dismissed'")
            .execute(db)
            .await
            .unwrap();
        assert_eq!(decide(waiting).await, CallDecision::Run);
    }

    #[tokio::test]
    async fn answers_404_for_a_pass_that_doesnt_exist() {
        let api = Api::new().await;
        let (status, _) = api
            .get("/api/heads-down/passes/00000000-0000-4000-8000-000000000000")
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn lists_each_pass_with_how_many_calls_it_made_and_which_failed() {
        let api = Api::new().await;
        let db = api.db();
        let run = start_run(db, None, StopAtChange::Keep).await.unwrap();
        let session = create_session(db, Some("Heads down"), true).await.unwrap();
        let pass = start_pass(db, run.id, session.id, &[]).await.unwrap();
        let add = |calls: Value| async move {
            sqlx::query(
                "INSERT INTO chat_messages (session_id, role, content, tool_calls)
                 VALUES ($1, 'assistant', '(Failed here: overloaded)', $2)",
            )
            .bind(session.id)
            .bind(calls)
            .execute(db)
            .await
            .unwrap();
        };
        add(json!([
            { "id": "1", "name": "list_work_streams", "status": "ok", "result": "[]" },
            { "id": "2", "name": "post_message", "server": "Slack", "status": "error",
              "result": "channel_not_found" },
            { "id": "3", "name": "send_workspace_instruction", "status": "error",
              "result": yarvis_server::features::chat::types::CUT_SHORT_RESULT },
        ]))
        .await;
        // A retry in the same pass is a second assistant row; both count.
        add(json!([{ "id": "4", "name": "get_workspace_status", "status": "pending" }])).await;

        let listed = &get(&api, "/passes").await[0];
        assert_eq!(listed["id"], json!(pass.id));
        assert_eq!(listed["callCount"], 4);
        let failed = listed["failedCalls"].as_array().unwrap();
        assert_eq!(
            failed[0],
            json!({ "name": "post_message", "server": "Slack", "error": "channel_not_found",
                    "noResult": false })
        );
        assert_eq!(failed[1]["name"], "send_workspace_instruction");
        assert_eq!(failed[1]["noResult"], true);
        assert_eq!(failed[2]["name"], "get_workspace_status");
        assert_eq!(failed[2]["noResult"], true);
        assert_eq!(failed.len(), 3);
    }
}

mod pass_tools {
    use std::collections::{BTreeSet, HashSet};
    use std::sync::{Arc, Mutex};

    use tokio_util::sync::CancellationToken;
    use uuid::Uuid;
    use yarvis_llm::generate::{Tool, ToolContext};
    use yarvis_server::features::chat::builtin_tools::builtin_tool_families;
    use yarvis_server::features::chat::tool_family::ToolDeps;
    use yarvis_server::features::heads_down::pass_tools::{
        PassOutcome, PassToolDeps, build_pass_tools,
    };
    use yarvis_server::features::heads_down::scorecard::{IDLE_TOOLS, changes_nothing};
    use yarvis_server::features::mcp::chat_tools::meta_tools;
    use yarvis_server::features::work_streams::service::{
        CreateStreamInput, UpdateOptions, UpdateStreamInput, create_stream, update_stream,
    };

    use super::*;

    fn deps(api: &Api, offered_routines: &[&str], offered_watches: Vec<Uuid>) -> PassToolDeps {
        PassToolDeps {
            state: api.state.clone(),
            db: api
                .state
                .db
                .pool()
                .cloned()
                .unwrap_or_else(|_| PgPool::connect_lazy("postgres://localhost/unused").unwrap()),
            outcome: Arc::new(Mutex::new(PassOutcome::default())),
            on_changed: Arc::new(|| {}),
            announced_merges: Arc::new(Mutex::new(HashSet::new())),
            offered_routines: offered_routines.iter().map(|s| s.to_string()).collect(),
            merge_feedback: None,
            offered_watches,
            always_on: true,
        }
    }

    async fn call(deps: &PassToolDeps, name: &str, input: Value) -> Value {
        let tools = build_pass_tools(deps);
        let tool: &Arc<dyn Tool> = tools.iter().find(|t| t.spec().name == name).unwrap();
        let context = ToolContext {
            tool_call_id: "t1".into(),
            messages: Arc::new(Vec::new()),
            cancel: CancellationToken::new(),
        };
        tool.execute(input, context).await.unwrap()
    }

    /// A tool added later must be put on one side or the other, or the
    /// scorecard would miscount the passes that use it.
    #[tokio::test]
    async fn the_scorecard_knows_which_tools_change_nothing() {
        const ACTS: &[&str] = &[
            "add_repo_to_workspace",
            "announce_merge",
            "archive_workspace",
            "azure_boards_assign_work_item",
            "azure_boards_comment_on_work_item",
            "azure_boards_create_work_item",
            "azure_boards_update_work_item",
            "cancel_alarm",
            "cancel_pr_verification_queue",
            "cancel_scheduled_task",
            "click_browser_element",
            "comment_on_repo_issue",
            "complete_task",
            "complete_tasks",
            "confirm_memory",
            "correct_memory",
            "create_artifact",
            "create_calendar_event",
            "create_diagram",
            "create_repo_issue",
            "create_routine",
            "create_scratch_workspace_session",
            "create_specialist",
            "create_task",
            "create_todo",
            "create_work_stream",
            "create_workspace_session",
            "delegate",
            "delete_artifact",
            "delete_task",
            "delete_todo",
            "dismiss_revert_investigation",
            "dismiss_suggestion",
            "factory_abandon_run",
            "factory_answer",
            "factory_enqueue",
            "factory_pause_run",
            "factory_reorder",
            "factory_tell_run",
            "file_yarvis_issue",
            "forget_memory",
            "jira_assign_issue",
            "jira_comment_on_issue",
            "jira_create_issue",
            "jira_start_work_on_issue",
            "jira_transition_issue",
            "jira_update_issue",
            "link_entity",
            "navigate_browser_tab",
            "pause_heads_down",
            "prep_pr_review",
            "raise_attention",
            "record_decision",
            "register_repo",
            "remember",
            "request_attention",
            "restore_suggestion",
            "resume_heads_down",
            "rollover_tasks",
            "save_heads_down_routine",
            "save_reflection_report",
            "schedule_task",
            "send_workspace_instruction",
            "send_workspace_slash_command",
            "set_alarm",
            "set_heads_down_routine_enabled",
            "set_heads_down_stop_time",
            "set_meeting_alarm",
            "start_claude_code_task",
            "start_heads_down",
            "start_pr_guided_review",
            "start_pr_verification_queue",
            "start_pr_verification_report",
            "start_revert_investigation",
            "start_work_on_issue",
            "start_workspace_session",
            "stop_heads_down",
            "suggest_improvement",
            "sync_workspaces_with_base",
            "take_note",
            "track_project_item",
            "untrack_project_item",
            "update_artifact",
            "update_diagram",
            "update_project",
            "update_project_item",
            "update_repo_issue",
            "update_ship_stage",
            "update_task",
            "update_todo",
            "upsert_project",
        ];
        let api = Api::without_db().await;
        let names: BTreeSet<String> = builtin_tool_families(&ToolDeps::for_metadata(&api.state))
            .iter()
            .flat_map(|f| &f.tools)
            .map(|t| t.tool.spec().name.clone())
            .chain(
                build_pass_tools(&deps(&api, &[], vec![]))
                    .iter()
                    .chain(&meta_tools(&api.state, "test"))
                    .map(|t| t.spec().name.clone()),
            )
            .collect();
        let acting: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|name| !changes_nothing(name))
            .collect();
        assert_eq!(acting, ACTS);
        for name in IDLE_TOOLS {
            assert!(names.contains(*name), "{name} is no longer a tool");
        }
    }

    #[tokio::test]
    async fn match_the_sidecars_schemas() {
        let fixture: Value =
            serde_json::from_str(include_str!("../fixtures/tool_schemas/headsDownPass.json"))
                .unwrap();
        let api = Api::without_db().await;
        let tools = build_pass_tools(&deps(&api, &[], vec![]));
        assert_eq!(tools.len(), fixture.as_object().unwrap().len());
        for tool in tools {
            let spec = tool.spec();
            let want = &fixture[&spec.name];
            assert_eq!(spec.description.as_deref(), want["description"].as_str());
            assert_eq!(spec.input_schema, want["inputSchema"], "{}", spec.name);
        }
    }

    mod merge_alerts {
        use super::*;

        #[tokio::test]
        async fn shows_an_announced_merge_in_the_bell_with_its_risk_and_remembers_it_for_the_pass()
        {
            let api = Api::new().await;
            let deps = deps(&api, &[], vec![]);
            call(
                &deps,
                "announce_merge",
                json!({
                    "repo": "acme/infra",
                    "number": 7,
                    "title": "Bump the load balancer timeout",
                    "risk": "high",
                    "why": "The user approved it after I asked.",
                }),
            )
            .await;

            let announced: Vec<String> = deps
                .announced_merges
                .lock()
                .unwrap()
                .iter()
                .cloned()
                .collect();
            assert_eq!(announced, ["acme/infra#7"]);
            let (title, body, payload): (String, Option<String>, Value) =
                sqlx::query_as("SELECT title, body, payload FROM attention_items")
                    .fetch_one(api.db())
                    .await
                    .unwrap();
            assert_eq!(title, "Heads down is merging acme/infra#7");
            assert_eq!(
                body.as_deref(),
                Some("Bump the load balancer timeout\nThe user approved it after I asked.")
            );
            let merge = &payload["headsDownMerge"];
            assert_eq!(
                (&merge["risk"], &merge["repo"], &merge["number"]),
                (&json!("high"), &json!("acme/infra"), &json!(7))
            );
        }

        #[tokio::test]
        async fn keeps_the_higher_risk_when_a_pr_is_announced_again() {
            let api = Api::new().await;
            let deps = deps(&api, &[], vec![]);
            for (risk, why) in [
                ("high", "touches the load balancer"),
                ("low", "looks small"),
            ] {
                call(
                    &deps,
                    "announce_merge",
                    json!({ "repo": "acme/infra", "number": 7, "risk": risk, "why": why }),
                )
                .await;
            }
            let payloads: Vec<Value> = sqlx::query_scalar("SELECT payload FROM attention_items")
                .fetch_all(api.db())
                .await
                .unwrap();
            assert_eq!(payloads.len(), 1);
            let merge = &payloads[0]["headsDownMerge"];
            assert_eq!(merge["risk"], "high");
            assert_eq!(merge["why"], "touches the load balancer");
        }
    }

    #[tokio::test]
    async fn wont_ask_the_user_about_a_stream_they_paused() {
        let api = Api::new().await;
        let db = api.db();
        let stream = create_stream(db, CreateStreamInput::new("ship billing"))
            .await
            .unwrap();
        update_stream(
            db,
            stream.id,
            UpdateStreamInput {
                paused: Some(true),
                ..Default::default()
            },
            UpdateOptions::default(),
        )
        .await
        .unwrap();
        let result = call(
            &deps(&api, &[], vec![]),
            "ask_user",
            json!({ "question": "Ship it?", "situation": "CI is green", "streamId": stream.id }),
        )
        .await;
        assert!(
            result["error"].as_str().unwrap().contains("paused"),
            "{result}"
        );
        let asked: i64 = sqlx::query_scalar("SELECT count(*) FROM heads_down_questions")
            .fetch_one(db)
            .await
            .unwrap();
        assert_eq!(asked, 0);
    }

    #[tokio::test]
    async fn wont_report_a_watch_the_pass_wasnt_given() {
        let api = Api::new().await;
        let result = call(
            &deps(&api, &[], vec![]),
            "report_watch",
            json!({ "id": Uuid::new_v4(), "met": true, "finding": "merged" }),
        )
        .await;
        assert_eq!(
            result,
            json!({ "error": "that watch wasn't given to this pass to check" })
        );
    }

    #[tokio::test]
    async fn creates_an_approved_routine_but_not_one_with_invisible_text_or_a_taken_name() {
        let mut api = Api::without_db().await;
        let dir = tempfile::Builder::new()
            .prefix("heads-down-routines-")
            .tempdir()
            .unwrap()
            .keep();
        api.state.heads_down.routines =
            yarvis_server::features::heads_down::routines::Routines::with_dir(dir.clone());
        let deps = deps(&api, &[], vec![]);
        let proposal = |name: &str, body: &str| json!({ "name": name, "description": "Checks the release", "every": "1d", "body": body });
        let tools = build_pass_tools(&deps);
        let create = tools
            .iter()
            .find(|t| t.spec().name == "create_routine")
            .unwrap();
        let context = || ToolContext {
            tool_call_id: "t1".into(),
            messages: Arc::new(Vec::new()),
            cancel: CancellationToken::new(),
        };
        let hidden = create
            .execute(proposal("release", "Look\u{200B} at it"), context())
            .await;
        assert!(hidden.is_err(), "{hidden:?}");
        let mut hidden_description = proposal("release", "Look at it");
        hidden_description["description"] = json!("Checks\u{200B} the release");
        let hidden_description = create.execute(hidden_description, context()).await;
        assert!(hidden_description.is_err(), "{hidden_description:?}");

        let saved = call(
            &deps,
            "create_routine",
            proposal("release", "Look at the release channel."),
        )
        .await;
        assert_eq!(saved["ok"], true, "{saved}");
        assert!(dir.join("release.md").exists());
        let again = call(&deps, "create_routine", proposal("release", "Again.")).await;
        assert_eq!(
            again,
            json!({ "ok": false, "error": "a routine named 'release' already exists" })
        );
    }

    mod finish_pass {
        use super::*;

        async fn finish(
            offered: &[&str],
            routines_done: Option<Vec<&str>>,
        ) -> (Value, Vec<String>) {
            let api = Api::without_db().await;
            let deps = deps(&api, offered, vec![]);
            let mut input = json!({ "sleepMinutes": 30, "reason": "idle" });
            if let Some(done) = routines_done {
                input["routinesDone"] = json!(done);
            }
            let result = call(&deps, "finish_pass", input).await;
            let done = deps.outcome.lock().unwrap().routines_done.clone();
            (result, done)
        }

        #[tokio::test]
        async fn records_only_the_routines_the_pass_was_given_once_each_and_names_the_rest() {
            assert_eq!(
                finish(&["standup"], Some(vec!["standup", "standup"])).await,
                (
                    json!({ "ok": true, "message": "Pass recorded. Stop here." }),
                    vec!["standup".to_string()]
                )
            );
            assert_eq!(
                finish(
                    &["standup", "triage", "inbox"],
                    Some(vec!["inbox", "other", "another"])
                )
                .await,
                (
                    json!({
                        "ok": true,
                        "message": "Pass recorded. Not recorded as done, since this pass wasn't given them: other, another. Not reported done, so a later pass gets them again: standup, triage. Stop here."
                    }),
                    vec!["inbox".to_string()]
                )
            );
            assert_eq!(
                finish(&[], None).await,
                (
                    json!({ "ok": true, "message": "Pass recorded. Stop here." }),
                    vec![]
                )
            );
        }
    }
}

mod pass;
