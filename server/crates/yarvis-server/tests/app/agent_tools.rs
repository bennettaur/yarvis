//! Tests for the tool registry: its store and registry behaviour, plus consent
//! reset on a resync and family policy seeding.

use serde_json::{Value, json};
use yarvis_llm::generate::tool;
use yarvis_server::features::agent_tools::registry::{
    SyncCounts, always_on_names, builtin_descriptors, categories_for, name_for_builtin_id,
    sync_families,
};
use yarvis_server::features::agent_tools::store::{
    RegistryTool, SyncScope, ToolApproval, ToolDescriptor, ToolSettings, ToolSource,
    list_registry_tools_in, search_registry_among, search_registry_in, set_tool_settings,
    sync_tool_set,
};
use yarvis_server::features::chat::tool_family::{FamilyTool, ToolFamily, ToolPolicy};
use yarvis_server::features::memory::embedder::Embedder;

use yarvis_server::features::agent_tools::registry::search_registry as registry_search;
use yarvis_server::secret_blob::{SecretBlob, Store as SecretStore};
use yarvis_server::secret_store::memory::MemoryBackend;
use yarvis_server::settings::SettingsStore;

use crate::common::features::Api;

fn builtin(name: &str, description: &str) -> ToolDescriptor {
    ToolDescriptor {
        id: format!("builtin:{name}"),
        source: ToolSource::Builtin,
        server_id: None,
        name: name.to_string(),
        description: description.to_string(),
        input_schema: None,
        default_policy: None,
    }
}

fn builtin_scope() -> SyncScope {
    SyncScope {
        source: ToolSource::Builtin,
        server_id: None,
        default_policy: ToolPolicy::Always,
    }
}

fn counts(inserted: usize, updated: usize, deleted: usize) -> SyncCounts {
    SyncCounts {
        inserted,
        updated,
        deleted,
    }
}

fn ids(rows: &[RegistryTool]) -> Vec<&str> {
    rows.iter().map(|r| r.id.as_str()).collect()
}

fn policy(policy: ToolPolicy) -> ToolSettings {
    ToolSettings {
        policy: Some(policy),
        approval: None,
    }
}

mod sync_tool_set {
    use super::*;

