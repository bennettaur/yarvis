//! Driven through `execute` directly, over a registry built in memory:
//! going through a model would test the provider, not the gate. The
//! registry's own reads and the built-in seeding are covered in
//! `tests/app/chat_toolset.rs` against Postgres.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use yarvis_llm::generate::{GenerateOptions, generate_text, tool};
use yarvis_llm::schema::input_schema;

use super::*;
use crate::features::agent_tools::risk::ToolRisk;
use crate::features::agent_tools::store::ToolSource;
use crate::features::chat::tool_family::FamilyTool;
use crate::features::mcp::mounted_tools::MOUNT_TTL;
use crate::features::pr::testing::{ScriptedModel, says};

const SERVER_ID: &str = "11111111-1111-4111-8111-111111111111";

fn ask_id() -> String {
    format!("mcp:{SERVER_ID}:write_page")
}

fn auto_id() -> String {
    format!("mcp:{SERVER_ID}:search_pages")
}

fn fake(name: &str) -> Arc<dyn Tool> {
    let ran = name.to_string();
    tool(
        name,
        name,
        json!({ "type": "object", "properties": {}, "additionalProperties": false }),
        move |_, _| {
            let ran = ran.clone();
            async move { Ok(json!({ "ran": ran })) }.boxed()
        },
    )
}

fn row(id: &str, policy: ToolPolicy, approval: ToolApproval) -> RegistryTool {
    let builtin = id.strip_prefix("builtin:");
    RegistryTool {
        id: id.to_string(),
        source: if builtin.is_some() {
            ToolSource::Builtin
        } else {
            ToolSource::Mcp
        },
        server_id: builtin.is_none().then(|| SERVER_ID.to_string()),
        name: model_tool_key(id),
        description: String::new(),
        input_schema: None,
        policy,
        approval,
        suggested_risk: None,
        confirmed_risk: None,
        content_hash: String::new(),
        created_at: yarvis_db::Timestamp::now(),
        updated_at: yarvis_db::Timestamp::now(),
    }
}

fn family(tools: Vec<FamilyTool>) -> Vec<ToolFamily> {
    vec![ToolFamily {
        name: "test",
        policy: ToolPolicy::Always,
        tools,
    }]
}

fn context(id: &str) -> ToolContext {
    ToolContext {
        tool_call_id: id.to_string(),
        messages: Arc::new(Vec::new()),
        cancel: CancellationToken::new(),
    }
}

/// Hooks that record which ids asked and answer with `approve`.
fn answering(approvals: &ToolApprovals, approve: bool) -> (ApprovalHooks, Arc<Mutex<Vec<String>>>) {
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = asked.clone();
    let approvals = approvals.clone();
    let hooks = ApprovalHooks {
        on_request: Arc::new(move |request| {
            record.lock().unwrap().push(request.id.clone());
            approvals.resolve(&request.approval_id, approve);
            Box::pin(async { ApprovalRequested::default() })
        }),
        denied_message: None,
    };
    (hooks, asked)
}

fn asked_of(asked: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    asked.lock().unwrap().clone()
}

struct Built {
    toolset: AgentToolset,
    mounted: MountedTools,
}

fn build(registry: &[RegistryTool], options: ToolsetOptions, approvals: &ToolApprovals) -> Built {
    build_trusting(&[], registry, options, approvals)
}

fn build_trusting(
    trusted: &[&str],
    registry: &[RegistryTool],
    options: ToolsetOptions,
    approvals: &ToolApprovals,
) -> Built {
    let live = options.live_tools.clone().unwrap_or_default();
    let mounted = MountedTools::default();
    let toolset = build_toolset(
        registry,
        &trusted.iter().map(|id| id.to_string()).collect(),
        options,
        live,
        vec![
            fake("search_tools"),
            fake("mount_tools"),
            fake("unmount_tools"),
        ],
        mounted.clone(),
        approvals.clone(),
    );
    Built { toolset, mounted }
}

fn names(set: &ToolSet, keys: &[&str]) -> Vec<String> {
    keys.iter()
        .filter(|k| set.get(k).is_some())
        .map(|k| k.to_string())
        .collect()
}

async fn run(set: &ToolSet, key: &str, args: Value, call: &str) -> Value {
    set.get(key)
        .unwrap_or_else(|| panic!("{key} not in the set"))
        .execute(args, context(call))
        .await
        .unwrap()
}

mod model_tool_key {
    use super::*;

    const SERVER: &str = "907bd56b-f417-419e-92db-2f1e4e1aa0ce";

    fn provider_safe(key: &str) -> bool {
        (1..=64).contains(&key.len())
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    }

    #[test]
    fn keeps_a_builtins_bare_name() {
        assert_eq!(model_tool_key("builtin:create_task"), "create_task");
    }

    #[test]
    fn keeps_a_github_length_mcp_tool_name_readable_and_provider_safe() {
        let key = model_tool_key(&format!("mcp:{SERVER}:github__update_pull_request"));
        assert!(provider_safe(&key));
        assert!(key.ends_with("_github__update_pull_request"));
    }

    #[test]
    fn replaces_characters_providers_refuse_in_a_tool_name() {
        let key = model_tool_key(&format!("mcp:{SERVER}:pages.search"));
        let re = regex::Regex::new("^mcp_[0-9a-f]{12}_pages_search$").unwrap();
        assert!(re.is_match(&key), "{key}");
    }

    #[test]
    fn gives_distinct_keys_to_names_that_only_differ_past_the_cut() {
        let stem = "x".repeat(60);
        let a = model_tool_key(&format!("mcp:{SERVER}:{stem}_a"));
        assert_eq!(a.len(), 64);
        assert_ne!(a, model_tool_key(&format!("mcp:{SERVER}:{stem}_b")));
    }

    #[test]
    fn gives_distinct_keys_to_the_same_tool_name_on_two_servers() {
        assert_ne!(
            model_tool_key(&format!("mcp:{SERVER}:search")),
            model_tool_key("mcp:11111111-1111-4111-8111-111111111111:search")
        );
    }

    #[test]
    fn hashes_the_whole_registry_id_as_the_sidecar_did() {
        // The first 12 hex characters of sha256 of the id.
        assert_eq!(
            model_tool_key(&format!("mcp:{SERVER}:pages.search")),
            "mcp_8049490ef77f_pages_search"
        );
    }
}

mod conditional_approval {
    use super::*;

