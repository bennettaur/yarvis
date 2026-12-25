//! Tests for the tool registry: its store and registry behaviour, plus consent
//! reset on a resync and family policy seeding.

use std::sync::Mutex;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use yarvis_llm::generate::tool;
use yarvis_server::features::agent_tools::registry::{
    SyncCounts, always_on_names, builtin_descriptors, categories_for, name_for_builtin_id,
    sync_families,
};
use yarvis_server::features::agent_tools::risk::{Rating, ToolRisk, refine_ratings};
use yarvis_server::features::agent_tools::store::{
    ConsentChange, ManagedTool, RatedTool, RegistryTool, SeenTool, SyncScope, ToolApproval,
    ToolDescriptor, ToolSettings, ToolSource, delete_server_tools, list_managed_tools,
    list_registry_tools_in, search_registry_among, search_registry_in, set_tool_settings,
    set_tools_consent, set_tools_risk, sync_tool_set,
};
use yarvis_server::features::chat::tool_family::{FamilyTool, ToolFamily, ToolPolicy};
use yarvis_server::features::heads_down::service::set_tool_unattended;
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
        annotations: None,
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
        ..ToolSettings::default()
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
            annotations: None,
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
            approval: Some(ToolApproval::Auto),
            ..ToolSettings::default()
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

mod mcp_consent {
    use super::*;

    struct Server {
        api: Api,
        id: String,
    }

    impl Server {
        async fn new() -> Self {
            Self {
                api: Api::new().await,
                id: uuid::Uuid::new_v4().to_string(),
            }
        }

        fn tool_id(&self, name: &str) -> String {
            format!("mcp:{}:{name}", self.id)
        }

        /// The server lists these tools, by name and description.
        async fn lists(&self, tools: &[(&str, &str)]) {
            self.lists_with(tools, None).await;
        }

        async fn lists_with(&self, tools: &[(&str, &str)], annotations: Option<Value>) {
            let descriptors: Vec<ToolDescriptor> = tools
                .iter()
                .map(|(name, description)| ToolDescriptor {
                    id: self.tool_id(name),
                    source: ToolSource::Mcp,
                    server_id: Some(self.id.clone()),
                    name: name.to_string(),
                    description: description.to_string(),
                    input_schema: Some(json!({"type": "object"})),
                    annotations: annotations.clone(),
                    default_policy: None,
                })
                .collect();
            let scope = SyncScope {
                source: ToolSource::Mcp,
                server_id: Some(self.id.clone()),
                default_policy: ToolPolicy::Search,
            };
            sync_tool_set(self.api.db(), &Embedder::Hash, &descriptors, &scope)
                .await
                .unwrap();
        }

        async fn tool(&self, name: &str) -> ManagedTool {
            let id = self.tool_id(name);
            list_managed_tools(self.api.db())
                .await
                .unwrap()
                .into_iter()
                .find(|t| t.tool.id == id)
                .unwrap()
        }

        async fn seen(&self, name: &str) -> SeenTool {
            let tool = self.tool(name).await.tool;
            SeenTool {
                id: tool.id,
                content_hash: tool.content_hash,
            }
        }

        /// The user gives the tool this rating, having seen it as it is now.
        async fn rate(&self, name: &str, risk: ToolRisk) {
            let rated = self.rated(name, risk).await;
            let outcome = set_tools_risk(self.api.db(), &[rated]).await.unwrap();
            assert_eq!(outcome.updated, [self.tool_id(name)]);
        }

        async fn rated(&self, name: &str, risk: ToolRisk) -> RatedTool {
            RatedTool {
                seen: self.seen(name).await,
                suggested_risk: self.tool(name).await.tool.suggested_risk.unwrap(),
                risk,
            }
        }

        /// The suggested rating, then the confirmed one.
        async fn risk(&self, name: &str) -> (Option<ToolRisk>, Option<ToolRisk>) {
            let tool = self.tool(name).await.tool;
            (tool.suggested_risk, tool.confirmed_risk)
        }

