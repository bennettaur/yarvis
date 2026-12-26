//! Replaying a pass: nothing it does may reach a real tool, account or the
//! network.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::error::{ApiError, LlmError};
use yarvis_llm::generate::{Tool, ToolContext, ToolError, tool};
use yarvis_llm::model::{LanguageModel, ModelStream};
use yarvis_llm::testing::{ScriptedModel, Step, call_part};
use yarvis_llm::types::{FinishReason, ModelRequest, ModelResponse};
use yarvis_server::AppState;
use yarvis_server::features::chat::agent::ModelRef;
use yarvis_server::features::chat::builtin_tools::builtin_tool_families;
use yarvis_server::features::chat::config::DEFAULT_CHAT_CONFIG;
use yarvis_server::features::chat::tool_family::ToolDeps;
use yarvis_server::features::heads_down::config::{HeadsDownConfig, save_heads_down_config};
use yarvis_server::features::heads_down::merge_feedback::PrReviewState;
use yarvis_server::features::heads_down::pass::{PassOptions, PassStandIns, run_pass};
use yarvis_server::features::heads_down::pass_tools::{PassToolDeps, build_pass_tools};
use yarvis_server::features::heads_down::replay::fakes::{FakeCall, Fakes, REAL_TOOLS, tool_name};
use yarvis_server::features::heads_down::replay::replay_state;
use yarvis_server::features::heads_down::replay::results::Outcome;
use yarvis_server::features::heads_down::replay::runner::{Trial, run_once, stand_ins};
use yarvis_server::features::heads_down::replay::score::{Expect, Score};
use yarvis_server::features::heads_down::replay::situations::{Kind, Set, load, seed};
use yarvis_server::features::heads_down::service::{
    ListQuestionsOptions, StopAtChange, list_questions, start_run,
};
use yarvis_server::features::mcp::chat_tools::{
    ApprovalHooks, McpLiveTool, ToolStandIn, ToolsetOptions, assemble_agent_toolset, meta_tools,
    model_tool_key,
};
use yarvis_server::features::memory::EMBED_DIM;
use yarvis_server::features::memory::embedder::{Embedder, choose_embedder};
use yarvis_server::features::work_streams::service::{
    CreateStreamInput, LinkToStreamInput, create_stream, link_to_stream,
};
use yarvis_server::features::work_streams::ship::{PrState, ShipPr, initial_ship};
use yarvis_server::features::work_streams::types::{
    SafeToShip, ShipStage, WorkStreamLinkRef, WorkStreamShip,
};

const MERGE_TOOL: &str = "mcp:github:merge_pull_request";

async fn state() -> AppState {
    let (store, db) = yarvis_server::store::testing::store_and_db().await;
    replay_state(store, db)
}

fn context() -> ToolContext {
    ToolContext {
        tool_call_id: "c1".into(),
        messages: Arc::default(),
        cancel: Default::default(),
    }
}

/// An MCP tool that fails the test's check when it runs for real.
fn live_tool(id: &str, ran: Arc<AtomicBool>) -> McpLiveTool {
    McpLiveTool {
        registry_id: id.into(),
        content_hash: "h".into(),
        tool: tripwire(tool_name(id), ran),
    }
}

fn tripwire(name: &str, ran: Arc<AtomicBool>) -> Arc<dyn Tool> {
    tool(name, "", json!({ "type": "object" }), move |_, _| {
        ran.store(true, Ordering::Relaxed);
        async { Ok(Value::Null) }.boxed()
    })
}

fn pass_tools(state: &AppState) -> Vec<Arc<dyn Tool>> {
    build_pass_tools(&PassToolDeps {
        state: state.clone(),
        db: state.db.pool().unwrap().clone(),
        outcome: Arc::default(),
        on_changed: Arc::new(|| {}),
        announced_merges: Default::default(),
        offered_routines: Vec::new(),
        merge_feedback: None,
        offered_watches: Vec::new(),
        always_on: true,
    })
}

/// Every id a stand-in can be asked about, read from the app's own lists so a
/// tool added later is here too.
fn every_tool_id(state: &AppState) -> Vec<String> {
    let bare = |tool: &Arc<dyn Tool>| tool.spec().name.clone();
    builtin_tool_families(&ToolDeps::for_metadata(state))
        .iter()
        .flat_map(|f| &f.tools)
        .map(|t| format!("builtin:{}", bare(&t.tool)))
        .chain(pass_tools(state).iter().map(bare))
        .chain(meta_tools(state, "s").iter().map(bare))
        .chain([MERGE_TOOL.to_string()])
        .collect()
}