    /// Some providers call every first tool call `call_0`.
    #[tokio::test]
    async fn an_answer_cant_reach_a_later_call_with_the_same_provider_id() {
        let approvals = ToolApprovals::default();
        let ids: Arc<Mutex<Vec<String>>> = Arc::default();
        let (record, answer) = (ids.clone(), approvals.clone());
        let hooks = ApprovalHooks {
            on_request: Arc::new(move |request| {
                let mut ids = record.lock().unwrap();
                if let Some(earlier) = ids.last() {
                    assert!(!answer.resolve(earlier, true));
                }
                ids.push(request.approval_id.clone());
                answer.resolve(&request.approval_id, false);
                Box::pin(async { ApprovalRequested::default() })
            }),
            denied_message: None,
        };
        let fetch = wrap_tool_with_approval("fetch", inner(), hooks, None, approvals);
        for _ in 0..2 {
            let result = fetch
                .execute(reasoned("https://x.test/"), context("call_0"))
                .await
                .unwrap();
            assert_eq!(result["denied"], true);
        }
        let ids = ids.lock().unwrap();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
    }

    fn inner() -> Arc<dyn Tool> {
        tool(
            "fetch",
            "fetch",
            json!({
                "type": "object",
                "properties": { "url": { "type": "string" } },
                "required": ["url"],
            }),
            |args, _| async move { Ok(json!({ "ran": args["url"] })) }.boxed(),
        )
    }

    fn needs_approval() -> NeedsApproval {
        Arc::new(|args| args["url"] != "https://given.test/")
    }

    fn reasoned(url: &str) -> Value {
        json!({ "url": url, "callReason": "The user asked" })
    }

    #[tokio::test]
    async fn runs_without_asking_when_the_condition_doesnt_hold() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let wrapped = wrap_tool_with_conditional_approval(
            "read_web_page",
            inner(),
            Some(hooks),
            needs_approval(),
            None,
            approvals,
        );
        let result = wrapped
            .execute(reasoned("https://given.test/"), context("cond-1"))
            .await;
        assert_eq!(result, Ok(json!({ "ran": "https://given.test/" })));
        assert!(asked_of(&asked).is_empty());
    }

    #[tokio::test]
    async fn asks_when_it_does_and_shows_the_user_the_arguments() {
        let approvals = ToolApprovals::default();
        let shown: Arc<Mutex<Vec<Value>>> = Arc::default();
        let record = shown.clone();
        let answer = approvals.clone();
        let hooks = ApprovalHooks {
            on_request: Arc::new(move |request| {
                record.lock().unwrap().push(request.args.clone());
                answer.resolve(&request.approval_id, true);
                Box::pin(async { ApprovalRequested::default() })
            }),
            denied_message: None,
        };
        let wrapped = wrap_tool_with_conditional_approval(
            "read_web_page",
            inner(),
            Some(hooks),
            needs_approval(),
            None,
            approvals,
        );
        let result = wrapped
            .execute(reasoned("https://evil.test/?q=x"), context("cond-2"))
            .await;
        assert_eq!(result, Ok(json!({ "ran": "https://evil.test/?q=x" })));
        assert_eq!(
            *shown.lock().unwrap(),
            vec![json!({ "url": "https://evil.test/?q=x" })]
        );
    }

    #[tokio::test]
    async fn does_not_run_when_the_user_denies() {
        let approvals = ToolApprovals::default();
        let (hooks, _) = answering(&approvals, false);
        let wrapped = wrap_tool_with_conditional_approval(
            "read_web_page",
            inner(),
            Some(hooks),
            needs_approval(),
            None,
            approvals,
        );
        let result = wrapped
            .execute(reasoned("https://evil.test/"), context("cond-3"))
            .await;
        assert_eq!(
            result,
            Ok(json!({ "denied": true, "message": "The user denied this tool call." }))
        );
    }

    #[tokio::test]
    async fn refuses_rather_than_runs_when_the_surface_cant_ask() {
        let wrapped = wrap_tool_with_conditional_approval(
            "read_web_page",
            inner(),
            None,
            needs_approval(),
            None,
            ToolApprovals::default(),
        );
        let refused = wrapped
            .execute(reasoned("https://evil.test/"), context("cond-4"))
            .await
            .unwrap();
        assert_eq!(refused["needsApproval"], json!(true));
        let ran = wrapped
            .execute(reasoned("https://given.test/"), context("cond-5"))
            .await;
        assert_eq!(ran, Ok(json!({ "ran": "https://given.test/" })));
    }

    #[tokio::test]
    async fn checks_the_condition_on_each_call_so_it_can_change_partway_through_a_turn() {
        let tainted = Arc::new(AtomicBool::new(false));
        let flag = tainted.clone();
        let wrapped = wrap_tool_with_conditional_approval(
            "delete_task",
            inner(),
            None,
            Arc::new(move |_| flag.load(Ordering::Relaxed)),
            None,
            ToolApprovals::default(),
        );
        assert_eq!(
            wrapped.execute(reasoned("a"), context("cond-6")).await,
            Ok(json!({ "ran": "a" }))
        );
        tainted.store(true, Ordering::Relaxed);
        let refused = wrapped
            .execute(reasoned("b"), context("cond-7"))
            .await
            .unwrap();
        assert_eq!(refused["needsApproval"], json!(true));
    }

    #[tokio::test]
    async fn refuses_a_call_with_no_reason_or_missing_arguments_before_asking() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let wrapped = wrap_tool_with_approval("fetch", inner(), hooks, None, approvals);
        let no_reason = wrapped
            .execute(json!({ "url": "https://x.test/" }), context("cond-8"))
            .await;
        assert!(matches!(no_reason, Err(ToolError::InvalidInput(_))));
        let no_url = wrapped
            .execute(json!({ "callReason": "because" }), context("cond-9"))
            .await;
        assert!(matches!(no_url, Err(ToolError::InvalidInput(_))));
        assert!(asked_of(&asked).is_empty());
    }
}

mod assembly {
    use super::*;

