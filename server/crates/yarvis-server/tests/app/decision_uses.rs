//! The decision model's uses with a trial mode: attention triage, and what
//! to save to memory or replace in it. Each is checked off, on trial and on,
//! and with a model that fails.

use serde_json::{Value, json};

use crate::agents::decision_model::App;
use crate::common::features::Api;
use crate::common::until;

async fn app_with(switches: Value) -> App {
    let app = App::on("ollama", Api::new().await).await;
    app.decision_model_with(switches).await;
    app
}

fn answer(app: &App, choice: &str) {
    app.answering(Some(json!({ "reason": "because", "choice": choice })));
}

async fn report(app: &App, decision: &str) -> Value {
    let (status, body) = app
        .api
        .get(&format!("/api/decision-records?decision={decision}"))
        .await;
    assert_eq!(status, 200, "{body}");
    body
}

/// The decision's one record, waited for since recording runs in the
/// background.
async fn recorded(app: &App, decision: &str) -> Value {
    until("the decision to be recorded", async || {
        let records = report(app, decision).await["records"].clone();
        match records.as_array().unwrap().as_slice() {
            [] => None,
            [record] => Some(record.clone()),
            _ => panic!("more than one record: {records}"),
        }
    })
    .await
}

#[tokio::test]
async fn refuses_a_report_on_an_unknown_decision() {
    let api = Api::new().await;
    for path in [
        "/api/decision-records",
        "/api/decision-records?decision=lunch",
    ] {
        assert_eq!(api.get(path).await.0, 400, "{path}");
    }
}

#[tokio::test]
async fn gives_up_on_a_stuck_model_before_its_own_timeout() {
    use yarvis_server::features::agents::decide::{JUDGE_DEADLINE, decision_model_config, judge};

    let app = App::new("ollama").await;
    app.decision_model_with(json!({ "triageAttention": "on" }))
        .await;
    app.stuck();
    let config = decision_model_config(app.state()).await;
    let judged = judge(app.state(), &config, "attention-triage", "x", None)
        .await
        .unwrap();
    assert_eq!(judged.choice(), None);
    assert!(judged.answer.unwrap_err().contains("within 8s"));
    assert_eq!(JUDGE_DEADLINE.as_secs(), 8);
}

mod attention_triage {
    use yarvis_server::features::attention::{
        AttentionCategory, AttentionItem, AttentionKind, AttentionSource, NewAttention,
        create_attention,
    };

    use super::*;
    use crate::attention::Stream;

    const TRIAGE: &str = "attention-triage";