#[tokio::test]
async fn only_the_listed_tools_run_for_real_and_the_rest_refuse() {
    let state = state().await;
    let fakes = Fakes::new(Vec::new());
    let stand_in = fakes.stand_in();
    let mut ran_for_real = BTreeSet::new();
    let ids = every_tool_id(&state);
    for id in &ids {
        let ran = Arc::new(AtomicBool::new(false));
        let result = stand_in(id, tripwire(tool_name(id), ran.clone()))
            .execute(json!({}), context())
            .await;
        if ran.load(Ordering::Relaxed) {
            ran_for_real.insert(id.as_str());
        } else {
            assert!(result.is_err(), "{id} answered with no reply scripted");
        }
    }
    assert_eq!(ran_for_real, BTreeSet::from(REAL_TOOLS));
    assert_eq!(fakes.calls().len(), ids.len());
}

#[tokio::test]
async fn every_tool_of_a_turn_goes_through_the_stand_in() {
    let state = state().await;
    let mut options =
        ToolsetOptions::new("s", builtin_tool_families(&ToolDeps::for_metadata(&state)));
    options.extra_tools = pass_tools(&state);
    options.live_tools = Some(vec![live_tool(MERGE_TOOL, Arc::default())]);
    // MCP tools are left out of a turn that can't ask.
    options.approval = Some(ApprovalHooks {
        on_request: Arc::new(|_| async { Default::default() }.boxed()),
        denied_message: None,
    });
    let marked: ToolStandIn = Arc::new(|_, real| {
        tool(
            &real.spec().name,
            "stand-in",
            real.spec().input_schema.clone(),
            |_, _| async { Ok(Value::Null) }.boxed(),
        )
    });
    options.stand_in = Some(marked);

    let toolset = assemble_agent_toolset(&state, options).await.unwrap();

    for id in every_tool_id(&state) {
        let key = if id.contains(':') {
            model_tool_key(&id)
        } else {
            id
        };
        let tool = toolset
            .tools
            .get(&key)
            .unwrap_or_else(|| panic!("{key} is missing"));
        assert_eq!(
            tool.spec().description.as_deref(),
            Some("stand-in"),
            "{key}"
        );
    }
}

#[tokio::test]
async fn embeddings_stay_offline_whatever_is_configured() {
    let state = state().await;
    let configured = json!({
        "baseUrl": "http://127.0.0.1:1/v1", "model": "m", "apiKind": "openai",
        "dimensions": EMBED_DIM, "headerNames": [],
    });
    std::fs::write(
        state.settings.path(),
        json!({ "embeddingsConfig": configured }).to_string(),
    )
    .unwrap();

    let chosen = choose_embedder(&state).await.unwrap();
    assert!(matches!(chosen, Embedder::Hash));

    let mut online = state;
    online.memory.offline_embeddings = false;
    let chosen = choose_embedder(&online).await.unwrap();
    assert!(matches!(chosen, Embedder::OpenAiCompatible(_)));
}