    fn always_registry(names: &[&str]) -> Vec<RegistryTool> {
        names
            .iter()
            .map(|n| {
                row(
                    &format!("builtin:{n}"),
                    ToolPolicy::Always,
                    ToolApproval::Ask,
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn registers_builtins_and_meta_tools_and_activates_always_policy_tools() {
        let approvals = ToolApprovals::default();
        let (hooks, _) = answering(&approvals, true);
        let mut options = ToolsetOptions::new(
            "sess-a",
            family(vec![
                FamilyTool::plain(fake("create_task")),
                FamilyTool::plain(fake("remember")),
            ]),
        );
        options.approval = Some(hooks);
        let built = build(
            &always_registry(&["create_task", "remember"]),
            options,
            &approvals,
        );
        let tools = &built.toolset.tools;
        assert_eq!(
            names(tools, &["create_task", "search_tools", "mount_tools"]),
            ["create_task", "search_tools", "mount_tools"]
        );
        let active = (built.toolset.active_tools)(0).unwrap();
        assert!(active.contains(&"create_task".to_string()));
        assert!(active.contains(&"search_tools".to_string()));
    }

    #[test]
    fn offers_run_code_only_when_asked_with_only_the_tools_the_turn_offers() {
        let approvals = ToolApprovals::default();
        let registry = vec![
            row("builtin:list_tasks", ToolPolicy::Always, ToolApproval::Ask),
            row(
                "builtin:list_todos",
                ToolPolicy::Disabled,
                ToolApproval::Ask,
            ),
            row("builtin:list_alarms", ToolPolicy::Search, ToolApproval::Ask),
        ];
        let built = |code_mode| {
            let tools = ["list_tasks", "list_todos", "list_alarms"];
            let families = family(tools.map(|n| FamilyTool::plain(fake(n))).to_vec());
            let mut options = ToolsetOptions::new("sess-code", families);
            options.code_mode = code_mode;
            build(&registry, options, &approvals).toolset
        };
        let on = built(true);
        let active = (on.active_tools)(0).unwrap();
        assert!(active.contains(&RUN_CODE.to_string()));
        assert!(active.contains(&"list_tasks".to_string()));
        let run_code = on.tools.get(RUN_CODE).unwrap().spec();
        let description = run_code.description.clone().unwrap();
        assert!(description.contains("def list_tasks("));
        assert!(!description.contains("def list_todos("));
        assert!(!description.contains("def list_alarms("));

        let off = built(false);
        assert!(off.tools.get(RUN_CODE).is_none());
        let active = (off.active_tools)(0).unwrap();
        assert!(!active.contains(&RUN_CODE.to_string()));
    }

    #[tokio::test]
    async fn excludes_disabled_tools_and_gates_search_policy_tools_until_mounted() {
        let approvals = ToolApprovals::default();
        let registry = vec![
            row("builtin:create_task", ToolPolicy::Search, ToolApproval::Ask),
            row("builtin:remember", ToolPolicy::Disabled, ToolApproval::Ask),
            row("builtin:take_note", ToolPolicy::Always, ToolApproval::Ask),
        ];
        let options = ToolsetOptions::new(
            "sess-b",
            family(vec![
                FamilyTool::plain(fake("create_task")),
                FamilyTool::plain(fake("remember")),
                FamilyTool::plain(fake("take_note")),
            ]),
        );
        let built = build(&registry, options, &approvals);
        assert!(built.toolset.tools.get("remember").is_none());
        assert!(built.toolset.tools.get("create_task").is_some());

        let active = || (built.toolset.active_tools)(0).unwrap();
        assert!(!active().contains(&"create_task".to_string()));
        built
            .mounted
            .mount("sess-b", &["builtin:create_task".to_string()]);
        assert!(active().contains(&"create_task".to_string()));
    }

    #[tokio::test]
    async fn using_a_mounted_tool_keeps_it_mounted_and_an_unused_one_still_expires() {
        let approvals = ToolApprovals::default();
        let registry = vec![
            row("builtin:create_task", ToolPolicy::Search, ToolApproval::Ask),
            row("builtin:remember", ToolPolicy::Search, ToolApproval::Ask),
        ];
        let options = ToolsetOptions::new(
            "sess-use",
            family(vec![
                FamilyTool::plain(fake("create_task")),
                FamilyTool::plain(fake("remember")),
            ]),
        );
        let built = build(&registry, options, &approvals);
        let mounted_at = Instant::now() - MOUNT_TTL + Duration::from_secs(60);
        built.mounted.mount_at(
            "sess-use",
            &["builtin:create_task".into(), "builtin:remember".into()],
            mounted_at,
        );

        run(&built.toolset.tools, "create_task", json!({}), "c1").await;

        let later = Instant::now() + Duration::from_secs(120);
        assert_eq!(
            built.mounted.active_at("sess-use", later),
            ["builtin:create_task"]
        );
    }

    #[tokio::test]
    async fn offers_a_mounted_mcp_tool_under_a_key_the_provider_accepts() {
        let approvals = ToolApprovals::default();
        let (hooks, _) = answering(&approvals, true);
        let id = format!("mcp:{SERVER_ID}:github__update_pull_request");
        let registry = vec![row(&id, ToolPolicy::Search, ToolApproval::Ask)];
        let mut options = ToolsetOptions::new("sess-mcp", Vec::new());
        options.approval = Some(hooks);
        options.live_tools = Some(vec![McpLiveTool {
            registry_id: id.clone(),
            content_hash: String::new(),
            tool: fake("github__update_pull_request"),
        }]);
        let built = build(&registry, options, &approvals);

        let result = mount(
            &built.mounted,
            "sess-mcp",
            &registry,
            &ToolCategories::default(),
            vec![id.clone()],
        );
        let key = model_tool_key(&id);
        assert_eq!(result["mounted"], json!([{ "id": id, "callAs": key }]));
        let active = (built.toolset.active_tools)(0).unwrap();
        assert!(active.contains(&key));
        assert!(active.iter().all(|k| {
            (1..=64).contains(&k.len())
                && k.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        }));
        assert_eq!(built.toolset.registry_id_by_key.get(&key), Some(&id));
        assert_eq!(built.toolset.tools.get(&key).unwrap().spec().name, key);
    }

    #[test]
    fn mount_skips_unknown_and_disabled_ids() {
        let registry = vec![row("builtin:off", ToolPolicy::Disabled, ToolApproval::Ask)];
        let mounted = MountedTools::default();
        let result = mount(
            &mounted,
            "s",
            &registry,
            &ToolCategories::default(),
            vec!["builtin:off".into(), "builtin:nope".into()],
        );
        assert_eq!(
            result["skipped"],
            json!([
                { "id": "builtin:off", "reason": "tool is disabled" },
                { "id": "builtin:nope", "reason": "unknown tool: use an id or callAs name from search_tools" },
            ])
        );
        assert_eq!(result["note"], json!("No tools were mounted."));
        assert!(mounted.active("s").is_empty());
    }

    #[test]
    fn drops_both_tools_that_share_a_model_facing_name() {
        let approvals = ToolApprovals::default();
        let (hooks, _) = answering(&approvals, true);
        let id = format!("mcp:{SERVER_ID}:dup");
        let mut options = ToolsetOptions::new("s", Vec::new());
        options.approval = Some(hooks);
        options.live_tools = Some(vec![
            McpLiveTool {
                registry_id: id.clone(),
                content_hash: String::new(),
                tool: fake("dup"),
            },
            McpLiveTool {
                registry_id: id.clone(),
                content_hash: String::new(),
                tool: fake("dup"),
            },
        ]);
        let built = build(&[], options, &approvals);
        assert!(built.toolset.tools.get(&model_tool_key(&id)).is_none());
        assert!(built.toolset.registry_id_by_key.is_empty());
    }

    #[tokio::test]
    async fn offers_mcp_tools_in_the_same_order_however_the_servers_are_listed() {
        let approvals = ToolApprovals::default();
        let mut offered = Vec::new();
        for ids in [["a", "b", "c"], ["c", "a", "b"]] {
            let (hooks, _) = answering(&approvals, true);
            let mut options = ToolsetOptions::new("s", Vec::new());
            options.approval = Some(hooks);
            options.live_tools = Some(
                ids.iter()
                    .map(|id| McpLiveTool {
                        registry_id: format!("mcp:{SERVER_ID}:{id}"),
                        content_hash: String::new(),
                        tool: fake(id),
                    })
                    .collect(),
            );
            let model = ScriptedModel::replies(vec![says("ok")]);
            let mut turn = GenerateOptions::new(model.clone());
            turn.tools = build(&[], options, &approvals).toolset.tools;
            generate_text(turn).await.unwrap();
            let request = model.requests.lock().unwrap()[0].clone();
            offered.push(request.tools);
        }
        assert_eq!(offered[0].len(), 6);
        assert_eq!(offered[0], offered[1]);
    }

    #[test]
    fn keeps_extra_tools_active_on_every_step() {
        let approvals = ToolApprovals::default();
        let mut options = ToolsetOptions::new("s", Vec::new());
        options.extra_tools = vec![fake("finish_pass")];
        let built = build(&[], options, &approvals);
        let active = (built.toolset.active_tools)(3).unwrap();
        assert!(active.contains(&"finish_pass".to_string()));
    }

    #[test]
    fn the_meta_tools_match_the_sidecars_schemas() {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../tests/fixtures/tool_schemas/meta.json"
        ))
        .unwrap();
        for (name, description, schema) in [
            (
                "search_tools",
                SEARCH_TOOLS_DESCRIPTION,
                input_schema::<SearchToolsInput>(),
            ),
            (
                "mount_tools",
                MOUNT_TOOLS_DESCRIPTION,
                input_schema::<MountToolsInput>(),
            ),
            (
                "unmount_tools",
                UNMOUNT_TOOLS_DESCRIPTION,
                input_schema::<UnmountToolsInput>(),
            ),
        ] {
            assert_eq!(fixture[name]["description"], json!(description), "{name}");
            assert_eq!(fixture[name]["inputSchema"], schema, "{name}");
        }
    }
}

/// A turn the user didn't proof-read puts the irreversible built-ins behind
/// the same prompt MCP tools use.
mod confirmed_builtins {
    use super::*;

    fn registry() -> Vec<RegistryTool> {
        ["delete_task", "create_task"]
            .iter()
            .map(|n| {
                row(
                    &format!("builtin:{n}"),
                    ToolPolicy::Always,
                    ToolApproval::Ask,
                )
            })
            .collect()
    }

    fn with(confirm: Confirm) -> Vec<ToolFamily> {
        family(vec![
            FamilyTool {
                tool: fake("delete_task"),
                confirm,
                scheduled_task_ok: false,
            },
            FamilyTool::plain(fake("create_task")),
        ])
    }

    fn reason() -> Value {
        json!({ "callReason": "The user asked" })
    }

    #[tokio::test]
    async fn runs_a_destructive_tool_once_the_user_approves() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let mut options = ToolsetOptions::new("s", with(Confirm::Destructive));
        options.unproofread = true;
        options.approval = Some(hooks);
        let built = build(&registry(), options, &approvals);
        let result = run(&built.toolset.tools, "delete_task", reason(), "call-1").await;
        assert_eq!(asked_of(&asked), ["delete_task"]);
        assert_eq!(result, json!({ "ran": "delete_task" }));
    }

    #[tokio::test]
    async fn does_not_run_it_when_the_user_denies() {
        let approvals = ToolApprovals::default();
        let (hooks, _) = answering(&approvals, false);
        let mut options = ToolsetOptions::new("s", with(Confirm::Destructive));
        options.unproofread = true;
        options.approval = Some(hooks);
        let built = build(&registry(), options, &approvals);
        let result = run(&built.toolset.tools, "delete_task", reason(), "call-1").await;
        assert_eq!(
            result,
            json!({ "denied": true, "message": "The user denied this tool call." })
        );
    }

    #[tokio::test]
    async fn leaves_tools_outside_the_set_unwrapped() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let mut options = ToolsetOptions::new("s", with(Confirm::Destructive));
        options.unproofread = true;
        options.approval = Some(hooks);
        let built = build(&registry(), options, &approvals);
        run(&built.toolset.tools, "create_task", json!({}), "call-1").await;
        assert!(asked_of(&asked).is_empty());
    }