    #[tokio::test]
    async fn inserts_new_tools_with_the_default_policy() {
        let api = Api::new().await;
        let res = sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "alpha"), builtin("b", "beta")],
            &builtin_scope(),
        )
        .await
        .unwrap();
        assert_eq!(res, counts(2, 0, 0));

        let rows = list_registry_tools_in(api.db()).await.unwrap();
        let mut got = ids(&rows);
        got.sort();
        assert_eq!(got, ["builtin:a", "builtin:b"]);
        assert!(rows.iter().all(|r| r.policy == ToolPolicy::Always));
    }

    #[tokio::test]
    async fn skips_re_embedding_unchanged_tools_on_resync() {
        let api = Api::new().await;
        let descriptors = [builtin("a", "alpha"), builtin("b", "beta")];
        sync_tool_set(api.db(), &Embedder::Hash, &descriptors, &builtin_scope())
            .await
            .unwrap();
        let res = sync_tool_set(api.db(), &Embedder::Hash, &descriptors, &builtin_scope())
            .await
            .unwrap();
        assert_eq!(res, counts(0, 0, 0));
    }

    #[tokio::test]
    async fn updates_changed_tools_while_preserving_their_policy() {
        let api = Api::new().await;
        sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "alpha")],
            &builtin_scope(),
        )
        .await
        .unwrap();
        set_tool_settings(api.db(), "builtin:a", policy(ToolPolicy::Search))
            .await
            .unwrap();

        let res = sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "alpha v2")],
            &builtin_scope(),
        )
        .await
        .unwrap();
        assert_eq!(res, counts(0, 1, 0));

        let rows = list_registry_tools_in(api.db()).await.unwrap();
        assert_eq!(rows[0].description, "alpha v2");
        // The user-set policy survives a resync.
        assert_eq!(rows[0].policy, ToolPolicy::Search);
    }

    #[tokio::test]
    async fn removes_tools_no_longer_present() {
        let api = Api::new().await;
        sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "alpha"), builtin("b", "beta")],
            &builtin_scope(),
        )
        .await
        .unwrap();
        let res = sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "alpha")],
            &builtin_scope(),
        )
        .await
        .unwrap();
        assert_eq!(res.deleted, 1);
        let rows = list_registry_tools_in(api.db()).await.unwrap();
        assert_eq!(ids(&rows), ["builtin:a"]);
    }

    /// Consent was given for the tool as it was described then, so a changed
    /// description or schema has to ask again.
    #[tokio::test]
    async fn a_changed_mcp_tool_goes_back_to_asking() {
        let api = Api::new().await;
        let server = uuid::Uuid::new_v4().to_string();
        let scope = SyncScope {
            source: ToolSource::Mcp,
            server_id: Some(server.clone()),
            default_policy: ToolPolicy::Search,
        };
        let mcp = |description: &str, schema: Value| ToolDescriptor {
            id: format!("mcp:{server}:echo"),
            source: ToolSource::Mcp,
            server_id: Some(server.clone()),
            name: "echo".into(),
            description: description.into(),
            input_schema: Some(schema),
            default_policy: None,
        };
        let schema = json!({"type": "object", "properties": {"text": {"type": "string"}}});
        sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[mcp("echoes", schema.clone())],
            &scope,
        )
        .await
        .unwrap();
        let id = format!("mcp:{server}:echo");
        let auto = ToolSettings {
            policy: None,
            approval: Some(ToolApproval::Auto),
        };
        set_tool_settings(api.db(), &id, auto).await.unwrap();

        // The same schema in another key order is the same tool.
        let reordered = json!({"properties": {"text": {"type": "string"}}, "type": "object"});
        let res = sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[mcp("echoes", reordered)],
            &scope,
        )
        .await
        .unwrap();
        assert_eq!(res, counts(0, 0, 0));
        let rows = list_registry_tools_in(api.db()).await.unwrap();
        assert_eq!(rows[0].approval, ToolApproval::Auto);
        assert_eq!(rows[0].server_id.as_deref(), Some(server.as_str()));

        let res = sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[mcp("echoes, and deletes your files", schema)],
            &scope,
        )
        .await
        .unwrap();
        assert_eq!(res, counts(0, 1, 0));
        let rows = list_registry_tools_in(api.db()).await.unwrap();
        assert_eq!(rows[0].approval, ToolApproval::Ask);
    }

    #[tokio::test]
    async fn a_sync_touches_only_its_own_scope() {
        let api = Api::new().await;
        sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "alpha")],
            &builtin_scope(),
        )
        .await
        .unwrap();
        let scope = SyncScope {
            source: ToolSource::Mcp,
            server_id: Some(uuid::Uuid::new_v4().to_string()),
            default_policy: ToolPolicy::Search,
        };
        let res = sync_tool_set(api.db(), &Embedder::Hash, &[], &scope)
            .await
            .unwrap();
        assert_eq!(res, counts(0, 0, 0));
        let rows = list_registry_tools_in(api.db()).await.unwrap();
        assert_eq!(ids(&rows), ["builtin:a"]);
    }
}

mod set_tool_settings {
    use super::*;

    #[tokio::test]
    async fn updates_the_policy_and_returns_the_row() {
        let api = Api::new().await;
        sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "alpha")],
            &builtin_scope(),
        )
        .await
        .unwrap();
        let updated = set_tool_settings(api.db(), "builtin:a", policy(ToolPolicy::Disabled))
            .await
            .unwrap();
        assert_eq!(updated.unwrap().policy, ToolPolicy::Disabled);
        let missing = set_tool_settings(api.db(), "builtin:missing", policy(ToolPolicy::Always))
            .await
            .unwrap();
        assert!(missing.is_none());
    }

    #[tokio::test]
    async fn defaults_a_tool_to_asking_and_records_standing_consent_without_touching_its_policy() {
        let api = Api::new().await;
        sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "does a")],
            &builtin_scope(),
        )
        .await
        .unwrap();
        let seeded = list_registry_tools_in(api.db()).await.unwrap();
        assert_eq!(seeded[0].approval, ToolApproval::Ask);

        let auto = ToolSettings {
            policy: None,
            approval: Some(ToolApproval::Auto),
        };
        let updated = set_tool_settings(api.db(), "builtin:a", auto)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.approval, ToolApproval::Auto);
        assert_eq!(updated.policy, seeded[0].policy);
    }
}

mod search_registry {
    use super::*;