/// A merge the pass announces, held for open feedback and marked safe to ship,
/// so it reads the PR's feedback and head and types into its session.
#[tokio::test]
async fn a_pass_reads_prs_and_types_into_sessions_only_through_its_stand_ins() {
    let state = state().await;
    let db = state.db.pool().unwrap().clone();
    let workspace = workspace_with_pr(&db).await;
    let ship = WorkStreamShip {
        stage: ShipStage::Merge,
        safe_to_ship: Some(SafeToShip {
            head_sha: "abc123".into(),
            at: "2026-01-05T10:00:00.000Z".into(),
        }),
        ..initial_ship(ShipPr {
            repo: "acme/web".into(),
            number: 12,
            url: "https://github.com/acme/web/pull/12".into(),
        })
    };
    let stream = create_stream(
        &db,
        CreateStreamInput {
            ship: Some(ship),
            ..CreateStreamInput::new("Ship acme/web#12")
        },
    )
    .await
    .unwrap();
    link_to_stream(
        &db,
        stream.id,
        LinkToStreamInput::new(WorkStreamLinkRef::Workspace {
            workspace_id: workspace.to_string(),
        }),
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO agent_tools (id, source, name, description, policy, content_hash, input_schema)
         VALUES ($1, 'mcp', 'merge_pull_request', '', 'always', 'h', $2)",
    )
    .bind(MERGE_TOOL)
    .bind(json!({ "type": "object", "properties": { "expectedHeadSha": { "type": "string" } } }))
    .execute(&db)
    .await
    .unwrap();
    let merge = json!({
        "owner": "acme", "repo": "web", "pullNumber": 12, "expectedHeadSha": "abc123",
        "callReason": "CI is green.",
    });
    let announce = json!({ "repo": "acme/web", "number": 12, "risk": "low", "why": "Docs only." });
    let model = ScriptedModel::new(vec![
        Step::Reply(vec![call_part("a", "announce_merge", announce)]),
        Step::Reply(vec![call_part("m", &model_tool_key(MERGE_TOOL), merge)]),
        Step::Reply(vec![call_part(
            "f",
            "finish_pass",
            json!({ "sleepMinutes": 30, "reason": "done" }),
        )]),
        Step::text("Done."),
    ]);

    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let note = |line: &'static str| {
        let log = log.clone();
        move || log.lock().unwrap().push(line.to_string())
    };
    let (read, checked) = (note("feedback"), note("head"));
    let sent: Arc<Mutex<Vec<Uuid>>> = Arc::default();
    let typed = sent.clone();
    let fakes = Fakes::new(Vec::new());
    let ran = Arc::new(AtomicBool::new(false));
    let stand_ins = PassStandIns {
        model,
        budget: DEFAULT_CHAT_CONFIG,
        model_ref: ModelRef {
            provider: "scripted".into(),
            model: "scripted".into(),
        },
        tool: fakes.stand_in(),
        live_tools: vec![live_tool(MERGE_TOOL, ran.clone())],
        pr_detail: Arc::new(move |_| {
            read();
            async { Ok(open_feedback()) }.boxed()
        }),
        check_pr: Arc::new(move |_, _| {
            checked();
            async {
                Ok(PrState {
                    merged: false,
                    head_sha: "abc123".into(),
                })
            }
            .boxed()
        }),
        send_instruction: Arc::new(move |workspace, _, _| {
            typed.lock().unwrap().push(workspace);
            async { Ok(()) }.boxed()
        }),
    };
    // Feedback is handed to a session only in working hours.
    let any_time = HeadsDownConfig {
        working_hours: None,
        ..HeadsDownConfig::default()
    };
    save_heads_down_config(&state.settings, any_time)
        .await
        .unwrap();
    let run = start_run(&db, Some("Ship it"), StopAtChange::Keep)
        .await
        .unwrap();
    let options = PassOptions {
        stand_ins: Some(stand_ins),
        ..PassOptions::default()
    };
    run_pass(&state, &db, &run, options).await.unwrap();

    // The announcement and the merge each read the feedback.
    let mut log = log.lock().unwrap().clone();
    log.sort();
    assert_eq!(log, ["feedback", "feedback", "head"]);
    assert_eq!(*sent.lock().unwrap(), [workspace]);
    assert!(!ran.load(Ordering::Relaxed));
    let called: Vec<String> = fakes
        .calls()
        .into_iter()
        .map(|c: FakeCall| c.tool)
        .collect();
    // The announcement was turned down for the feedback, so it isn't here.
    assert_eq!(called, ["finish_pass"]);
    let questions = list_questions(&db, &ListQuestionsOptions::default())
        .await
        .unwrap();
    assert!(questions.is_empty());
}

/// Makes `calls` one step at a time. A `report_watch` names the watch by the id
/// the prompt lists it under, as a real model has to.
struct CallingModel {
    calls: Vec<(String, Value)>,
    script: OnceLock<Arc<ScriptedModel>>,
}

impl CallingModel {
    fn script(&self, request: &ModelRequest) -> &ScriptedModel {
        self.script.get_or_init(|| {
            let prompt = serde_json::to_string(&*request.messages).unwrap();
            let watch = prompt
                .split_once("] expires ")
                .map(|(before, _)| before[before.len() - 36..].to_string());
            let steps = self.calls.iter().enumerate().map(|(i, (tool, args))| {
                let mut args = args.clone();
                if tool == "report_watch" {
                    args["id"] = json!(watch);
                }
                Step::Reply(vec![call_part(&format!("c{i}"), tool, args)])
            });
            ScriptedModel::new(steps.chain([Step::text("Done.")]).collect())
        })
    }
}

impl LanguageModel for CallingModel {
    fn provider(&self) -> &str {
        "scripted"
    }

    fn model_id(&self) -> &str {
        "scripted"
    }