    #[tokio::test]
    async fn runs_destructive_tools_unprompted_on_a_turn_that_wasnt_spoken() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let mut options = ToolsetOptions::new("s", with(Confirm::Destructive));
        options.approval = Some(hooks);
        let built = build(&registry(), options, &approvals);
        run(&built.toolset.tools, "delete_task", reason(), "call-1").await;
        assert!(asked_of(&asked).is_empty());
    }

    #[tokio::test]
    async fn asks_for_a_conditionally_confirmed_tool_only_once_its_condition_holds() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let reads = Arc::new(UntrustedReads::default());
        let mut options = ToolsetOptions::new("s", with(Confirm::Destructive));
        options.approval = Some(hooks);
        options.reads = reads.clone();
        let built = build(&registry(), options, &approvals);
        run(&built.toolset.tools, "delete_task", reason(), "call-before").await;
        assert!(asked_of(&asked).is_empty());
        reads.has_read_web_page.store(true, Ordering::Relaxed);
        run(&built.toolset.tools, "delete_task", reason(), "call-after").await;
        assert_eq!(asked_of(&asked), ["delete_task"]);
    }

    #[tokio::test]
    async fn asks_before_a_destructive_tool_once_the_turn_has_read_a_session_reply_or_an_untrusted_artifact()
     {
        type Flag = fn(&UntrustedReads) -> &AtomicBool;
        let flags: [(&str, Flag); 2] = [
            ("a session reply", |r| &r.has_read_session_reply),
            ("an untrusted artifact", |r| &r.has_read_untrusted_artifact),
        ];
        for (label, flag) in flags {
            let approvals = ToolApprovals::default();
            let (hooks, asked) = answering(&approvals, true);
            let reads = Arc::new(UntrustedReads::default());
            let mut options = ToolsetOptions::new("s", with(Confirm::Destructive));
            options.approval = Some(hooks);
            options.reads = reads.clone();
            let built = build(&registry(), options, &approvals);
            run(&built.toolset.tools, "delete_task", reason(), "call-before").await;
            assert!(asked_of(&asked).is_empty(), "{label}");
            flag(&reads).store(true, Ordering::Relaxed);
            run(&built.toolset.tools, "delete_task", reason(), "call-after").await;
            assert_eq!(asked_of(&asked), ["delete_task"], "{label}");
        }
    }

    #[tokio::test]
    async fn keeps_a_conditionally_confirmed_tool_where_nobody_can_ask_refusing_when_it_would() {
        let approvals = ToolApprovals::default();
        let options = ToolsetOptions::new(
            "s",
            with(Confirm::When(Arc::new(|_: &ConfirmInput<'_>| true))),
        );
        let built = build(&registry(), options, &approvals);
        let result = run(&built.toolset.tools, "delete_task", reason(), "call-1").await;
        assert_eq!(result["needsApproval"], json!(true));
    }

    #[test]
    fn drops_a_tool_needing_confirmation_when_there_is_no_way_to_ask() {
        let approvals = ToolApprovals::default();
        let mut options = ToolsetOptions::new("s", with(Confirm::Destructive));
        options.unproofread = true;
        let built = build(&registry(), options, &approvals);
        // Silently running it would be the one unacceptable outcome.
        assert!(built.toolset.tools.get("delete_task").is_none());
        assert!(built.toolset.tools.get("create_task").is_some());
    }

    #[tokio::test]
    async fn an_always_confirmed_tool_asks_on_a_typed_turn() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let mut options = ToolsetOptions::new("s", with(Confirm::Always));
        options.approval = Some(hooks);
        let built = build(&registry(), options, &approvals);
        run(&built.toolset.tools, "delete_task", reason(), "call-1").await;
        assert_eq!(asked_of(&asked), ["delete_task"]);
    }

    #[tokio::test]
    async fn a_destructive_or_tool_asks_on_its_condition_on_a_typed_turn() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let condition: Arc<dyn Fn(&ConfirmInput<'_>) -> bool + Send + Sync> =
            Arc::new(|input| input.args["regenerate"] == json!(true));
        let mut options = ToolsetOptions::new("s", with(Confirm::DestructiveOr(condition)));
        options.approval = Some(hooks);
        let built = build(&registry(), options, &approvals);
        run(&built.toolset.tools, "delete_task", reason(), "call-1").await;
        assert!(asked_of(&asked).is_empty());
        let regenerate = json!({ "regenerate": true, "callReason": "asked" });
        run(&built.toolset.tools, "delete_task", regenerate, "call-2").await;
        assert_eq!(asked_of(&asked), ["delete_task"]);
    }

    #[tokio::test]
    async fn an_override_replaces_what_each_tools_confirm_says() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let mut options = ToolsetOptions::new("s", with(Confirm::Always));
        options.approval = Some(hooks);
        options.confirm_override = Some(BTreeSet::from(["create_task".to_string()]));
        let built = build(&registry(), options, &approvals);
        run(&built.toolset.tools, "delete_task", json!({}), "call-1").await;
        run(&built.toolset.tools, "create_task", reason(), "call-2").await;
        assert_eq!(asked_of(&asked), ["create_task"]);
    }
}

