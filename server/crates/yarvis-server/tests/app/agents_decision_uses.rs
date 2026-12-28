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
    use yarvis_server::features::agents::decide::{decision_model_config, judge};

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
        raise_from(app, AttentionSource::ChatAgent, kind, "scheduled-task:1").await
    }

    async fn raise_from(
        app: &App,
        source: AttentionSource,
        kind: AttentionKind,
        key: &str,
    ) -> AttentionItem {
        create_attention(
            app.api.db(),
            NewAttention {
                session_key: Some(key.into()),
                body: Some("All 40 checks passed".into()),
                ..NewAttention::new(source, kind, AttentionCategory::Build, "Checks finished")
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
        // A question asked while it was off would have come before this one.
        app.decision_model_with(json!({ "triageAttention": "trial" }))
            .await;
        raise(&app, AttentionKind::Message).await;
        recorded(&app, TRIAGE).await;
        assert_eq!(app.calls().len(), 1);
    }

    #[tokio::test]
    async fn the_list_says_an_item_is_still_being_decided() {
        let app = app_with(json!({ "triageAttention": "on" })).await;
        app.stuck();
        let mut stream = Stream::open(&app.api).await;
        raise(&app, AttentionKind::Info).await;
        assert_eq!(stream.next().await["item"]["deciding"], true);
        let (_, listed) = app.api.get("/api/attention?status=pending").await;
        assert_eq!(listed[0]["deciding"], true);
    }

    #[tokio::test]
    async fn a_quiet_item_raised_again_is_no_longer_quiet() {
        let app = app_with(json!({ "triageAttention": "on" })).await;
        answer(&app, "quiet");
        let mut stream = Stream::open(&app.api).await;
        let item = raise(&app, AttentionKind::Info).await;
        while stream.next().await["item"]["quiet"] == false {}
        let again = raise(&app, AttentionKind::Info).await;
        assert_eq!(again.id, item.id);
        let mut frame = stream.next().await;
        while frame["item"]["quiet"] == true {
            frame = stream.next().await;
        }
        assert_eq!(frame["item"].get("deciding"), None);
        assert_eq!(app.calls().len(), 1);
    }

    #[tokio::test]
    async fn an_answer_about_replaced_text_quiets_nothing() {
        use yarvis_server::features::agents::decide::decision_model_config;
        use yarvis_server::features::attention::triage::triage;

        let app = app_with(json!({ "triageAttention": "on" })).await;
        answer(&app, "quiet");
        let judged = raise(&app, AttentionKind::Info).await;
        raise(&app, AttentionKind::Info).await;
        let config = decision_model_config(app.state()).await;
        triage(app.state(), &config, &judged).await;
        let record = recorded(&app, TRIAGE).await;
        assert_eq!(record["choice"], "quiet");
        assert_eq!(record["acted"], false);
        let (_, listed) = app.api.get("/api/attention").await;
        assert_eq!(listed[0]["quiet"], false);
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
        // The app raises some go-ahead requests and warnings as these, and a
        // Claude Code session that stopped may have asked something.
        for (source, kind) in [
            (AttentionSource::System, AttentionKind::Info),
            (AttentionSource::System, AttentionKind::Error),
            (AttentionSource::System, AttentionKind::Message),
            (AttentionSource::ClaudeHook, AttentionKind::Completed),
        ] {
            raise_from(&app, source, kind, "other:1").await;
            let mut frame = stream.next().await;
            while frame["item"]["status"] != "pending" {
                frame = stream.next().await;
            }
            assert_eq!(frame["item"].get("deciding"), None, "{source:?} {kind:?}");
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
        async fn offers_the_closest_memory_however_many_others_share_its_words() {
            let (app, old) = with_old("on").await;
            answer(&app, "m1");
            // Old enough that its strength is at the floor.
            sqlx::query(
                "UPDATE memories SET confirmed_at = now() - interval '40 years' WHERE id = $1",
            )
            .bind(old)
            .execute(app.api.db())
            .await
            .unwrap();
            // As many as the check reads, holding every word but far in meaning.
            for _ in 0..6 {
                let far = MemoryWrite {
                    search_text: Some("Acme".into()),
                    ..MemoryWrite::default()
                };
                store(&app).add(&Embedder::Hash, NEW, far).await.unwrap();
            }
            let (_, replaced) = remember(&app, NEW, MemoryWrite::default()).await;
            assert_eq!(replaced, Some(old));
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
            let soon = Some(chrono::Utc::now() + chrono::Duration::days(5));
            let this_week = MemoryWrite {
                valid_until: soon,
                ..MemoryWrite::default()
            };
            assert_eq!(remember(&app, NEW, this_week).await.1, None);
            let next_week = MemoryWrite {
                valid_from: soon,
                ..MemoryWrite::default()
            };
            assert_eq!(remember(&app, NEW, next_week).await.1, None);
            assert!(app.calls().is_empty());
        }

        #[tokio::test]
        async fn asks_nothing_when_off_or_about_a_credential() {
            const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
            let (app, _) = with_old("off").await;
            answer(&app, "m1");
            assert_eq!(remember(&app, NEW, MemoryWrite::default()).await.1, None);
            app.decision_model_with(json!({ "decideMemory": "on" }))
                .await;
            let keyed = format!("{NEW} with key {KEY}");
            assert_eq!(remember(&app, &keyed, MemoryWrite::default()).await.1, None);
            assert!(app.calls().is_empty());
        }

        // Text from a page, a meeting or a specialist's run isn't the user's,
        // so it may add a memory but never take one out of recall.
        #[tokio::test]
        async fn the_remember_tool_replaces_only_for_the_users_own_turn() {
            use std::sync::Arc;
            use std::sync::atomic::Ordering;
            use yarvis_server::features::chat::tool_family::{ToolDeps, UntrustedReads};

            type Setup = fn(&mut ToolDeps);
            let untrusted: [Setup; 3] = [
                |deps| deps.specialist_run = true,
                |deps| {
                    deps.untrusted_reads = Arc::new(UntrustedReads {
                        message_is_meeting: true,
                        ..UntrustedReads::default()
                    });
                },
                |deps| {
                    deps.untrusted_reads
                        .has_read_web_page
                        .store(true, Ordering::Relaxed);
                },
            ];
            for setup in untrusted {
                let (app, _) = with_old("on").await;
                answer(&app, "m1");
                let mut deps = crate::tool_families::deps(&app.api, "s");
                setup(&mut deps);
                let family = yarvis_server::features::memory::tools::tools(&deps);
                let out = crate::tool_families::call(
                    &family,
                    "remember",
                    json!({ "content": NEW, "kind": "fact" }),
                )
                .await;
                assert_eq!(out.get("supersededId"), None);
                assert!(app.calls().is_empty());
                assert_eq!(current(&app).await, [NEW, OLD]);
            }

            let (app, old) = with_old("on").await;
            answer(&app, "m1");
            let deps = crate::tool_families::deps(&app.api, "s");
            let family = yarvis_server::features::memory::tools::tools(&deps);
            sqlx::query(
                "INSERT INTO memory_entities (memory_id, type, name) \
                 VALUES ($1, 'organization', 'Acme')",
            )
            .bind(old)
            .execute(app.api.db())
            .await
            .unwrap();
            let out = crate::tool_families::call(
                &family,
                "remember",
                json!({ "content": NEW, "kind": "fact", "entities": [] }),
            )
            .await;
            assert_eq!(out["supersededId"], old.to_string());
            // It keeps what the replaced memory named when it lists nothing.
            let names: Vec<String> =
                sqlx::query_scalar("SELECT name FROM memory_entities WHERE memory_id::text = $1")
                    .bind(out["id"].as_str())
                    .fetch_all(app.api.db())
                    .await
                    .unwrap();
            assert_eq!(names, ["Acme"]);
            assert_eq!(current(&app).await, [NEW]);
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
                Step::text(&format!("fact: {NEW}\norganization: payments team")),
            ]);
            say(&app, model, MESSAGE, None).await;
            let record = recorded(&app, SAVE).await;
            assert_eq!(record["acted"], true);
            let named: Vec<(String, String)> =
                sqlx::query_as("SELECT type, name FROM memory_entities")
                    .fetch_all(app.api.db())
                    .await
                    .unwrap();
            assert_eq!(named, [("organization".into(), "payments team".into())]);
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
                Step::Reply(vec![call_part(
                    "c1",
                    "remember",
                    json!({ "content": NEW, "callReason": "To keep it." }),
                )]),
                Step::text("Noted."),
                Step::text("fact: Another fact"),
            ]);
            say(&app, model, MESSAGE, None).await;
            let record = recorded(&app, SAVE).await;
            assert_eq!(record["acted"], false);
            assert_eq!(record["outcome"], "saved");
            assert_eq!(current(&app).await, [NEW]);
        }

        // A `remember` that failed was still the assistant's call to make.
        #[tokio::test]
        async fn on_leaves_a_turn_whose_own_save_failed_alone() {
            let app = app_with(json!({ "decideMemory": "on" })).await;
            seed_remember(&app).await;
            answer(&app, "save");
            let model = ScriptedModel::new(vec![
                Step::Reply(vec![call_part(
                    "c1",
                    "remember",
                    json!({ "callReason": "To keep it." }),
                )]),
                Step::text("That didn't work."),
                Step::text(&format!("fact: {NEW}")),
            ]);
            say(&app, model, MESSAGE, None).await;
            let record = recorded(&app, SAVE).await;
            assert_eq!(record["acted"], false);
            assert_eq!(record["outcome"], "not-saved");
            assert!(current(&app).await.is_empty());
        }

        #[tokio::test]
        async fn on_saves_nothing_from_a_chat_deleted_meanwhile() {
            use yarvis_server::features::memory::auto::{FinishedTurn, MemoryUse, consider_turn};

            let app = app_with(json!({ "decideMemory": "on" })).await;
            answer(&app, "save");
            let model = ScriptedModel::new(vec![Step::text(&format!("fact: {NEW}"))]);
            consider_turn(FinishedTurn {
                state: app.state().clone(),
                model: model.clone(),
                session_id: Uuid::new_v4(),
                message_id: Uuid::new_v4(),
                message: MESSAGE.into(),
                memory_use: MemoryUse::of(&[]),
            })
            .await;
            assert_eq!(model.requests().len(), 1);
            assert!(current(&app).await.is_empty());
        }

        #[tokio::test]
        async fn off_asks_nothing() {
            let app = app_with(json!({})).await;
            answer(&app, "save");
            let reply = || ScriptedModel::new(vec![Step::text("ok")]);
            say(&app, reply(), MESSAGE, None).await;
            app.decision_model_with(json!({ "decideMemory": "trial" }))
                .await;
            say(&app, reply(), "I prefer tabs", None).await;
            assert_eq!(recorded(&app, SAVE).await["subject"], "I prefer tabs");
            assert_eq!(app.calls().len(), 1);
        }

        #[tokio::test]
        async fn saves_nothing_on_trial_or_without_a_clear_yes() {
            for (mode, reply) in [("trial", Some("save")), ("on", Some("skip")), ("on", None)] {
                let app = app_with(json!({ "decideMemory": mode })).await;
                match reply {
                    Some(choice) => answer(&app, choice),
                    None => app.answering(None),
                }
                // The second reply is what it would save if it wrongly went on.
                let model = ScriptedModel::new(vec![
                    Step::text("Nothing much."),
                    Step::text(&format!("fact: {NEW}")),
                ]);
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