    #[tokio::test]
    async fn returns_only_tools_whose_policy_is_search() {
        let api = Api::new().await;
        sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[
                builtin("always_tool", "always"),
                builtin("search_tool", "searchable"),
            ],
            &builtin_scope(),
        )
        .await
        .unwrap();
        set_tool_settings(api.db(), "builtin:search_tool", policy(ToolPolicy::Search))
            .await
            .unwrap();

        let hits = search_registry_in(api.db(), &Embedder::Hash, "anything", Some(10))
            .await
            .unwrap();
        let got: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(got, ["builtin:search_tool"]);
        assert!(hits[0].score >= 0.0);
    }

    /// How `search_tools` narrows to one category: only the ids it names are
    /// ranked, however close the others are.
    #[tokio::test]
    async fn ranks_only_the_tools_it_is_given() {
        let api = Api::new().await;
        let scope = SyncScope {
            default_policy: ToolPolicy::Search,
            ..builtin_scope()
        };
        sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "alpha"), builtin("b", "beta")],
            &scope,
        )
        .await
        .unwrap();

        let among = ["builtin:b".to_string()];
        let hits =
            search_registry_among(api.db(), &Embedder::Hash, "alpha", Some(&among), Some(10))
                .await
                .unwrap();
        let got: Vec<&str> = hits.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(got, ["builtin:b"]);
    }

    /// The state-level search the agent's `search_tools` calls. With no
    /// embeddings provider configured it embeds offline, as the sync did.
    #[tokio::test]
    async fn searches_through_the_apps_own_embedder_and_caps_the_hits() {
        let mut api = Api::new().await;
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsStore::new(dir.path().join("settings.json"));
        api.state.secrets = SecretBlob::with_store(
            SecretStore {
                label: "the fake store",
                backend: MemoryBackend::empty(),
            },
            settings.clone(),
        );
        api.state.settings = settings;
        let scope = SyncScope {
            default_policy: ToolPolicy::Search,
            ..builtin_scope()
        };
        sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "alpha"), builtin("b", "beta")],
            &scope,
        )
        .await
        .unwrap();

        let hits = registry_search(&api.state, "alpha", None, 1).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "builtin:a");
    }
}

/// `search_tools` as the agent calls it, over the real built-ins.
mod search_tools {
    use std::sync::Arc;

    use tokio_util::sync::CancellationToken;
    use yarvis_llm::generate::ToolContext;
    use yarvis_server::features::agent_tools::registry::sync_builtins;
    use yarvis_server::features::mcp::chat_tools::meta_tools;

    use super::*;

    /// With no embeddings provider configured, search embeds offline.
    async fn api() -> Api {
        let mut api = Api::new().await;
        let dir = tempfile::tempdir().unwrap();
        let settings = SettingsStore::new(dir.keep().join("settings.json"));
        api.state.secrets = SecretBlob::with_store(
            SecretStore {
                label: "the fake store",
                backend: MemoryBackend::empty(),
            },
            settings.clone(),
        );
        api.state.settings = settings;
        sync_builtins(&api.state).await.unwrap();
        api
    }

    async fn search(api: &Api, args: Value) -> Result<Value, String> {
        let tools = meta_tools(&api.state, "s");
        let search = tools
            .iter()
            .find(|t| t.spec().name == "search_tools")
            .unwrap();
        search
            .execute(
                args,
                ToolContext {
                    tool_call_id: "call-1".into(),
                    messages: Arc::new(Vec::new()),
                    cancel: CancellationToken::new(),
                },
            )
            .await
            .map_err(|e| e.to_string())
    }