/// Standing consent for one MCP tool.
mod auto_approved_mcp_tools {
    use super::*;

    fn registry(auto: bool) -> Vec<RegistryTool> {
        vec![
            row(&ask_id(), ToolPolicy::Always, ToolApproval::Ask),
            row(
                &auto_id(),
                ToolPolicy::Always,
                if auto {
                    ToolApproval::Auto
                } else {
                    ToolApproval::Ask
                },
            ),
        ]
    }

    fn live() -> Vec<McpLiveTool> {
        vec![
            McpLiveTool {
                registry_id: ask_id(),
                content_hash: String::new(),
                tool: fake("write_page"),
            },
            McpLiveTool {
                registry_id: auto_id(),
                content_hash: String::new(),
                tool: fake("search_pages"),
            },
        ]
    }

    fn options(hooks: Option<ApprovalHooks>, consent: StandingConsent) -> ToolsetOptions {
        let mut options = ToolsetOptions::new("s", Vec::new());
        options.approval = hooks;
        options.standing_consent = consent;
        options.live_tools = Some(live());
        options
    }

    fn reason() -> Value {
        json!({ "callReason": "The user asked" })
    }

    #[tokio::test]
    async fn asks_before_every_call_by_default() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let built = build(
            &registry(false),
            options(Some(hooks), StandingConsent::Honour),
            &approvals,
        );
        run(
            &built.toolset.tools,
            &model_tool_key(&ask_id()),
            reason(),
            "c",
        )
        .await;
        assert_eq!(asked_of(&asked), [ask_id()]);
    }

    #[tokio::test]
    async fn runs_a_tool_the_user_marked_auto_without_prompting() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let built = build(
            &registry(true),
            options(Some(hooks), StandingConsent::Honour),
            &approvals,
        );
        let result = run(
            &built.toolset.tools,
            &model_tool_key(&auto_id()),
            json!({}),
            "c",
        )
        .await;
        assert_eq!(result, json!({ "ran": "search_pages" }));
        assert!(asked_of(&asked).is_empty());
    }

    #[tokio::test]
    async fn leaves_the_other_tools_on_the_same_server_asking() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, false);
        let built = build(
            &registry(true),
            options(Some(hooks), StandingConsent::Honour),
            &approvals,
        );
        run(
            &built.toolset.tools,
            &model_tool_key(&ask_id()),
            reason(),
            "c",
        )
        .await;
        assert_eq!(asked_of(&asked), [ask_id()]);
    }

    #[tokio::test]
    async fn asks_anyway_on_a_turn_the_user_didnt_proof_read() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, false);
        let built = build(
            &registry(true),
            options(Some(hooks), StandingConsent::Ignore),
            &approvals,
        );
        run(
            &built.toolset.tools,
            &model_tool_key(&auto_id()),
            reason(),
            "c",
        )
        .await;
        assert_eq!(asked_of(&asked), [auto_id()]);
    }

    #[tokio::test]
    async fn asks_again_once_the_turn_has_read_a_web_page() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let reads = Arc::new(UntrustedReads::default());
        let mut opts = options(Some(hooks), StandingConsent::UntilUntrustedRead);
        opts.reads = reads.clone();
        let built = build(&registry(true), opts, &approvals);
        let key = model_tool_key(&auto_id());
        run(&built.toolset.tools, &key, reason(), "call-before").await;
        assert!(asked_of(&asked).is_empty());
        reads.has_read_web_page.store(true, Ordering::Relaxed);
        run(&built.toolset.tools, &key, reason(), "call-after").await;
        assert_eq!(asked_of(&asked), [auto_id()]);
    }

    /// `search_pages` as the registry has it, never allowed by itself.
    fn rated(suggested: ToolRisk, confirmed: Option<ToolRisk>) -> Vec<RegistryTool> {
        let mut tool = row(&auto_id(), ToolPolicy::Always, ToolApproval::Ask);
        tool.suggested_risk = Some(suggested);
        tool.confirmed_risk = confirmed;
        vec![tool]
    }

    /// Whether `search_pages` asks when its server is trusted or not.
    async fn asks(trusted: &[&str], registry: &[RegistryTool], opts: ToolsetOptions) -> bool {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let mut opts = opts;
        opts.approval = Some(hooks);
        let built = build_trusting(trusted, registry, opts, &approvals);
        let key = model_tool_key(&auto_id());
        run(&built.toolset.tools, &key, reason(), "c").await;
        !asked_of(&asked).is_empty()
    }

    #[tokio::test]
    async fn a_rating_runs_only_a_tool_the_user_confirmed_as_read_on_a_trusted_server() {
        use ToolRisk::{High, Read, Write};
        let honour = || options(None, StandingConsent::Honour);
        assert!(!asks(&[SERVER_ID], &rated(Read, Some(Read)), honour()).await);
        assert!(!asks(&[SERVER_ID], &rated(High, Some(Read)), honour()).await);

        // High risk asks until the user allows the tool in chat.
        let mut allowed = rated(High, None);
        assert!(asks(&[SERVER_ID], &allowed, honour()).await);
        allowed[0].approval = ToolApproval::Auto;
        assert!(!asks(&[], &allowed, honour()).await);

        assert!(asks(&[], &rated(Read, Some(Read)), honour()).await);
        assert!(asks(&["another"], &rated(Read, Some(Read)), honour()).await);
        assert!(asks(&[SERVER_ID], &rated(Read, None), honour()).await);
        assert!(asks(&[SERVER_ID], &rated(Read, Some(Write)), honour()).await);
        assert!(asks(&[SERVER_ID], &rated(Read, Some(High)), honour()).await);
    }

    #[tokio::test]
    async fn a_rating_never_waives_the_asking_on_a_spoken_turn_or_after_a_web_page() {
        let read = rated(ToolRisk::Read, Some(ToolRisk::Read));
        let spoken = options(None, StandingConsent::Ignore);
        assert!(asks(&[SERVER_ID], &read, spoken).await);

        let fresh = options(None, StandingConsent::UntilUntrustedRead);
        assert!(!asks(&[SERVER_ID], &read, fresh).await);
        let after_page = options(None, StandingConsent::UntilUntrustedRead);
        after_page
            .reads
            .has_read_web_page
            .store(true, Ordering::Relaxed);
        assert!(asks(&[SERVER_ID], &read, after_page).await);
    }

    /// The connection can offer a definition the registry no longer has, when
    /// another instance synced the server since.
    #[tokio::test]
    async fn consent_and_a_rating_count_only_for_the_definition_the_connection_offers() {
        let honour = || options(None, StandingConsent::Honour);
        let mut read = rated(ToolRisk::Read, Some(ToolRisk::Read));
        read[0].content_hash = "changed".into();
        assert!(asks(&[SERVER_ID], &read, honour()).await);
        let mut allowed = registry(true);
        for tool in &mut allowed {
            tool.content_hash = "changed".into();
        }
        assert!(asks(&[], &allowed, honour()).await);
    }

    #[tokio::test]
    async fn a_prompt_carries_the_hash_of_the_definition_it_is_for() {
        let approvals = ToolApprovals::default();
        let seen: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let (record, answer) = (seen.clone(), approvals.clone());
        let hooks = ApprovalHooks {
            on_request: Arc::new(move |request| {
                record.lock().unwrap().push(request.content_hash);
                answer.resolve(&request.approval_id, false);
                Box::pin(async { ApprovalRequested::default() })
            }),
            denied_message: None,
        };
        let mut opts = options(Some(hooks), StandingConsent::Honour);
        for (tool, hash) in opts.live_tools.iter_mut().flatten().zip(["h1", "h2"]) {
            tool.content_hash = hash.into();
        }
        let built = build(&registry(false), opts, &approvals);
        for (id, call) in [(ask_id(), "a"), (auto_id(), "b")] {
            run(&built.toolset.tools, &model_tool_key(&id), reason(), call).await;
        }
        assert_eq!(
            *seen.lock().unwrap(),
            [Some("h1".into()), Some("h2".into())]
        );
    }

    #[test]
    fn does_not_reach_a_surface_that_could_never_have_asked() {
        let approvals = ToolApprovals::default();
        let built = build(
            &registry(true),
            options(None, StandingConsent::Honour),
            &approvals,
        );
        assert!(
            built
                .toolset
                .tools
                .get(&model_tool_key(&auto_id()))
                .is_none()
        );
        assert!(
            built
                .toolset
                .tools
                .get(&model_tool_key(&ask_id()))
                .is_none()
        );
    }
}