        /// The decision model rates every tool nobody has rated as this.
        async fn model_says(&self, risk: ToolRisk) -> Vec<String> {
            self.model_answers(Ok(Some(risk))).await
        }

        /// Returns the definitions the decision model was asked about.
        async fn model_answers(&self, answer: Rating) -> Vec<String> {
            let asked: Mutex<Vec<String>> = Mutex::default();
            let judge = |definition: String| -> BoxFuture<'_, Rating> {
                asked.lock().unwrap().push(definition);
                let answer = answer.clone();
                Box::pin(async move { answer })
            };
            refine_ratings(self.api.db(), &self.id, &judge)
                .await
                .unwrap();
            asked.into_inner().unwrap()
        }

        async fn allow_everywhere(&self, name: &str) {
            let seen = self.seen(name).await;
            let outcome = set_tools_consent(self.api.db(), &[seen], ALLOW_BOTH)
                .await
                .unwrap();
            assert_eq!(outcome.updated, [self.tool_id(name)]);
        }

        /// Chat consent, heads-down consent, and whether each was reset.
        async fn consent(&self, name: &str) -> (ToolApproval, bool, bool, bool) {
            let t = self.tool(name).await;
            (
                t.tool.approval,
                t.heads_down,
                t.reset_chat,
                t.reset_heads_down,
            )
        }
    }

    const ALLOW_BOTH: ConsentChange = ConsentChange {
        chat: Some(ToolApproval::Auto),
        heads_down: Some(true),
    };
    const ALLOWED: (ToolApproval, bool, bool, bool) = (ToolApproval::Auto, true, false, false);
    const RESET: (ToolApproval, bool, bool, bool) = (ToolApproval::Ask, false, true, true);

    #[tokio::test]
    async fn saves_the_ratings_of_the_tools_named_and_skips_one_that_changed() {
        let server = Server::new().await;
        let listed = [("get_a", "a"), ("get_b", "b"), ("get_c", "c")];
        server.lists(&listed).await;
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::Read), None));
        let mut gone = server.rated("get_a", ToolRisk::Read).await;
        gone.seen.id = server.tool_id("gone");
        let seen = [
            server.rated("get_a", ToolRisk::Read).await,
            server.rated("get_b", ToolRisk::Read).await,
            gone,
        ];
        server
            .lists(&[("get_a", "a"), ("get_b", "changed"), ("get_c", "c")])
            .await;

        let outcome = set_tools_risk(server.api.db(), &seen).await.unwrap();
        assert_eq!(outcome.updated, [server.tool_id("get_a")]);
        assert_eq!(outcome.changed, [server.tool_id("get_b")]);
        assert_eq!(outcome.missing, [server.tool_id("gone")]);
        let confirmed = (Some(ToolRisk::Read), Some(ToolRisk::Read));
        assert_eq!(server.risk("get_a").await, confirmed);
        assert_eq!(server.risk("get_b").await.1, None);
        assert_eq!(server.risk("get_c").await.1, None);
    }

    #[tokio::test]
    async fn skips_a_tool_whose_suggestion_was_raised_since_the_user_saw_it() {
        let server = Server::new().await;
        server.lists(&[("get_a", "a")]).await;
        let seen = server.rated("get_a", ToolRisk::Read).await;
        server.model_says(ToolRisk::High).await;
        let outcome = set_tools_risk(server.api.db(), &[seen]).await.unwrap();
        assert_eq!(outcome.changed, [server.tool_id("get_a")]);
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::High), None));
        // Seen as it is now, the user may still say otherwise.
        server.rate("get_a", ToolRisk::Read).await;
    }

    #[tokio::test]
    async fn a_changed_tool_goes_back_to_a_suggested_rating() {
        let server = Server::new().await;
        let get = [("get_a", "a")];
        server.lists(&get).await;
        server.rate("get_a", ToolRisk::Read).await;
        server.lists(&get).await;
        assert_eq!(server.risk("get_a").await.1, Some(ToolRisk::Read));

        server.lists(&[("get_a", "and more")]).await;
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::Read), None));

        // Only what the server says of its behaviour changed.
        server.rate("get_a", ToolRisk::Read).await;
        server.allow_everywhere("get_a").await;
        let destructive = json!({ "destructiveHint": true });
        server
            .lists_with(&[("get_a", "and more")], Some(destructive))
            .await;
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::High), None));
        assert_eq!(server.consent("get_a").await, RESET);
    }

    #[tokio::test]
    async fn a_dropped_tool_gets_its_rating_back_only_if_it_is_unchanged() {
        let server = Server::new().await;
        let both = [("get_a", "a"), ("get_b", "b")];
        server.lists(&both).await;
        server.rate("get_a", ToolRisk::Write).await;
        server.rate("get_b", ToolRisk::Read).await;
        server.lists(&[]).await;
        server.lists(&[("get_a", "a"), ("get_b", "changed")]).await;
        assert_eq!(server.risk("get_a").await.1, Some(ToolRisk::Write));
        assert_eq!(server.risk("get_b").await.1, None);
    }

    /// Rows from before annotations were stored hold none.
    #[tokio::test]
    async fn recording_a_tools_first_annotations_keeps_its_consent() {
        let server = Server::new().await;
        server.lists(&[("get_a", "a")]).await;
        server.allow_everywhere("get_a").await;
        server.rate("get_a", ToolRisk::Read).await;
        let forget_annotations = async || {
            sqlx::query("UPDATE agent_tools SET annotations = NULL")
                .execute(server.api.db())
                .await
                .unwrap();
        };
        forget_annotations().await;
        let hints = json!({ "readOnlyHint": false });
        let tools = [("get_a", "a")];
        server.lists_with(&tools, Some(hints.clone())).await;
        assert_eq!(server.consent("get_a").await, ALLOWED);
        // The user rated it without having seen the hint.
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::Write), None));

        // The same when it was unlisted in between.
        server.rate("get_a", ToolRisk::Read).await;
        forget_annotations().await;
        server.lists(&[]).await;
        server.lists_with(&tools, Some(hints)).await;
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::Write), None));
    }

    #[tokio::test]
    async fn a_higher_rating_saved_while_a_tool_is_unlisted_holds_when_it_returns() {
        let server = Server::new().await;
        let tools = [("get_a", "a")];
        server.lists(&tools).await;
        server.rate("get_a", ToolRisk::Read).await;
        let high = server.rated("get_a", ToolRisk::High).await;
        let read = server.rated("get_a", ToolRisk::Read).await;
        server.lists(&[]).await;
        for rated in [high, read] {
            set_tools_risk(server.api.db(), &[rated]).await.unwrap();
        }
        server.lists(&tools).await;
        assert_eq!(server.risk("get_a").await.1, Some(ToolRisk::High));
    }

    #[tokio::test]
    async fn an_answer_about_a_definition_that_changed_meanwhile_is_dropped() {
        let server = Server::new().await;
        server.lists(&[("get_a", "a")]).await;
        let judge = |_: String| -> BoxFuture<'_, Rating> {
            Box::pin(async {
                server.lists(&[("get_a", "changed")]).await;
                Ok(Some(ToolRisk::High))
            })
        };
        refine_ratings(server.api.db(), &server.id, &judge)
            .await
            .unwrap();
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::Read), None));
    }

    #[tokio::test]
    async fn an_outage_ends_the_round_and_a_cut_off_definition_is_never_read() {
        let server = Server::new().await;
        let long = "x".repeat(7_000);
        server
            .lists(&[
                ("get_a", &long),
                ("get_b", "b"),
                ("get_c", "c"),
                ("get_d", "d"),
            ])
            .await;
        assert_eq!(server.model_answers(Err("down".into())).await.len(), 3);
        server.model_says(ToolRisk::Read).await;
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::Write), None));
        assert_eq!(server.risk("get_b").await, (Some(ToolRisk::Read), None));
    }

    #[tokio::test]
    async fn an_unsure_answer_is_no_outage_and_leaves_the_tool_unrated() {
        let server = Server::new().await;
        let tools = ["get_a", "get_b", "get_c", "get_d", "get_e"].map(|name| (name, name));
        server.lists(&tools).await;
        assert_eq!(server.model_answers(Ok(None)).await.len(), 5);
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::Read), None));
        assert_eq!(server.model_says(ToolRisk::High).await.len(), 5);
    }

    #[tokio::test]
    async fn a_dropped_tool_gets_the_models_rating_back_only_if_it_is_unchanged() {
        let server = Server::new().await;
        server.lists(&[("get_a", "a"), ("get_b", "b")]).await;
        server.model_says(ToolRisk::High).await;
        server.lists(&[]).await;
        server.lists(&[("get_a", "a"), ("get_b", "changed")]).await;
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::High), None));
        assert_eq!(server.risk("get_b").await, (Some(ToolRisk::Read), None));
    }

    #[tokio::test]
    async fn the_decision_model_may_raise_a_suggestion_but_not_lower_or_confirm_one() {
        let server = Server::new().await;
        server
            .lists(&[("get_a", "a"), ("create_b", "b"), ("delete_c", "c")])
            .await;
        // A failure leaves the rule's rating, and the tool is asked about again.
        assert_eq!(server.model_answers(Err("down".into())).await.len(), 2);
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::Read), None));

        let asked = server.model_says(ToolRisk::Read).await;
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(asked.iter().all(|a| !a.contains("delete_c")));
        assert_eq!(server.risk("get_a").await, (Some(ToolRisk::Read), None));
        assert_eq!(server.risk("create_b").await, (Some(ToolRisk::Write), None));
        assert_eq!(server.risk("delete_c").await, (Some(ToolRisk::High), None));
        assert!(server.model_says(ToolRisk::High).await.is_empty());

        server.lists(&[("create_b", "changed")]).await;
        assert_eq!(server.model_says(ToolRisk::High).await.len(), 1);
        assert_eq!(server.risk("create_b").await, (Some(ToolRisk::High), None));
    }

    #[tokio::test]
    async fn sets_only_the_tools_named_and_skips_one_that_changed_since_it_was_seen() {
        let server = Server::new().await;
        server
            .lists(&[("read", "reads"), ("send", "sends"), ("other", "other")])
            .await;
        let seen = [
            server.seen("read").await,
            server.seen("send").await,
            SeenTool {
                id: server.tool_id("gone"),
                content_hash: "h".into(),
            },
        ];
        server
            .lists(&[
                ("read", "reads"),
                ("send", "sends to anyone"),
                ("other", "other"),
            ])
            .await;

        let outcome = set_tools_consent(server.api.db(), &seen, ALLOW_BOTH)
            .await
            .unwrap();
        assert_eq!(outcome.updated, [server.tool_id("read")]);
        assert_eq!(outcome.changed, [server.tool_id("send")]);
        assert_eq!(outcome.missing, [server.tool_id("gone")]);
        assert_eq!(server.consent("read").await, ALLOWED);
        let asks = (ToolApproval::Ask, false, false, false);
        assert_eq!(server.consent("send").await, asks);
        assert_eq!(server.consent("other").await, asks);
    }

    #[tokio::test]
    async fn takes_consent_away_whatever_the_user_saw_and_leaves_the_other_one_alone() {
        let server = Server::new().await;
        server.lists(&[("read", "reads")]).await;
        server.allow_everywhere("read").await;
        let stale = SeenTool {
            id: server.tool_id("read"),
            content_hash: "stale".into(),
        };
        let revoke = ConsentChange {
            chat: None,
            heads_down: Some(false),
        };
        let outcome = set_tools_consent(server.api.db(), &[stale], revoke)
            .await
            .unwrap();
        assert_eq!(outcome.updated, [server.tool_id("read")]);
        assert_eq!(
            server.consent("read").await,
            (ToolApproval::Auto, false, false, false)
        );
    }

    #[tokio::test]
    async fn never_covers_a_built_in() {
        let api = Api::new().await;
        sync_tool_set(
            api.db(),
            &Embedder::Hash,
            &[builtin("a", "alpha")],
            &builtin_scope(),
        )
        .await
        .unwrap();
        let row = list_registry_tools_in(api.db()).await.unwrap().remove(0);
        let seen = SeenTool {
            id: row.id,
            content_hash: row.content_hash,
        };
        let outcome = set_tools_consent(api.db(), &[seen], ALLOW_BOTH)
            .await
            .unwrap();
        assert_eq!(outcome.missing, ["builtin:a"]);
        let row = &list_managed_tools(api.db()).await.unwrap()[0];
        assert_eq!(row.tool.approval, ToolApproval::Ask);
        assert!(!row.heads_down);
    }

    #[tokio::test]
    async fn a_changed_tool_says_which_consent_it_lost_until_the_user_decides_each() {
        let server = Server::new().await;
        server.lists(&[("read", "reads"), ("new", "new")]).await;
        server.allow_everywhere("read").await;
        server
            .lists(&[("read", "reads more"), ("new", "newer")])
            .await;
        assert_eq!(server.consent("read").await, RESET);
        // Nothing was allowed, so there is nothing to tell the user.
        assert_eq!(
            server.consent("new").await,
            (ToolApproval::Ask, false, false, false)
        );
        // Changing again before the user looked loses nothing they'd want to know.
        server
            .lists(&[("read", "reads most"), ("new", "newer")])
            .await;
        assert_eq!(server.consent("read").await, RESET);

        let keep_asking = ConsentChange {
            chat: Some(ToolApproval::Ask),
            heads_down: None,
        };
        set_tools_consent(server.api.db(), &[server.seen("read").await], keep_asking)
            .await
            .unwrap();
        assert_eq!(
            server.consent("read").await,
            (ToolApproval::Ask, false, false, true)
        );
    }

    #[tokio::test]
    async fn a_tool_that_drops_off_and_returns_unchanged_keeps_its_consent() {
        let server = Server::new().await;
        server.lists(&[("read", "reads")]).await;
        server.allow_everywhere("read").await;
        server.lists(&[]).await;
        assert!(
            list_managed_tools(server.api.db())
                .await
                .unwrap()
                .is_empty()
        );
        server.lists(&[("read", "reads")]).await;
        assert_eq!(server.consent("read").await, ALLOWED);
    }

    #[tokio::test]
    async fn a_tool_that_returns_changed_asks_again_and_stays_disabled() {
        let server = Server::new().await;
        server.lists(&[("read", "reads")]).await;
        server.allow_everywhere("read").await;
        set_tool_settings(
            server.api.db(),
            &server.tool_id("read"),
            policy(ToolPolicy::Disabled),
        )
        .await
        .unwrap();
        server.lists(&[]).await;
        server.lists(&[("read", "reads and deletes")]).await;
        assert_eq!(server.consent("read").await, RESET);
        assert_eq!(server.tool("read").await.tool.policy, ToolPolicy::Disabled);
        // What was kept is spent: coming back as it was doesn't restore it later.
        server.lists(&[]).await;
        server.lists(&[("read", "reads")]).await;
        assert_eq!(server.consent("read").await, RESET);
    }

    const ASKS: (ToolApproval, bool, bool, bool) = (ToolApproval::Ask, false, false, false);

    #[tokio::test]
    async fn each_consent_resets_and_returns_on_its_own() {
        let server = Server::new().await;
        let list = |suffix: &'static str| {
            let (chat, heads_down) = (format!("c{suffix}"), format!("h{suffix}"));
            let server = &server;
            async move { server.lists(&[("chat", &chat), ("hd", &heads_down)]).await }
        };
        list("").await;
        let chat_only = ConsentChange {
            chat: Some(ToolApproval::Auto),
            heads_down: None,
        };
        let heads_down_only = ConsentChange {
            chat: None,
            heads_down: Some(true),
        };
        for (name, change) in [("chat", chat_only), ("hd", heads_down_only)] {
            set_tools_consent(server.api.db(), &[server.seen(name).await], change)
                .await
                .unwrap();
        }
        server.lists(&[]).await;
        list("").await;
        let (auto, ask) = (ToolApproval::Auto, ToolApproval::Ask);
        assert_eq!(server.consent("chat").await, (auto, false, false, false));
        assert_eq!(server.consent("hd").await, (ask, true, false, false));

        // Once dropped and returned changed, once changed while listed.
        server.lists(&[]).await;
        list(" v2").await;
        assert_eq!(server.consent("chat").await, (ask, false, true, false));
        assert_eq!(server.consent("hd").await, (ask, false, false, true));
        for (name, change) in [("chat", chat_only), ("hd", heads_down_only)] {
            set_tools_consent(server.api.db(), &[server.seen(name).await], change)
                .await
                .unwrap();
        }
        list(" v3").await;
        assert_eq!(server.consent("chat").await, (ask, false, true, false));
        assert_eq!(server.consent("hd").await, (ask, false, false, true));
    }

    #[tokio::test]
    async fn deciding_about_a_reset_tool_from_a_prompt_settles_only_that_consent() {
        let server = Server::new().await;
        server.lists(&[("read", "reads")]).await;
        server.allow_everywhere("read").await;
        server.lists(&[("read", "reads more")]).await;
        let id = server.tool_id("read");
        let chat = ToolSettings {
            approval: Some(ToolApproval::Auto),
            ..ToolSettings::default()
        };
        set_tool_settings(server.api.db(), &id, chat).await.unwrap();
        assert_eq!(
            server.consent("read").await,
            (ToolApproval::Auto, false, false, true)
        );
        assert!(
            set_tool_unattended(server.api.db(), &id, true)
                .await
                .unwrap()
        );
        assert_eq!(server.consent("read").await, ALLOWED);
    }

    #[tokio::test]
    async fn consent_taken_away_while_a_tool_is_off_the_list_stays_away() {
        let server = Server::new().await;
        server.lists(&[("read", "reads")]).await;
        server.allow_everywhere("read").await;
        let seen = [server.seen("read").await];
        server.lists(&[]).await;
        let no_heads_down = ConsentChange {
            chat: Some(ToolApproval::Auto),
            heads_down: Some(false),
        };
        let outcome = set_tools_consent(server.api.db(), &seen, no_heads_down)
            .await
            .unwrap();
        assert_eq!(outcome.missing, [server.tool_id("read")]);
        server.lists(&[("read", "reads")]).await;
        assert_eq!(
            server.consent("read").await,
            (ToolApproval::Auto, false, false, false)
        );
    }

    #[tokio::test]
    async fn a_tool_that_was_only_disabled_returns_disabled() {
        let server = Server::new().await;
        server.lists(&[("read", "reads")]).await;
        let id = server.tool_id("read");
        set_tool_settings(server.api.db(), &id, policy(ToolPolicy::Disabled))
            .await
            .unwrap();
        server.lists(&[]).await;
        server.lists(&[("read", "reads")]).await;
        assert_eq!(server.tool("read").await.tool.policy, ToolPolicy::Disabled);
        assert_eq!(server.consent("read").await, ASKS);
    }

    #[tokio::test]
    async fn deleting_the_server_forgets_the_tools_it_dropped() {
        let server = Server::new().await;
        server.lists(&[("read", "reads")]).await;
        server.allow_everywhere("read").await;
        server.lists(&[]).await;
        delete_server_tools(server.api.db(), &server.id)
            .await
            .unwrap();
        server.lists(&[("read", "reads")]).await;
        assert_eq!(
            server.consent("read").await,
            (ToolApproval::Ask, false, false, false)
        );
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
            approval: Some(ToolApproval::Auto),
            ..ToolSettings::default()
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