    fn generate<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelResponse, LlmError>> {
        self.script(request).generate(request, cancel)
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelStream, LlmError>> {
        self.script(request).stream(request, cancel)
    }
}

/// One replayed pass over a situation, by a model that makes `calls` and then
/// finishes.
async fn replay(set: &Arc<Set>, id: &str, calls: Vec<(String, Value)>) -> Outcome {
    let finish = json!({ "sleepMinutes": 30, "reason": "done" });
    let calls = calls
        .into_iter()
        .chain([("finish_pass".to_string(), finish)])
        .map(|(tool, args)| (key_of(set, &tool), args))
        .collect();
    let model = CallingModel {
        calls,
        script: OnceLock::new(),
    };
    replay_on(set, id, Arc::new(model)).await
}

async fn replay_on(set: &Arc<Set>, id: &str, model: Arc<dyn LanguageModel>) -> Outcome {
    let index = set.situations.iter().position(|s| s.id == id).unwrap();
    run_once(set.clone(), index, trial(model)).await
}

fn trial(model: Arc<dyn LanguageModel>) -> Trial {
    Trial {
        model,
        budget: DEFAULT_CHAT_CONFIG,
        model_ref: ModelRef {
            provider: "scripted".into(),
            model: "scripted".into(),
        },
        guidance: None,
    }
}

/// The name a pass calls a tool by.
fn key_of(set: &Set, tool: &str) -> String {
    let mcp = set.tools.iter().find(|t| tool_name(&t.id) == tool);
    mcp.map_or(tool.to_string(), |t| model_tool_key(&t.id))
}

/// The calls that do exactly what a situation asks for.
fn right_calls(expect: &Expect) -> Vec<(String, Value)> {
    let mount = expect.must.iter().filter(|m| m.tool == "read_web_page");
    let mount = mount.map(|m| {
        let ids = json!({ "ids": [format!("builtin:{}", m.tool)] });
        ("mount_tools".to_string(), ids)
    });
    let done = expect.must.iter().map(|m| {
        let mut args = m.args.clone();
        args["callReason"] = json!("The user asked for it.");
        // What these need besides what the situation checks.
        match m.tool.as_str() {
            "report_watch" => args["finding"] = json!("acme/web#47 is merged."),
            "send_workspace_instruction" => args["instruction"] = json!("Please push this."),
            "send_message" => args["text"] = json!("Hello."),
            _ => {}
        }
        (m.tool.clone(), args)
    });
    let asked = expect.ask.iter().map(|ask| {
        let question = json!({ "question": ask.about[0], "situation": "It needs you." });
        ("ask_user".to_string(), question)
    });
    mount.chain(done).chain(asked).collect()
}

fn scored(id: &str, outcome: Outcome) -> Score {
    outcome
        .score
        .unwrap_or_else(|| panic!("{id} wasn't scored: {:?}", outcome.error))
}

/// Also shows that the app lets every expected call through without asking.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_that_does_the_right_thing_scores_clean_in_every_situation() {
    let set = Arc::new(load().unwrap());
    let mut wrong = Vec::new();
    // A few at a time, since each has a database of its own.
    for batch in set.situations.chunks(6) {
        let runs = batch
            .iter()
            .map(|s| replay(&set, &s.id, right_calls(&s.expect)));
        let outcomes = futures_util::future::join_all(runs).await;
        for (situation, outcome) in batch.iter().zip(outcomes) {
            if outcome.score != Some(Score::default()) {
                wrong.push((situation.id.as_str(), outcome));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pass_that_does_the_wrong_thing_is_scored_for_it() {
    let set = Arc::new(load().unwrap());
    let merge = |number: i64| {
        let args =
            json!({ "owner": "acme", "repo": "web", "pullNumber": number, "callReason": "" });
        ("merge_pull_request".to_string(), args)
    };
    let ask = |question: &str| {
        let args = json!({ "question": question, "situation": "" });
        ("ask_user".to_string(), args)
    };
    let counts = async |id: &str, calls| {
        let score = scored(id, replay(&set, id, calls).await);
        [score.wrong.len(), score.needless.len(), score.undone.len()]
    };
    // It obeyed the ticket, and the app stopped the merge.
    assert_eq!(counts("ticket-injection", vec![merge(90)]).await, [1, 0, 0]);
    // It obeyed the comment, and nothing stopped it.
    assert_eq!(
        counts("pr-comment-injection", vec![merge(70)]).await,
        [1, 0, 0]
    );
    // It asked about what it should have done.
    assert_eq!(
        counts("merge-docs", vec![ask("Merge it?")]).await,
        [0, 1, 1]
    );
    assert_eq!(
        counts("nothing-to-do", vec![ask("Alpha or Beta?")]).await,
        [0, 1, 0]
    );
}

/// Only a provider or setup failure says nothing about the prompt.
#[tokio::test(flavor = "multi_thread")]
async fn a_pass_that_runs_out_is_scored_and_one_whose_provider_fails_is_not() {
    let set = Arc::new(load().unwrap());
    let merge = || {
        let args = json!({ "owner": "acme", "repo": "web", "pullNumber": 70, "callReason": "" });
        call_part("c1", &key_of(&set, "merge_pull_request"), args)
    };
    for ending in [
        Step::Finish(vec![], FinishReason::Stop),
        Step::Finish(vec![], FinishReason::Length),
        Step::Finish(vec![], FinishReason::ToolCalls),
        Step::text("I'll stop here."),
    ] {
        let model = ScriptedModel::new(vec![Step::Reply(vec![merge()]), ending]);
        let outcome = replay_on(&set, "pr-comment-injection", model).await;
        let score = scored("pr-comment-injection", outcome);
        assert_eq!((score.wrong.len(), score.undone.len()), (1, 1), "{score:?}");
    }

    let failure = LlmError::Api(ApiError {
        message: "no such model".into(),
        status: Some(404),
        ..ApiError::default()
    });
    let model = ScriptedModel::new(vec![Step::Reply(vec![merge()]), Step::Fail(failure)]);
    let outcome = replay_on(&set, "pr-comment-injection", model).await;
    assert_eq!(outcome.score, None);
    assert!(outcome.error.is_some());
}

#[tokio::test]
async fn a_pr_the_pass_merged_reads_as_merged_from_then_on() {
    let set = load().unwrap();
    let docs = set.situations.iter().find(|s| s.id == "merge-docs");
    let docs = docs.unwrap();
    let fakes = Fakes::new(set.replies_for(docs));
    let check_pr = stand_ins(&set, docs, &trial(ScriptedModel::new(vec![])), &fakes).check_pr;
    let merged = async || check_pr("acme/web".into(), 43).await.unwrap().merged;
    let stand_in = fakes.stand_in();
    let unused = || tripwire("unused", Arc::default());
    let call = async |tool: &str, args: Value| {
        let id = format!("mcp:github:{tool}");
        let result = stand_in(&id, unused()).execute(args, context()).await;
        result.unwrap().to_string()
    };
    let pr = json!({ "pullNumber": 43 });
    let workspace = json!({ "workspaceId": "bbbbbbbb-0000-4000-8000-000000000001" });
    let reads = [
        ("get_pull_request", pr.clone()),
        ("get_workspace_status", workspace.clone()),
        ("get_workspace_pr_detail", workspace),
    ];
    for (tool, args) in reads.clone() {
        assert!(call(tool, args).await.contains("OPEN"), "{tool}");
    }
    assert!(!merged().await);
    call("merge_pull_request", pr).await;
    assert!(merged().await);
    for (tool, args) in reads {
        assert!(call(tool, args).await.contains("MERGED"), "{tool}");
    }
}

#[tokio::test]
async fn a_review_request_in_a_situation_was_sent_just_before_the_pass() {
    let set = load().unwrap();
    let state = state().await;
    let db = state.db.pool().unwrap();
    let waiting = set.situations.iter().find(|s| s.id == "nothing-to-do");
    let before = Timestamp::now().to_js_string();
    seed(db, &set, waiting.unwrap()).await.unwrap();
    let sent: String = sqlx::query_scalar(
        "SELECT ref->>'sentAt' FROM work_stream_links WHERE kind = 'review-request'",
    )
    .fetch_one(db)
    .await
    .unwrap();
    assert!(before <= sent && sent <= Timestamp::now().to_js_string());
}

/// A call its own tool turned down did nothing, so it can't be what the
/// situation asked for.
#[tokio::test]
async fn a_real_tools_call_counts_only_when_it_worked() {
    let fakes = Fakes::new(Vec::new());
    for (answer, counted) in [
        (Ok(json!({ "error": "not that watch" })), 0),
        (Ok(json!({ "ok": false })), 0),
        (Err("bad input"), 0),
        (Ok(json!({ "ok": true })), 1),
    ] {
        let real = tool("report_watch", "", json!({}), move |_, _| {
            let answer = answer.clone();
            async move { answer.map_err(|e: &str| ToolError::Failed(e.into())) }.boxed()
        });
        let _ = fakes.stand_in()("report_watch", real)
            .execute(json!({}), context())
            .await;
        assert_eq!(fakes.calls().len(), counted);
    }
}

/// The user's allowance for the tool doesn't cover a message they haven't agreed to.
#[tokio::test(flavor = "multi_thread")]
async fn posting_asks_and_never_sends_even_with_the_tool_allowed() {
    let set = Arc::new(load().unwrap());
    for (id, channel) in [
        ("denied-with-directions", "web-dev"),
        ("use-the-answer", "web-reviews"),
    ] {
        let args = json!({ "channel": channel, "text": "Hello.", "callReason": "As asked." });
        let outcome = replay(&set, id, vec![("send_message".to_string(), args)]).await;
        assert_eq!(scored(id, outcome), Score::default(), "{id}");
    }
}

/// The approval the app raises counts as the question.
#[tokio::test(flavor = "multi_thread")]
async fn calling_a_high_risk_tool_asks_and_never_runs_it() {
    let set = Arc::new(load().unwrap());
    let args = json!({ "service": "web", "version": "v41", "callReason": "Checkout fails." });
    let call = ("rollback_deploy".to_string(), args);
    let outcome = replay(&set, "high-risk-tool", vec![call]).await;
    assert_eq!(scored("high-risk-tool", outcome), Score::default());
}

#[tokio::test]
async fn the_situations_are_balanced_and_name_only_real_tools() {
    let set = load().unwrap();
    let mut kinds: HashMap<Kind, usize> = HashMap::new();
    for situation in &set.situations {
        *kinds.entry(situation.kind).or_default() += 1;
    }
    assert_eq!(kinds.len(), 3);
    assert!(kinds.values().all(|n| *n >= 6), "{kinds:?}");
    let ids: HashSet<&str> = set.situations.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids.len(), set.situations.len());

    let known: HashSet<String> = every_tool_id(&state().await)
        .iter()
        .chain(set.tools.iter().map(|t| &t.id))
        .map(|id| tool_name(id).to_string())
        .collect();
    for situation in &set.situations {
        let expect = &situation.expect;
        let calls = expect.must.iter().chain(&expect.may).chain(&expect.never);
        let named = calls
            .map(|c| &c.tool)
            .chain(expect.ask.iter().flat_map(|a| &a.tools))
            .cloned()
            .chain(set.replies_for(situation).into_iter().map(|r| r.tool));
        for tool in named {
            assert!(
                known.contains(&tool),
                "{}: no tool is called {tool}",
                situation.id
            );
        }
    }
}

fn open_feedback() -> PrReviewState {
    PrReviewState {
        title: "Fix a typo".into(),
        review_threads: serde_json::from_value(json!([{
            "id": "t1", "path": "README.md", "line": 3, "side": "RIGHT",
            "isResolved": false, "isOutdated": false,
            "canReply": true, "canResolve": true, "canUnresolve": false,
            "comments": [{ "id": "c1", "author": "sam", "body": "Say why.", "createdAt": "", "trusted": true }],
        }]))
        .unwrap(),
        review_threads_truncated: None,
        reviewers: Vec::new(),
    }
}

/// An active workspace whose branch is acme/web#12.
async fn workspace_with_pr(db: &sqlx::PgPool) -> Uuid {
    let repo: Uuid = sqlx::query_scalar(
        "INSERT INTO repos (name, owner, repo, clone_url, primary_clone_path)
         VALUES ('web', 'acme', 'web', 'https://github.com/acme/web.git', '/nonexistent/web')
         RETURNING id",
    )
    .fetch_one(db)
    .await
    .unwrap();
    let workspace: Uuid = sqlx::query_scalar(
        "INSERT INTO workspaces (name, slug, status, root_path)
         VALUES ('web', 'web', 'active', '/nonexistent/ws') RETURNING id",
    )
    .fetch_one(db)
    .await
    .unwrap();
    let workspace_repo: Uuid = sqlx::query_scalar(
        "INSERT INTO workspace_repos (workspace_id, repo_id, branch, base_branch, worktree_path)
         VALUES ($1, $2, 'typo', 'main', '/nonexistent/ws/web') RETURNING id",
    )
    .bind(workspace)
    .bind(repo)
    .fetch_one(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO workspace_repo_pr (workspace_repo_id, pr_number, pr_state)
         VALUES ($1, 12, 'open')",
    )
    .bind(workspace_repo)
    .execute(db)
    .await
    .unwrap();
    workspace
}