mod auto_modes_decision_model {
    use super::*;

    /// Each reviewed call's registry id and reason.
    type Reviewed = Arc<Mutex<Vec<(String, Option<String>)>>>;
    /// Each prompt's arguments and reason.
    type Prompted = (Value, Option<String>);
    /// Each prompt's tool and verdict.
    type Shown = Arc<Mutex<Vec<(String, Option<ToolReviewOutcome>)>>>;

    fn verdict(approve: bool) -> ToolReviewOutcome {
        ToolReviewOutcome {
            decision: if approve {
                ReviewDecision::Approve
            } else {
                ReviewDecision::Ask
            },
            reason: "because".into(),
        }
    }

    fn reviewer_saying(approve: bool, reviewed: Reviewed) -> ToolCallReviewer {
        ToolCallReviewer {
            review: Arc::new(move |call, _| {
                reviewed.lock().unwrap().push((call.id, call.reason));
                Box::pin(async move { verdict(approve) })
            }),
            may_approve: Arc::new(|| true),
        }
    }

    /// Hooks that deny every call and record the verdict shown with it.
    fn showing(approvals: &ToolApprovals) -> (ApprovalHooks, Shown) {
        let shown = Shown::default();
        let (record, answer) = (shown.clone(), approvals.clone());
        let hooks = ApprovalHooks {
            on_request: Arc::new(move |request| {
                let entry = (request.id, request.decision_review);
                record.lock().unwrap().push(entry);
                answer.resolve(&request.approval_id, false);
                Box::pin(async { ApprovalRequested::default() })
            }),
            denied_message: None,
        };
        (hooks, shown)
    }