    async fn raise(app: &App, kind: AttentionKind) -> AttentionItem {
        create_attention(
            app.api.db(),
            NewAttention {
                session_key: Some("scheduled-task:1".into()),
                body: Some("All 40 checks passed".into()),
                ..NewAttention::new(
                    AttentionSource::System,
                    kind,
                    AttentionCategory::Build,
                    "Checks finished",
                )
            },
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn off_sends_the_item_once_and_asks_nothing() {
        let app = app_with(json!({})).await;
        answer(&app, "quiet");
        let mut stream = Stream::open(&app.api).await;
        let first = raise(&app, AttentionKind::Info).await;
        let marker = raise(&app, AttentionKind::Error).await;
        for id in [first.id, marker.id] {
            let frame = stream.next().await;
            assert_eq!(frame["item"]["id"], id.to_string());
            assert_eq!(frame["item"]["quiet"], false);
            assert_eq!(frame["item"].get("deciding"), None);
        }
        assert!(app.calls().is_empty());
    }

    #[tokio::test]
    async fn on_shows_the_item_at_once_then_quiets_it() {
        let app = app_with(json!({ "triageAttention": "on" })).await;
        answer(&app, "quiet");
        let mut stream = Stream::open(&app.api).await;
        let item = raise(&app, AttentionKind::Info).await;

        let shown = stream.next().await;
        assert_eq!(shown["item"]["id"], item.id.to_string());
        assert_eq!(shown["item"]["deciding"], true);
        let mut last = stream.next().await;
        while last["item"].get("deciding").is_some() {
            last = stream.next().await;
        }
        assert_eq!(last["item"]["quiet"], true);
        // Still there for the user to find.
        assert_eq!(last["item"]["status"], "pending");
        let (_, listed) = app.api.get("/api/attention?status=pending").await;
        assert_eq!(listed[0]["id"], item.id.to_string());
        assert_eq!(listed[0]["quiet"], true);

        let record = recorded(&app, TRIAGE).await;
        assert_eq!(record["choice"], "quiet");
        assert_eq!(record["mode"], "on");
        assert_eq!(record["acted"], true);
        assert_eq!(record["subject"], "Checks finished");
        assert_eq!(record["outcome"], "waiting");
        let prompt = app.calls()[0]["messages"][1]["content"].to_string();
        assert!(prompt.contains("scheduled-task"), "{prompt}");
        assert_eq!(app.calls().len(), 1);
    }

    #[tokio::test]
    async fn on_lets_an_item_notify_when_told_to_interrupt_or_when_the_model_fails() {
        for reply in [Some("interrupt"), None] {
            let app = app_with(json!({ "triageAttention": "on" })).await;
            match reply {
                Some(choice) => answer(&app, choice),
                None => app.answering(None),
            }
            let mut stream = Stream::open(&app.api).await;
            raise(&app, AttentionKind::Info).await;
            assert_eq!(stream.next().await["item"]["deciding"], true);
            let last = stream.next().await;
            assert_eq!(last["item"].get("deciding"), None, "{reply:?}");
            assert_eq!(last["item"]["quiet"], false, "{reply:?}");
            let record = recorded(&app, TRIAGE).await;
            assert_eq!(record["choice"], json!(reply));
            assert_eq!(record["acted"], false);
            // Sending the decided item out again doesn't ask again.
            let marker = raise(&app, AttentionKind::Question).await;
            assert_eq!(stream.next().await["item"]["id"], marker.id.to_string());
            assert_eq!(app.calls().len(), 1, "{reply:?}");
        }
    }

    #[tokio::test]
    async fn trial_records_the_answer_and_changes_nothing() {
        let app = app_with(json!({ "triageAttention": "trial" })).await;
        answer(&app, "quiet");
        let mut stream = Stream::open(&app.api).await;
        let item = raise(&app, AttentionKind::Info).await;
        let frame = stream.next().await;
        assert_eq!(frame["item"].get("deciding"), None);
        assert_eq!(frame["item"]["quiet"], false);

        let record = recorded(&app, TRIAGE).await;
        assert_eq!(record["mode"], "trial");
        assert_eq!(record["choice"], "quiet");
        assert_eq!(record["acted"], false);

        app.api
            .call(
                "PATCH",
                &format!("/api/attention/{}", item.id),
                Some(json!({ "status": "read" })),
            )
            .await;
        let report = report(&app, TRIAGE).await;
        assert_eq!(report["records"][0]["outcome"], "opened-soon");
        assert_eq!(
            report["tallies"],
            json!([{ "choice": "quiet", "outcome": "opened-soon", "count": 1 }])
        );
        let (_, listed) = app.api.get("/api/attention").await;
        assert_eq!(listed[0]["quiet"], false);
    }

    #[tokio::test]
    async fn never_asks_about_questions_or_approvals() {
        let app = app_with(json!({ "triageAttention": "on" })).await;
        answer(&app, "quiet");
        let mut stream = Stream::open(&app.api).await;
        for kind in [
            AttentionKind::Question,
            AttentionKind::Permission,
            AttentionKind::Action,
            AttentionKind::Idle,
        ] {
            raise(&app, kind).await;
            let frame = stream.next().await;
            assert_eq!(frame["item"].get("deciding"), None, "{kind:?}");
            assert_eq!(frame["item"]["quiet"], false, "{kind:?}");
        }
        assert!(app.calls().is_empty());
    }
}

mod memory {
    use uuid::Uuid;
    use yarvis_server::features::memory::MemoryKind;
    use yarvis_server::features::memory::auto::add_or_replace;
    use yarvis_server::features::memory::embedder::Embedder;
    use yarvis_server::features::memory::store::{MemoryListOptions, MemoryStore, MemoryWrite};

    use super::*;

    const OLD: &str = "The user works on the billing team at Acme";
    const NEW: &str = "The user works on the payments team at Acme";

    fn store(app: &App) -> MemoryStore {
        MemoryStore::new(app.api.db().clone())
    }

    async fn current(app: &App) -> Vec<String> {
        let records = store(app).list(&MemoryListOptions::default()).await;
        records.unwrap().into_iter().map(|r| r.content).collect()
    }

    mod replacing {
        use super::*;

        const REPLACE: &str = "memory-replace";

        async fn remember(app: &App, content: &str, write: MemoryWrite) -> (Uuid, Option<Uuid>) {
            let (record, replaced) =
                add_or_replace(app.state(), &store(app), Embedder::Hash, content, write)
                    .await
                    .unwrap();
            (record.id, replaced)
        }

        async fn with_old(mode: &str) -> (App, Uuid) {
            let app = app_with(json!({ "decideMemory": mode })).await;
            let old = store(&app)
                .add(&Embedder::Hash, OLD, MemoryWrite::default())
                .await
                .unwrap();
            (app, old.id)
        }

        #[tokio::test]
        async fn on_supersedes_the_memory_it_picks_and_keeps_its_row() {
            let (app, old) = with_old("on").await;
            answer(&app, "m1");
            let (new, replaced) = remember(&app, NEW, MemoryWrite::default()).await;
            assert_eq!(replaced, Some(old));
            assert_eq!(current(&app).await, [NEW]);
            let kept = store(&app).get(old).await.unwrap().unwrap();
            assert_eq!(kept.content, OLD);
            assert!(kept.superseded_at.is_some());
            assert_eq!(app.offered(), ["_none", "m1"]);

            let record = recorded(&app, REPLACE).await;
            assert_eq!(record["choice"], "replace");
            assert_eq!(record["acted"], true);
            assert_eq!(record["outcome"], "replaced");
            assert_eq!(
                (&record["subject"], &record["detail"]),
                (&json!(NEW), &json!(OLD))
            );

            // Forgetting a memory leaves no copy of it in the records.
            store(&app).delete(new).await.unwrap();
            assert_eq!(report(&app, REPLACE).await["records"], json!([]));
        }

        #[tokio::test]
        async fn on_adds_the_memory_as_usual_when_unsure_or_when_the_model_fails() {
            for reply in [Some("_none"), None] {
                let (app, _) = with_old("on").await;
                match reply {
                    Some(choice) => answer(&app, choice),
                    None => app.answering(None),
                }
                let (_, replaced) = remember(&app, NEW, MemoryWrite::default()).await;
                assert_eq!(replaced, None);
                assert_eq!(current(&app).await, [NEW, OLD]);
                let record = recorded(&app, REPLACE).await;
                assert_eq!(record["choice"], json!(reply.map(|_| "keep")));
                assert_eq!(record["acted"], false);
            }
        }

        #[tokio::test]
        async fn trial_keeps_both_and_reports_a_later_correction() {
            let (app, old) = with_old("trial").await;
            answer(&app, "m1");
            let (_, replaced) = remember(&app, NEW, MemoryWrite::default()).await;
            assert_eq!(replaced, None);
            assert_eq!(current(&app).await, [NEW, OLD]);
            let record = recorded(&app, REPLACE).await;
            assert_eq!(record["choice"], "replace");
            assert_eq!(record["outcome"], "both-kept");

            store(&app)
                .supersede(&Embedder::Hash, old, NEW, MemoryWrite::default())
                .await
                .unwrap();
            assert_eq!(recorded(&app, REPLACE).await["outcome"], "corrected-later");
        }

        #[tokio::test]
        async fn never_offers_a_recorded_answer_another_kind_or_an_unrelated_memory() {
            let app = app_with(json!({ "decideMemory": "on" })).await;
            answer(&app, "m1");
            let answered = json!({ "decision": {
                "situation": "s", "question": "q", "choice": "yes", "answer": null, "action": null,
            }});
            for (content, write) in [
                (
                    OLD,
                    MemoryWrite {
                        kind: Some(MemoryKind::Decision),
                        metadata: answered.as_object().cloned(),
                        ..MemoryWrite::default()
                    },
                ),
                (
                    OLD,
                    MemoryWrite {
                        kind: Some(MemoryKind::Note),
                        ..MemoryWrite::default()
                    },
                ),
                (
                    "Quarterly planning happens each January",
                    MemoryWrite {
                        kind: Some(MemoryKind::Decision),
                        ..MemoryWrite::default()
                    },
                ),
            ] {
                let added = store(&app).add(&Embedder::Hash, content, write).await;
                added.unwrap();
            }
            let decision = MemoryWrite {
                kind: Some(MemoryKind::Decision),
                ..MemoryWrite::default()
            };
            assert_eq!(remember(&app, NEW, decision).await.1, None);
            assert!(app.calls().is_empty());
        }

        #[tokio::test]
        async fn a_memory_that_runs_out_replaces_nothing() {
            let (app, _) = with_old("on").await;
            answer(&app, "m1");
            let this_week = MemoryWrite {
                valid_until: Some(chrono::Utc::now() + chrono::Duration::days(5)),
                ..MemoryWrite::default()
            };
            assert_eq!(remember(&app, NEW, this_week).await.1, None);
            assert!(app.calls().is_empty());
        }
    }

    mod saving {
        use std::sync::Arc;

        use futures_util::StreamExt;
        use yarvis_llm::testing::{ScriptedModel, Step, call_part};
        use yarvis_server::features::chat::agent::{AgentTurnParams, run_agent_turn};
        use yarvis_server::features::chat::service::create_session;
        use yarvis_server::features::chat::types::{ChatMessageMetadata, MessageSource};

        use super::*;

        const SAVE: &str = "memory-save";
        const MESSAGE: &str = "I moved to the payments team. What's on today?";

        async fn seed_remember(app: &App) {
            sqlx::query(
                "INSERT INTO agent_tools (id, source, server_id, name, description, policy, content_hash)
                 VALUES ('builtin:remember', 'builtin', NULL, 'remember', '', 'always', '')",
            )
            .execute(app.api.db())
            .await
            .unwrap();
        }

        async fn say(
            app: &App,
            model: Arc<ScriptedModel>,
            message: &str,
            source: Option<MessageSource>,
        ) {
            let session = create_session(app.api.db(), None, false).await.unwrap().id;
            let mut params = AgentTurnParams::new(app.state().clone(), model, session, message);
            params.user_metadata = source.map(|source| ChatMessageMetadata {
                source: Some(source),
                ..ChatMessageMetadata::default()
            });
            let _: Vec<_> = run_agent_turn(params).collect().await;
        }

        #[tokio::test]
        async fn on_saves_a_fact_the_assistant_missed() {
            let app = app_with(json!({ "decideMemory": "on" })).await;
            answer(&app, "save");
            let model = ScriptedModel::new(vec![
                Step::text("Nothing much."),
                Step::text(&format!("fact: {NEW}")),
            ]);
            say(&app, model, MESSAGE, None).await;
            let record = recorded(&app, SAVE).await;
            assert_eq!(record["acted"], true);
            assert_eq!(record["subject"], MESSAGE);
            assert_eq!(record["detail"], NEW);
            assert_eq!(record["outcome"], "not-saved");
            let saved = store(&app)
                .list(&MemoryListOptions::default())
                .await
                .unwrap();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].content, NEW);
            assert_eq!(
                saved[0].metadata.as_ref().unwrap()["savedBy"],
                "decision-model"
            );
        }

        #[tokio::test]
        async fn on_leaves_a_turn_that_saved_its_own_memory_alone() {
            let app = app_with(json!({ "decideMemory": "on" })).await;
            seed_remember(&app).await;
            answer(&app, "save");
            let model = ScriptedModel::new(vec![
                Step::Reply(vec![call_part("c1", "remember", json!({ "content": NEW }))]),
                Step::text("Noted."),
            ]);
            say(&app, model, MESSAGE, None).await;
            let record = recorded(&app, SAVE).await;
            assert_eq!(record["acted"], false);
            assert_eq!(record["outcome"], "saved");
            assert_eq!(current(&app).await, [NEW]);
        }

        #[tokio::test]
        async fn saves_nothing_on_trial_or_without_a_clear_yes() {
            for (mode, reply) in [("trial", Some("save")), ("on", Some("skip")), ("on", None)] {
                let app = app_with(json!({ "decideMemory": mode })).await;
                match reply {
                    Some(choice) => answer(&app, choice),
                    None => app.answering(None),
                }
                let model = ScriptedModel::new(vec![Step::text("Nothing much.")]);
                say(&app, model, MESSAGE, None).await;
                let record = recorded(&app, SAVE).await;
                assert_eq!(record["choice"], json!(reply), "{mode}");
                assert_eq!(record["acted"], false, "{mode} {reply:?}");
                assert!(current(&app).await.is_empty(), "{mode} {reply:?}");
            }
        }

        // The typed turn comes last, so by the time it is recorded the others
        // had their chance to ask.
        #[tokio::test]
        async fn judges_only_what_the_user_typed() {
            let app = app_with(json!({ "decideMemory": "trial" })).await;
            answer(&app, "save");
            let reply = || ScriptedModel::new(vec![Step::text("ok")]);
            for source in [
                MessageSource::Voice,
                MessageSource::Browser,
                MessageSource::Meeting,
                MessageSource::HeadsDown,
            ] {
                say(&app, reply(), MESSAGE, Some(source)).await;
            }
            let secret = "My key is sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
            say(&app, reply(), secret, None).await;
            say(&app, reply(), &"pasted ".repeat(400), None).await;
            say(&app, reply(), "I prefer tabs", None).await;
            assert_eq!(recorded(&app, SAVE).await["subject"], "I prefer tabs");
            assert_eq!(app.calls().len(), 1);
        }
    }
}