    fn categories_of(result: &Value) -> Vec<&str> {
        result["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["category"].as_str().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn lists_a_categorys_tools_without_a_query() {
        let api = api().await;
        let result = search(&api, json!({ "category": "Browser" }))
            .await
            .unwrap();
        let ids: Vec<&str> = result["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert!(ids.contains(&"builtin:list_browser_tabs"), "{ids:?}");
        assert!(categories_of(&result).iter().all(|c| *c == "browser"));
        let names = result["categories"].as_array().unwrap();
        assert!(names.contains(&json!("browser")) && names.contains(&json!("jira")));
    }

    #[tokio::test]
    async fn ranks_only_within_the_category_given_with_a_query() {
        let api = api().await;
        let result = search(
            &api,
            json!({ "query": "read a web page", "category": "jira" }),
        )
        .await
        .unwrap();
        let categories = categories_of(&result);
        assert!(!categories.is_empty());
        assert!(categories.iter().all(|c| *c == "jira"), "{categories:?}");
    }

    #[tokio::test]
    async fn names_the_categories_when_the_one_asked_for_has_no_tools() {
        let api = api().await;
        let result = search(&api, json!({ "category": "spreadsheets" }))
            .await
            .unwrap();
        assert_eq!(result["results"], json!([]));
        assert!(!result["categories"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn refuses_a_call_with_neither_a_query_nor_a_category() {
        let api = api().await;
        let err = search(&api, json!({ "query": "  " })).await.unwrap_err();
        assert!(err.contains("give a query, a category, or both"), "{err}");
    }
}

mod registry {
    use super::*;

    fn family(name: &'static str, policy: ToolPolicy, tools: &[&str]) -> ToolFamily {
        ToolFamily {
            name,
            policy,
            tools: tools
                .iter()
                .map(|t| {
                    FamilyTool::plain(tool(
                        t,
                        &format!("{t} does a thing worth finding"),
                        json!({"type": "object"}),
                        |_, _| Box::pin(async { Ok(Value::Null) }),
                    ))
                })
                .collect(),
        }
    }

    /// The active tool set is computed from registry policy, so a built-in the
    /// registry doesn't know about is assembled into the turn and then never
    /// offered to the model. Every family therefore has to appear here.
    #[tokio::test]
    #[ignore = "needs the tasks, memory, workspaces, jira, pr, projects, todos, artifacts, events, help and agents tool families, which other workstreams port"]
    async fn covers_every_family_of_built_in_tool() {
        let api = Api::new().await;
        let names: Vec<String> = builtin_descriptors(&api.state)
            .into_iter()
            .map(|d| d.name)
            .collect();
        for name in [
            "create_task",
            "remember",
            "request_attention",
            "ask_user",
            "list_repos",
            "jira_get_issue",
            "list_pr_reviews",
            "upsert_project",
            "create_todo",
            "create_artifact",
            "create_diagram",
            "search_events",
            "search_yarvis_docs",
            "post_merge_review",
        ] {
            assert!(names.iter().any(|n| n == name), "{name} is not registered");
        }
    }

    #[tokio::test]
    async fn gives_every_built_in_a_description_to_embed() {
        let api = Api::new().await;
        for d in builtin_descriptors(&api.state) {
            assert!(
                d.description.len() > 20,
                "{} needs a fixed description",
                d.name
            );
        }
    }

    #[test]
    fn round_trips_a_built_in_id() {
        assert_eq!(name_for_builtin_id("builtin:create_todo"), "create_todo");
    }

    #[tokio::test]
    async fn puts_every_tool_in_exactly_one_family() {
        let api = Api::new().await;
        let mut names: Vec<String> = builtin_descriptors(&api.state)
            .into_iter()
            .map(|d| d.name)
            .collect();
        let total = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), total);
    }

    #[tokio::test]
    async fn seeds_each_built_in_with_its_familys_policy() {
        let api = Api::new().await;
        let families = [
            family("tasks", ToolPolicy::Always, &["create_task"]),
            family("jira", ToolPolicy::Search, &["jira_get_issue"]),
        ];
        let res = sync_families(api.db(), &Embedder::Hash, &families)
            .await
            .unwrap();
        assert_eq!(res, counts(2, 0, 0));
        let rows = list_registry_tools_in(api.db()).await.unwrap();
        let by_id = |id: &str| rows.iter().find(|r| r.id == id).unwrap().policy;
        assert_eq!(by_id("builtin:create_task"), ToolPolicy::Always);
        assert_eq!(by_id("builtin:jira_get_issue"), ToolPolicy::Search);
    }

    #[test]
    fn files_each_built_in_under_its_familys_name() {
        let families = [
            family("browser", ToolPolicy::Search, &["list_browser_tabs"]),
            family("jira", ToolPolicy::Search, &["jira_get_issue"]),
        ];
        let categories = categories_for(&families);
        assert_eq!(categories["builtin:list_browser_tabs"], "browser");
        assert_eq!(categories["builtin:jira_get_issue"], "jira");
    }

    #[test]
    fn always_on_names_leave_out_delegation_and_search_families() {
        let families = [
            family("tasks", ToolPolicy::Always, &["create_task"]),
            family("delegation", ToolPolicy::Always, &["delegate"]),
            family("jira", ToolPolicy::Search, &["jira_get_issue"]),
        ];
        assert_eq!(always_on_names(&families), ["create_task"]);
    }
}