    fn options(hooks: ApprovalHooks, reviewer: ToolCallReviewer) -> ToolsetOptions {
        let mut options = ToolsetOptions::new("s", Vec::new());
        options.approval = Some(hooks);
        options.reviewer = Some(reviewer);
        options.live_tools = Some(vec![McpLiveTool {
            registry_id: ask_id(),
            content_hash: String::new(),
            tool: fake("write_page"),
        }]);
        options
    }

    fn reason() -> Value {
        json!({ "callReason": "The user asked" })
    }

    #[tokio::test]
    async fn runs_a_call_it_approves_without_prompting() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let reviewed = Arc::default();
        let built = build(
            &[],
            options(hooks, reviewer_saying(true, Arc::clone(&reviewed))),
            &approvals,
        );
        let result = run(
            &built.toolset.tools,
            &model_tool_key(&ask_id()),
            reason(),
            "c",
        )
        .await;
        assert_eq!(result, json!({ "ran": "write_page" }));
        assert_eq!(reviewed.lock().unwrap().len(), 1);
        assert!(asked_of(&asked).is_empty());
    }

    #[tokio::test]
    async fn asks_the_user_when_it_does_not_approve() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, false);
        let built = build(
            &[],
            options(hooks, reviewer_saying(false, Arc::default())),
            &approvals,
        );
        let result = run(
            &built.toolset.tools,
            &model_tool_key(&ask_id()),
            reason(),
            "c",
        )
        .await;
        assert_eq!(result["denied"], json!(true));
        assert_eq!(asked_of(&asked), [ask_id()]);
    }

    #[tokio::test]
    async fn its_approval_is_only_shown_where_the_users_answer_is_needed() {
        let read_untrusted = Arc::new(UntrustedReads::new(true));
        for change in [
            // On trial.
            (|options: &mut ToolsetOptions, _: &Arc<UntrustedReads>| {
                options.reviewer.as_mut().unwrap().may_approve = Arc::new(|| false);
            }) as fn(&mut ToolsetOptions, &Arc<UntrustedReads>),
            // On a turn the user didn't proof-read.
            |options, _| options.standing_consent = StandingConsent::Ignore,
            // Once the turn has read a web page.
            |options, reads| options.reads = reads.clone(),
        ] {
            let approvals = ToolApprovals::default();
            let (hooks, shown) = showing(&approvals);
            let mut opts = options(hooks, reviewer_saying(true, Arc::default()));
            change(&mut opts, &read_untrusted);
            let built = build(&[], opts, &approvals);
            let result = run(
                &built.toolset.tools,
                &model_tool_key(&ask_id()),
                reason(),
                "c",
            )
            .await;
            assert_eq!(result["denied"], json!(true));
            assert_eq!(*shown.lock().unwrap(), [(ask_id(), Some(verdict(true)))]);
        }
    }

    #[tokio::test]
    async fn its_approval_doesnt_count_once_something_untrusted_was_read_during_the_review() {
        let approvals = ToolApprovals::default();
        let (hooks, shown) = showing(&approvals);
        let reads = Arc::new(UntrustedReads::new(false));
        let read = reads.clone();
        let reviewer = ToolCallReviewer {
            review: Arc::new(move |_, _| {
                read.has_read_web_page.store(true, Ordering::Relaxed);
                Box::pin(async { verdict(true) })
            }),
            may_approve: Arc::new(|| true),
        };
        let mut opts = options(hooks, reviewer);
        opts.reads = reads;
        let built = build(&[], opts, &approvals);
        let key = model_tool_key(&ask_id());
        let result = run(&built.toolset.tools, &key, reason(), "c").await;
        assert_eq!(result["denied"], json!(true));
        assert_eq!(*shown.lock().unwrap(), [(ask_id(), Some(verdict(true)))]);
    }

    #[tokio::test]
    async fn never_approves_a_builtin_that_has_to_be_confirmed() {
        for confirm in [Confirm::Always, Confirm::When(Arc::new(|_| true))] {
            let approvals = ToolApprovals::default();
            let (hooks, shown) = showing(&approvals);
            let mut opts = options(hooks, reviewer_saying(true, Arc::default()));
            opts.live_tools = Some(Vec::new());
            opts.families = family(vec![FamilyTool {
                tool: fake("register_repo"),
                confirm,
                scheduled_task_ok: false,
            }]);
            let built = build(&[], opts, &approvals);
            let result = run(&built.toolset.tools, "register_repo", reason(), "c").await;
            assert_eq!(result["denied"], json!(true));
            assert_eq!(
                *shown.lock().unwrap(),
                [("register_repo".to_string(), Some(verdict(true)))]
            );
        }
    }

    #[tokio::test]
    async fn neither_runs_the_call_nor_asks_when_the_turn_is_stopped_during_the_review() {
        let approvals = ToolApprovals::default();
        let (hooks, asked) = answering(&approvals, true);
        let reviewer = ToolCallReviewer {
            review: Arc::new(|_, cancel| {
                cancel.cancel();
                Box::pin(async { verdict(true) })
            }),
            may_approve: Arc::new(|| true),
        };
        let built = build(&[], options(hooks, reviewer), &approvals);
        let result = run(
            &built.toolset.tools,
            &model_tool_key(&ask_id()),
            reason(),
            "c",
        )
        .await;
        assert_eq!(result["denied"], json!(true));
        assert!(asked_of(&asked).is_empty());
    }

    #[tokio::test]
    async fn the_reason_reaches_the_reviewer_and_the_prompt_and_never_the_tool() {
        let approvals = ToolApprovals::default();
        let ran: Arc<Mutex<Option<Value>>> = Arc::default();
        let record = ran.clone();
        let inner = tool(
            "write_page",
            "write_page",
            json!({
                "type": "object",
                "properties": { "title": { "type": "string" } },
                "required": ["title"],
            }),
            move |args, _| {
                *record.lock().unwrap() = Some(args);
                async { Ok(json!({ "ok": true })) }.boxed()
            },
        );
        let requests: Arc<Mutex<Vec<Prompted>>> = Arc::default();
        let seen = requests.clone();
        let answer = approvals.clone();
        let hooks = ApprovalHooks {
            on_request: Arc::new(move |request| {
                seen.lock()
                    .unwrap()
                    .push((request.args.clone(), request.reason.clone()));
                answer.resolve(&request.approval_id, true);
                Box::pin(async { ApprovalRequested::default() })
            }),
            denied_message: None,
        };
        let reviewed: Reviewed = Arc::default();
        let mut opts = options(hooks, reviewer_saying(false, reviewed.clone()));
        opts.live_tools = Some(vec![McpLiveTool {
            registry_id: ask_id(),
            content_hash: String::new(),
            tool: inner,
        }]);
        let built = build(&[], opts, &approvals);
        let why = "The user asked for their notes in Notion";
        run(
            &built.toolset.tools,
            &model_tool_key(&ask_id()),
            json!({ "title": "notes", "callReason": why }),
            "reason-1",
        )
        .await;
        assert_eq!(
            *reviewed.lock().unwrap(),
            vec![(ask_id(), Some(why.to_string()))]
        );
        assert_eq!(
            *requests.lock().unwrap(),
            vec![(json!({ "title": "notes" }), Some(why.to_string()))]
        );
        assert_eq!(*ran.lock().unwrap(), Some(json!({ "title": "notes" })));
    }
}

/// `search_tools` categories and what `mount_tools` adds around a mount. The
/// ranked search itself runs in Postgres (`tests/app/agent_tools.rs`).
mod categories {
    use super::*;

    fn browser_and_web() -> (Vec<RegistryTool>, ToolCategories) {
        let registry = vec![
            row(
                "builtin:list_browser_tabs",
                ToolPolicy::Search,
                ToolApproval::Ask,
            ),
            row(
                "builtin:read_browser_page",
                ToolPolicy::Search,
                ToolApproval::Ask,
            ),
            row(
                "builtin:navigate_browser_tab",
                ToolPolicy::Disabled,
                ToolApproval::Ask,
            ),
            row(
                "builtin:read_web_page",
                ToolPolicy::Search,
                ToolApproval::Ask,
            ),
            row("builtin:create_task", ToolPolicy::Always, ToolApproval::Ask),
            row(&auto_id(), ToolPolicy::Search, ToolApproval::Ask),
        ];
        let categories = ToolCategories::new(
            HashMap::from([
                ("builtin:list_browser_tabs".into(), "browser".into()),
                ("builtin:read_browser_page".into(), "browser".into()),
                ("builtin:navigate_browser_tab".into(), "browser".into()),
                ("builtin:read_web_page".into(), "web".into()),
                ("builtin:create_task".into(), "tasks".into()),
            ]),
            HashMap::from([(SERVER_ID.into(), "Notion".into())]),
        );
        (registry, categories)
    }

    #[test]
    fn lists_only_categories_with_a_searchable_tool() {
        let (registry, categories) = browser_and_web();
        assert_eq!(
            category_names(&registry, &categories),
            ["browser", "mcp:Notion", "web"]
        );
    }

    #[test]
    fn lists_a_categorys_searchable_tools_by_name() {
        let (registry, categories) = browser_and_web();
        let ids = ids_in_category(&registry, &categories, "Browser");
        let listed = list_category(&registry, &categories, &ids, 25);
        let got: Vec<(&str, &str)> = listed
            .iter()
            .map(|t| (t["id"].as_str().unwrap(), t["category"].as_str().unwrap()))
            .collect();
        assert_eq!(
            got,
            [
                ("builtin:list_browser_tabs", "browser"),
                ("builtin:read_browser_page", "browser"),
            ]
        );
    }

    #[test]
    fn caps_a_category_listing_at_the_limit() {
        let (registry, categories) = browser_and_web();
        let ids = ids_in_category(&registry, &categories, "browser");
        assert_eq!(list_category(&registry, &categories, &ids, 1).len(), 1);
    }

    #[test]
    fn puts_an_mcp_tool_under_its_servers_name() {
        let (registry, categories) = browser_and_web();
        assert_eq!(
            ids_in_category(&registry, &categories, "mcp:notion"),
            [auto_id()]
        );
    }

    #[test]
    fn mounts_a_tool_named_by_its_bare_name_or_call_as_key() {
        let (registry, categories) = browser_and_web();
        let mounted = MountedTools::default();
        let result = mount(
            &mounted,
            "s",
            &registry,
            &categories,
            vec!["list_browser_tabs".into(), model_tool_key(&auto_id())],
        );
        assert_eq!(
            result["mounted"],
            json!([
                { "id": "builtin:list_browser_tabs", "callAs": "list_browser_tabs" },
                { "id": auto_id(), "callAs": model_tool_key(&auto_id()) },
            ])
        );
        assert_eq!(result["skipped"], json!([]));
    }

    #[test]
    fn skips_a_bare_name_no_tool_has() {
        let (registry, categories) = browser_and_web();
        let mounted = MountedTools::default();
        let result = mount(
            &mounted,
            "s",
            &registry,
            &categories,
            vec!["list_browser_windows".into()],
        );
        assert_eq!(
            result["skipped"],
            json!([{
                "id": "list_browser_windows",
                "reason": "unknown tool: use an id or callAs name from search_tools",
            }])
        );
    }

    #[test]
    fn leaves_tools_mounted_earlier_out_of_the_related_ones() {
        let (registry, categories) = browser_and_web();
        let mounted = MountedTools::default();
        mounted.mount("s", &["builtin:read_browser_page".to_string()]);
        let result = mount(
            &mounted,
            "s",
            &registry,
            &categories,
            vec!["builtin:list_browser_tabs".into()],
        );
        assert!(result.get("relatedUnmounted").is_none());
    }

    #[test]
    fn mounts_a_tool_named_twice_once() {
        let (registry, categories) = browser_and_web();
        let mounted = MountedTools::default();
        let result = mount(
            &mounted,
            "s",
            &registry,
            &categories,
            vec!["builtin:read_web_page".into(), "read_web_page".into()],
        );
        assert_eq!(
            result["mounted"],
            json!([{ "id": "builtin:read_web_page", "callAs": "read_web_page" }])
        );
    }

    #[test]
    fn lists_the_unmounted_tools_that_share_a_category() {
        let (registry, categories) = browser_and_web();
        let mounted = MountedTools::default();
        let result = mount(
            &mounted,
            "s",
            &registry,
            &categories,
            vec!["builtin:list_browser_tabs".into()],
        );
        // The disabled navigate tool and other categories' tools are left out.
        assert_eq!(
            result["relatedUnmounted"],
            json!([{ "id": "builtin:read_browser_page", "category": "browser" }])
        );
        assert!(
            result["note"]
                .as_str()
                .unwrap()
                .contains("relatedUnmounted")
        );
        assert_eq!(result["warning"], json!(SEARCH_WARNING));

        let again = mount(
            &mounted,
            "s",
            &registry,
            &categories,
            vec!["builtin:read_browser_page".into()],
        );
        assert!(again.get("relatedUnmounted").is_none());
    }
}
