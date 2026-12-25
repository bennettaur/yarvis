//! Tests for the MCP routes and the CRUD and delete halves of the service, plus
//! live tools against a real MCP server and a stdio server's environment.
//! The pure halves (config, OAuth, connection errors) are unit tests beside the
//! code.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use futures_util::future::BoxFuture;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use yarvis_llm::generate::ToolContext;
use yarvis_server::features::agent_tools::store::{
    SyncScope, ToolDescriptor, ToolSource, sync_tool_set,
};
use yarvis_server::features::chat::tool_family::ToolPolicy;
use yarvis_server::features::mcp::chat_tools::McpToolSource;
use yarvis_server::features::mcp::connection_manager::{ConnectError, McpTransport};
use yarvis_server::features::mcp::oauth::{CALLBACK_PATH, OAuthWriter};
use yarvis_server::features::mcp::routes::callback_route;
use yarvis_server::features::mcp::service::{
    McpServerInput, McpServerUpdate, Transport, create_mcp_server, delete_mcp_server,
    get_mcp_server, list_mcp_servers, update_mcp_server,
};
use yarvis_server::features::memory::embedder::Embedder;
use yarvis_server::secret_blob::{SecretBlob, Store as SecretStore};
use yarvis_server::secret_store::memory::MemoryBackend;
use yarvis_server::settings::SettingsStore;

use crate::common::features::Api;
use crate::common::until;

const UNKNOWN: &str = "00000000-0000-0000-0000-000000000000";

/// Every OAuth bundle written, as the secret store would receive it.
#[derive(Default)]
struct Recorder(Mutex<Vec<(String, Option<Value>)>>);

impl OAuthWriter for Recorder {
    fn save<'a>(
        &'a self,
        server_id: &'a str,
        oauth: Option<Value>,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.0.lock().unwrap().push((server_id.to_string(), oauth));
        Box::pin(async { Ok(()) })
    }
}

/// An app whose settings file, secret store and OAuth writer are its own.
struct Env {
    api: Api,
    _dir: tempfile::TempDir,
}

async fn env() -> Env {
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
    api.state
        .mcp
        .set_oauth_writer(Arc::new(Recorder::default()));
    Env { api, _dir: dir }
}

impl Env {
    async fn create(&self, body: Value) -> (StatusCode, Value) {
        self.api.call("POST", "/api/mcp/servers", Some(body)).await
    }

    async fn create_oauth_server(&self, extra: Value) -> (StatusCode, Value) {
        let mut body = json!({
            "name": "locker",
            "transport": "http",
            "url": "https://mcp.example.com/mcp",
            "oauth": true,
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        self.create(body).await
    }

    async fn create_plain_server(&self) -> String {
        let (_, created) = self
            .create(json!({
                "name": "plain",
                "transport": "http",
                "url": "https://mcp.example.com/mcp",
            }))
            .await;
        created["id"].as_str().unwrap().to_string()
    }

    /// The OAuth callback as the browser reaches it, outside the token wall.
    async fn callback(&self, query: &str) -> (StatusCode, String) {
        let app = Router::new()
            .route(CALLBACK_PATH, get(callback_route))
            .with_state(self.api.state.clone());
        let uri = format!("{CALLBACK_PATH}{query}");
        let response = app
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }
}

fn http_input(name: &str) -> McpServerInput {
    McpServerInput {
        name: name.into(),
        transport: Transport::Http,
        url: Some("https://mcp.example.com/sse".into()),
        command: None,
        args: vec![],
        header_names: vec![],
        oauth: false,
        oauth_scope: None,
        enabled: true,
    }
}

fn stdio_input(name: &str) -> McpServerInput {
    McpServerInput {
        transport: Transport::Stdio,
        url: None,
        command: Some("npx".into()),
        ..http_input(name)
    }
}

mod mcp_server_routes {
    use super::*;

    #[tokio::test]
    async fn creates_lists_patches_and_deletes_a_server() {
        let env = env().await;
        let (status, created) = env
            .create(json!({
                "name": "remote",
                "transport": "http",
                "url": "https://mcp.example.com/sse",
                "headerNames": ["X-Tenant"],
            }))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(created["name"], "remote");
        let id = created["id"].as_str().unwrap();

        let (_, rows) = env.api.get("/api/mcp/servers").await;
        assert!(rows.as_array().unwrap().iter().any(|r| r["id"] == id));

        let (status, patched) = env
            .api
            .call(
                "PATCH",
                &format!("/api/mcp/servers/{id}"),
                Some(json!({"enabled": false})),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(patched["enabled"], false);

        let (status, _) = env
            .api
            .call("DELETE", &format!("/api/mcp/servers/{id}"), None)
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = env.api.get(&format!("/api/mcp/servers/{id}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn creates_a_stdio_server_with_a_command() {
        let env = env().await;
        let (status, _) = env
            .create(json!({
                "name": "fs",
                "transport": "stdio",
                "command": "npx",
                "args": ["-y", "server"],
            }))
            .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    /// The Add-server form sends both `url` and `command`, nulling the one
    /// its transport doesn't use.
    #[tokio::test]
    async fn accepts_the_forms_payload_which_nulls_the_unused_transports_field() {
        let env = env().await;
        let (http, _) = env
            .create(json!({
                "name": "locker",
                "transport": "http",
                "url": "https://mcp.example.com/mcp",
                "command": null,
                "args": [],
                "headerNames": [],
                "oauth": false,
                "oauthScope": null,
            }))
            .await;
        assert_eq!(http, StatusCode::CREATED);

        let (stdio, _) = env
            .create(json!({
                "name": "fs",
                "transport": "stdio",
                "url": null,
                "command": "npx",
                "args": ["-y", "server"],
                "headerNames": [],
                "oauth": false,
                "oauthScope": null,
            }))
            .await;
        assert_eq!(stdio, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn rejects_an_http_server_without_a_url() {
        let env = env().await;
        let (status, _) = env
            .create(json!({"name": "bad", "transport": "http"}))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rejects_a_stdio_server_without_a_command() {
        let env = env().await;
        let (status, _) = env
            .create(json!({"name": "bad", "transport": "stdio"}))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rejects_a_url_the_outbound_check_refuses() {
        let env = env().await;
        for url in [
            "http://169.254.169.254/latest",
            "http://127.0.0.1:9/mcp",
            "ftp://x.example",
        ] {
            let (status, _) = env
                .create(json!({"name": "bad", "transport": "http", "url": url}))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{url}");
        }
    }

    #[tokio::test]
    async fn rejects_a_reserved_header_name() {
        let env = env().await;
        let (status, _) = env
            .create(json!({
                "name": "bad",
                "transport": "http",
                "url": "https://mcp.example.com/mcp",
                "headerNames": ["Authorization"],
            }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn requires_authentication() {
        let env = env().await;
        let (status, _) = env.api.call_as(None, "GET", "/api/mcp/servers", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn returns_404_when_refreshing_an_unknown_server() {
        let env = env().await;
        let (status, _) = env
            .api
            .call("POST", &format!("/api/mcp/servers/{UNKNOWN}/refresh"), None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_disabled_server_refreshes_to_disconnected() {
        let env = env().await;
        let (_, created) = env
            .create(json!({
                "name": "off",
                "transport": "stdio",
                "command": "npx",
                "enabled": false,
            }))
            .await;
        let id = created["id"].as_str().unwrap();
        let (status, result) = env
            .api
            .call("POST", &format!("/api/mcp/servers/{id}/refresh"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result, json!({"connected": false, "toolCount": 0}));
    }
}

mod mcp_oauth_routes {
    use super::*;

    #[tokio::test]
    async fn stores_the_oauth_flag_and_scope() {
        let env = env().await;
        let (status, created) = env
            .create_oauth_server(json!({"oauthScope": "api:read offline_access"}))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(created["oauth"], true);
        assert_eq!(created["oauthScope"], "api:read offline_access");
    }

    #[tokio::test]
    async fn defaults_oauth_off_so_existing_servers_keep_their_bearer_headers() {
        let env = env().await;
        let id = env.create_plain_server().await;
        let (_, row) = env.api.get(&format!("/api/mcp/servers/{id}")).await;
        assert_eq!(row["oauth"], false);
        assert_eq!(row["oauthScope"], Value::Null);
    }

    #[tokio::test]
    async fn rejects_oauth_on_a_stdio_server() {
        let env = env().await;
        let (status, _) = env
            .create(json!({"name": "fs", "transport": "stdio", "command": "npx", "oauth": true}))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rejects_a_scope_string_that_isnt_space_separated_tokens() {
        let env = env().await;
        let (status, _) = env
            .create_oauth_server(json!({"oauthScope": "api:read \"injected\""}))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn reports_oauth_status_alongside_the_connection_status() {
        let env = env().await;
        let (_, created) = env.create_oauth_server(json!({})).await;
        let id = created["id"].as_str().unwrap();
        let (_, status) = env.api.get(&format!("/api/mcp/servers/{id}/status")).await;
        assert_eq!(status["connected"], false);
        assert_eq!(
            status["oauth"],
            json!({"registered": false, "authorized": false, "scope": null})
        );
    }

    #[tokio::test]
    async fn reports_no_oauth_status_for_a_server_that_doesnt_use_it() {
        let env = env().await;
        let id = env.create_plain_server().await;
        let (_, status) = env.api.get(&format!("/api/mcp/servers/{id}/status")).await;
        assert_eq!(status["oauth"], Value::Null);
    }

    #[tokio::test]
    async fn refuses_to_authorize_a_server_that_doesnt_use_oauth() {
        let env = env().await;
        let id = env.create_plain_server().await;
        let (status, _) = env
            .api
            .call("POST", &format!("/api/mcp/servers/{id}/authorize"), None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn requires_authentication_to_start_a_flow() {
        let env = env().await;
        let (status, _) = env
            .api
            .call_as(
                None,
                "POST",
                &format!("/api/mcp/servers/{UNKNOWN}/authorize"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn refuses_to_authorize_a_disabled_server() {
        let env = env().await;
        let (_, created) = env.create_oauth_server(json!({"enabled": false})).await;
        let id = created["id"].as_str().unwrap();
        let (status, body) = env
            .api
            .call("POST", &format!("/api/mcp/servers/{id}/authorize"), None)
            .await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(body["error"], "enable the server before authorizing it");
    }

    #[tokio::test]
    async fn disconnecting_forgets_the_bundle_in_the_secret_store() {
        let env = env().await;
        let recorder = Arc::new(Recorder::default());
        env.api.state.mcp.set_oauth_writer(recorder.clone());
        let (_, created) = env.create_oauth_server(json!({})).await;
        let id = created["id"].as_str().unwrap();
        let (status, body) = env
            .api
            .call(
                "POST",
                &format!("/api/mcp/servers/{id}/oauth/disconnect"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"ok": true}));
        // Only this server's bundle, and a delete rather than an empty one.
        assert_eq!(*recorder.0.lock().unwrap(), [(id.to_string(), None)]);
    }
}

mod mcp_oauth_callback {
    use super::*;

    #[tokio::test]
    async fn refuses_a_callback_whose_state_it_never_issued() {
        let env = env().await;
        let (status, page) = env.callback("?code=abc&state=forged").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(page.contains("unknown or expired"), "{page}");
    }

    #[tokio::test]
    async fn reports_an_authorization_the_user_declined_by_its_error_code_only() {
        let env = env().await;
        let (status, page) = env
            .callback("?error=access_denied&error_description=Visit%20evil.example")
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(page.contains("Authorization failed (access_denied)."));
        // The page is served on the server's own origin, so no free text
        // from the query.
        assert!(!page.contains("evil.example"));
    }

    #[tokio::test]
    async fn refuses_a_callback_with_no_code() {
        let env = env().await;
        let (status, _) = env.callback("?state=abc").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
}

mod tool_registry_routes {
    use super::*;

    async fn seed_mcp_tool(env: &Env) -> String {
        let server = uuid::Uuid::new_v4().to_string();
        let id = format!("mcp:{server}:echo");
        let descriptor = ToolDescriptor {
            id: id.clone(),
            source: ToolSource::Mcp,
            server_id: Some(server.clone()),
            name: "echo".into(),
            description: "echoes".into(),
            input_schema: Some(json!({"type": "object"})),
            default_policy: None,
        };
        let scope = SyncScope {
            source: ToolSource::Mcp,
            server_id: Some(server),
            default_policy: ToolPolicy::Search,
        };
        sync_tool_set(env.api.db(), &Embedder::Hash, &[descriptor], &scope)
            .await
            .unwrap();
        id
    }

    #[tokio::test]
    #[ignore = "needs the tasks tool family (create_task), which another workstream ports"]
    async fn seeds_built_in_tools_as_always_and_lists_them() {
        let env = env().await;
        let (status, tools) = env.api.get("/api/mcp/tools").await;
        assert_eq!(status, StatusCode::OK);
        let create_task = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "builtin:create_task")
            .unwrap();
        assert_eq!(create_task["source"], "builtin");
        assert_eq!(create_task["policy"], "always");
    }

    #[tokio::test]
    #[ignore = "needs the tasks tool family (create_task), which another workstream ports"]
    async fn updates_a_tools_policy() {
        let env = env().await;
        env.api.get("/api/mcp/tools").await;
        let (status, row) = env
            .api
            .call(
                "PATCH",
                "/api/mcp/tools/builtin:create_task",
                Some(json!({"policy": "search"})),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["policy"], "search");
        let (_, tools) = env.api.get("/api/mcp/tools").await;
        let row = tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == "builtin:create_task")
            .unwrap();
        assert_eq!(row["policy"], "search");
    }

    /// The tests above on the built-ins: listing the tools
    /// seeds them from the same families a turn assembles.
    #[tokio::test]
    async fn seeds_the_ported_built_ins_with_their_familys_policy() {
        let env = env().await;
        let (status, tools) = env.api.get("/api/mcp/tools").await;
        assert_eq!(status, StatusCode::OK);
        for id in ["builtin:request_attention", "builtin:ask_user"] {
            let row = tools
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["id"] == id)
                .unwrap_or_else(|| panic!("{id} is not registered"));
            assert_eq!(row["source"], "builtin");
            assert_eq!(row["policy"], "always");
        }
    }

    #[tokio::test]
    async fn a_built_in_moved_behind_search_is_found_by_search() {
        let env = env().await;
        let search = || async {
            let (status, hits) = env
                .api
                .call(
                    "POST",
                    "/api/mcp/tools/search",
                    // The largest limit, so the answer is whether search can find it at
                    // all, not how the test embedder ranks it among the others.
                    Some(json!({"query": "ask the user to look at something", "limit": 50})),
                )
                .await;
            assert_eq!(status, StatusCode::OK);
            hits.as_array()
                .unwrap()
                .iter()
                .any(|h| h["id"] == "builtin:request_attention")
        };
        // Always on, so search has nothing to find it for.
        assert!(!search().await);

        let (status, row) = env
            .api
            .call(
                "PATCH",
                "/api/mcp/tools/builtin:request_attention",
                Some(json!({"policy": "search"})),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["policy"], "search");
        assert!(search().await);
    }

    #[tokio::test]
    async fn sets_consent_for_the_tools_picked_and_lists_it() {
        let env = env().await;
        let id = seed_mcp_tool(&env).await;
        let put = |body: Value| env.api.call("PUT", "/api/mcp/tools/consent", Some(body));
        let listed = || async {
            let (_, tools) = env.api.get("/api/mcp/tools").await;
            let tools = tools.as_array().unwrap().clone();
            tools.into_iter().find(|t| t["id"] == id).unwrap()
        };
        let hash = listed().await["contentHash"].clone();

        let (status, outcome) = put(json!({
            "tools": [{ "id": id, "contentHash": "stale" }], "chat": "auto",
        }))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            outcome,
            json!({ "updated": [], "changed": [id], "missing": [] })
        );

        let (status, outcome) = put(json!({
            "tools": [{ "id": id, "contentHash": hash }], "chat": "auto", "headsDown": true,
        }))
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(outcome["updated"], json!([id]));
        let row = listed().await;
        assert_eq!(row["approval"], "auto");
        assert_eq!(row["headsDown"], true);
        assert_eq!(row["resetChat"], false);
        assert_eq!(row["resetHeadsDown"], false);
    }

    #[tokio::test]
    async fn refuses_consent_for_a_built_in_and_a_request_that_sets_or_names_nothing() {
        let env = env().await;
        let mcp = json!([{ "id": "mcp:s:t", "contentHash": "h" }]);
        for body in [
            json!({ "tools": [{ "id": "builtin:recall", "contentHash": "h" }], "chat": "auto" }),
            json!({ "tools": mcp }),
            json!({ "tools": [], "chat": "auto" }),
            // A filter names nothing the user saw.
            json!({ "server": "s", "chat": "auto" }),
        ] {
            let (status, _) = env
                .api
                .call("PUT", "/api/mcp/tools/consent", Some(body.clone()))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
    }

    #[tokio::test]
    async fn allows_one_tool_in_chat_and_heads_down_together() {
        let env = env().await;
        let id = seed_mcp_tool(&env).await;
        let patch = |id: String| {
            let api = &env.api;
            async move {
                let body = json!({ "approval": "auto", "headsDown": true });
                api.call("PATCH", &format!("/api/mcp/tools/{id}"), Some(body))
                    .await
            }
        };
        assert_eq!(patch(id.clone()).await.0, StatusCode::OK);
        let consent: (String, bool) =
            sqlx::query_as("SELECT approval::text, unattended FROM agent_tools WHERE id = $1")
                .bind(&id)
                .fetch_one(env.api.db())
                .await
                .unwrap();
        assert_eq!(consent, ("auto".into(), true));
        let heads_down = |id: &str| {
            let (api, path) = (&env.api, format!("/api/mcp/tools/{id}"));
            async move {
                let body = json!({ "headsDown": false });
                api.call("PATCH", &path, Some(body)).await.0
            }
        };
        assert_eq!(heads_down(&id).await, StatusCode::OK);
        assert_eq!(heads_down("mcp:s:gone").await, StatusCode::NOT_FOUND);
        assert_eq!(heads_down("builtin:recall").await, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rejects_an_unknown_policy_value() {
        let env = env().await;
        let (status, _) = env
            .api
            .call(
                "PATCH",
                "/api/mcp/tools/builtin:create_task",
                Some(json!({"policy": "bogus"})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    #[ignore = "needs the memory and workspaces tool families, which other workstreams port"]
    async fn searches_only_search_policy_tools() {
        let env = env().await;
        env.api.get("/api/mcp/tools").await;
        let search = |query: &'static str| {
            let api = &env.api;
            async move {
                let (_, hits) = api
                    .call(
                        "POST",
                        "/api/mcp/tools/search",
                        Some(json!({"query": query})),
                    )
                    .await;
                hits.as_array()
                    .unwrap()
                    .iter()
                    .map(|h| h["id"].as_str().unwrap().to_string())
                    .collect::<Vec<_>>()
            }
        };
        // `remember` is always on, so search has nothing to find it for.
        assert!(
            !search("remember a fact")
                .await
                .contains(&"builtin:remember".to_string())
        );
        // A situational family is behind search, which is how the agent finds it.
        assert!(
            search("start a claude session in a workspace")
                .await
                .contains(&"builtin:create_workspace_session".to_string())
        );
        env.api
            .call(
                "PATCH",
                "/api/mcp/tools/builtin:remember",
                Some(json!({"policy": "search"})),
            )
            .await;
        assert!(
            search("remember a fact")
                .await
                .contains(&"builtin:remember".to_string())
        );
    }

    /// Whether a built-in asks follows from how the turn was composed, so no
    /// row may record consent for one.
    #[tokio::test]
    async fn refuses_standing_consent_on_a_built_in() {
        let env = env().await;
        let (status, body) = env
            .api
            .call(
                "PATCH",
                "/api/mcp/tools/builtin:create_task",
                Some(json!({"approval": "auto"})),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"], "approval can only be set on an MCP tool");
    }

    #[tokio::test]
    async fn records_standing_consent_on_an_mcp_tool() {
        let env = env().await;
        let id = seed_mcp_tool(&env).await;
        let (status, row) = env
            .api
            .call(
                "PATCH",
                &format!("/api/mcp/tools/{id}"),
                Some(json!({"approval": "auto"})),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["approval"], "auto");
        assert_eq!(row["policy"], "search");
    }

    #[tokio::test]
    async fn needs_a_policy_or_an_approval() {
        let env = env().await;
        let id = seed_mcp_tool(&env).await;
        let (status, _) = env
            .api
            .call("PATCH", &format!("/api/mcp/tools/{id}"), Some(json!({})))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn bounds_the_search_limit() {
        let env = env().await;
        for body in [
            json!({"query": ""}),
            json!({"query": "x", "limit": 0}),
            json!({"query": "x", "limit": 51}),
        ] {
            let (status, _) = env
                .api
                .call("POST", "/api/mcp/tools/search", Some(body.clone()))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
    }
}

mod mcp_server_crud {
    use super::*;

    #[tokio::test]
    async fn lists_no_servers_when_none_exist() {
        let env = env().await;
        assert!(list_mcp_servers(&env.api.state).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn creates_a_server_and_reads_it_back_by_id() {
        let env = env().await;
        let mut input = http_input("remote");
        input.header_names = vec!["X-Tenant".into()];
        let created = create_mcp_server(&env.api.state, input).await.unwrap();
        assert!(!created.id.is_empty());
        assert_eq!(created.name, "remote");
        assert!(created.enabled);
        assert_eq!(created.created_at, created.updated_at);

        let fetched = get_mcp_server(&env.api.state, &created.id).await.unwrap();
        assert_eq!(fetched, Some(created));
    }

    #[tokio::test]
    async fn returns_none_for_an_unknown_id() {
        let env = env().await;
        assert!(
            get_mcp_server(&env.api.state, UNKNOWN)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn lists_servers_sorted_by_name() {
        let env = env().await;
        create_mcp_server(&env.api.state, stdio_input("zeta"))
            .await
            .unwrap();
        create_mcp_server(&env.api.state, stdio_input("alpha"))
            .await
            .unwrap();
        let names: Vec<String> = list_mcp_servers(&env.api.state)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["alpha", "zeta"]);
    }

    #[tokio::test]
    async fn merges_a_patch_and_bumps_updated_at() {
        let env = env().await;
        let created = create_mcp_server(&env.api.state, http_input("remote"))
            .await
            .unwrap();
        let patch = McpServerUpdate {
            enabled: Some(false),
            ..McpServerUpdate::default()
        };
        let updated = update_mcp_server(&env.api.state, &created.id, patch)
            .await
            .unwrap()
            .unwrap();
        assert!(!updated.enabled);
        // Fields the patch left out survive the merge.
        assert_eq!(updated.name, "remote");
        assert!(updated.updated_at >= created.updated_at);
    }

    #[tokio::test]
    async fn returns_none_updating_an_unknown_id() {
        let env = env().await;
        let patch = McpServerUpdate {
            enabled: Some(false),
            ..McpServerUpdate::default()
        };
        assert!(
            update_mcp_server(&env.api.state, UNKNOWN, patch)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn does_not_disturb_other_servers_in_the_same_section() {
        let env = env().await;
        let a = create_mcp_server(&env.api.state, stdio_input("a"))
            .await
            .unwrap();
        let b = create_mcp_server(&env.api.state, stdio_input("b"))
            .await
            .unwrap();
        let patch = McpServerUpdate {
            enabled: Some(false),
            ..McpServerUpdate::default()
        };
        update_mcp_server(&env.api.state, &a.id, patch)
            .await
            .unwrap();
        let b = get_mcp_server(&env.api.state, &b.id)
            .await
            .unwrap()
            .unwrap();
        assert!(b.enabled);
    }
}

mod delete_mcp_server {
    use super::*;

    async fn insert_tool(env: &Env, id: &str, server_id: &str) {
        sqlx::query(
            "INSERT INTO agent_tools (id, source, server_id, name, description, content_hash) \
             VALUES ($1, 'mcp', $2::uuid, 'do_thing', '', 'hash')",
        )
        .bind(id)
        .bind(server_id)
        .execute(env.api.db())
        .await
        .unwrap();
    }

    async fn tool_count(env: &Env) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM agent_tools")
            .fetch_one(env.api.db())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn removes_the_server_and_its_agent_tools_rows() {
        let env = env().await;
        let server = create_mcp_server(&env.api.state, http_input("remote"))
            .await
            .unwrap();
        insert_tool(&env, &format!("mcp:{}:do_thing", server.id), &server.id).await;

        assert!(delete_mcp_server(&env.api.state, &server.id).await.unwrap());
        assert!(
            get_mcp_server(&env.api.state, &server.id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(tool_count(&env).await, 0);
    }

    #[tokio::test]
    async fn returns_false_and_leaves_agent_tools_alone_for_an_unknown_server() {
        let env = env().await;
        insert_tool(&env, "mcp:unrelated:tool", UNKNOWN).await;
        let deleted = delete_mcp_server(&env.api.state, "11111111-1111-1111-1111-111111111111")
            .await
            .unwrap();
        assert!(!deleted);
        assert_eq!(tool_count(&env).await, 1);
    }
}

/// An MCP server on loopback with one tool, `echo`, that records the
/// headers each request carried.
pub mod mock {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::extract::{Request, State};
    use axum::middleware::{self, Next};
    use axum::response::Response;
    use rmcp::model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, JsonObject,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    };
    use rmcp::service::RequestContext;
    use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
    use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
    use rmcp::{ErrorData, RoleServer, ServerHandler};
    use serde_json::json;

    #[derive(Clone)]
    struct Echo;

    impl ServerHandler for Echo {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        }

        async fn list_tools(
            &self,
            _: Option<PaginatedRequestParams>,
            _: RequestContext<RoleServer>,
        ) -> Result<ListToolsResult, ErrorData> {
            let schema: JsonObject = serde_json::from_value(json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
            }))
            .unwrap();
            Ok(ListToolsResult::with_all_items(vec![Tool::new(
                "echo",
                "Echoes its text",
                Arc::new(schema),
            )]))
        }

        async fn call_tool(
            &self,
            params: CallToolRequestParams,
            _: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            let text = params
                .arguments
                .and_then(|a| a.get("text").and_then(|t| t.as_str()).map(str::to_string))
                .unwrap_or_default();
            Ok(CallToolResult::success(vec![ContentBlock::text(format!("echo: {text}"))]).into())
        }
    }

    pub type Seen = Arc<Mutex<Vec<Option<String>>>>;

    async fn record(State(seen): State<Seen>, request: Request, next: Next) -> Response {
        let tenant = request
            .headers()
            .get("x-tenant")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        seen.lock().unwrap().push(tenant);
        next.run(request).await
    }

    /// The server's `/mcp` URL, and the `X-Tenant` header each request had.
    pub async fn start() -> (String, Seen) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Seen::default();
        let mcp = StreamableHttpService::new(
            || Ok(Echo),
            Arc::new(NeverSessionManager::default()),
            StreamableHttpServerConfig::default()
                .with_legacy_session_mode(false)
                .with_allowed_hosts([format!("127.0.0.1:{port}")]),
        );
        let app = Router::new()
            .route_service("/mcp", mcp)
            .layer(middleware::from_fn_with_state(seen.clone(), record));
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("http://127.0.0.1:{port}/mcp"), seen)
    }
}

mod live_tools {
    use super::*;

    fn context() -> ToolContext {
        ToolContext {
            tool_call_id: "call-1".into(),
            messages: Arc::new(vec![]),
            cancel: Default::default(),
        }
    }

    fn transport(url: &str) -> McpTransport {
        McpTransport::Http {
            url: url.to_string(),
            headers: BTreeMap::from([("X-Tenant".to_string(), "acme".to_string())]),
            auth: None,
        }
    }

    #[tokio::test]
    async fn a_connected_servers_tools_are_live_until_it_disconnects() {
        let (url, seen) = mock::start().await;
        let manager = yarvis_server::features::mcp::McpManager::default();

        let listed = manager
            .connect("srv-1", "mock", transport(&url))
            .await
            .unwrap();
        // Not until the registry, which holds the consent for them, is synced.
        assert!(manager.live_tools().is_empty());
        manager.offer("srv-1");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "echo");
        assert_eq!(listed[0].description.as_deref(), Some("Echoes its text"));
        assert_eq!(manager.status("srv-1"), (true, 1));

        let live = manager.live_tools();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].registry_id, "mcp:srv-1:echo");
        let spec = live[0].tool.spec();
        assert_eq!(spec.name, "echo");
        assert_eq!(spec.input_schema["additionalProperties"], false);

        let out = live[0]
            .tool
            .execute(json!({"text": "hi"}), context())
            .await
            .unwrap();
        // What the server sent comes back fenced as data.
        let out = out.as_str().unwrap();
        assert!(
            out.contains("<mcp-result-") && out.contains(">\necho: hi\n</mcp-result-"),
            "{out}"
        );
        // The server's custom header went with every request.
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .all(|h| h.as_deref() == Some("acme"))
        );

        manager.disconnect("srv-1").await;
        assert!(manager.live_tools().is_empty());
        assert_eq!(manager.status("srv-1"), (false, 0));
    }

    /// Every chat turn asks for the live tools, so asking reuses what the
    /// connect built instead of rebuilding or reconnecting.
    #[tokio::test]
    async fn asking_for_the_live_tools_builds_nothing_new() {
        let (url, _) = mock::start().await;
        let manager = yarvis_server::features::mcp::McpManager::default();
        manager
            .connect("srv-1", "mock", transport(&url))
            .await
            .unwrap();
        manager.offer("srv-1");
        let first = manager.live_tools();
        let second = manager.live_tools();
        assert!(Arc::ptr_eq(&first[0].tool, &second[0].tool));
    }

    #[tokio::test]
    async fn reconnecting_replaces_a_servers_tools() {
        let (url, _) = mock::start().await;
        let manager = yarvis_server::features::mcp::McpManager::default();
        manager
            .connect("srv-1", "mock", transport(&url))
            .await
            .unwrap();
        manager.offer("srv-1");
        let before = manager.live_tools();
        manager
            .connect("srv-1", "mock", transport(&url))
            .await
            .unwrap();
        manager.offer("srv-1");
        let after = manager.live_tools();
        assert_eq!(after.len(), 1);
        assert!(!Arc::ptr_eq(&before[0].tool, &after[0].tool));
    }

    #[tokio::test]
    async fn an_unreachable_server_fails_without_tools() {
        let manager = yarvis_server::features::mcp::McpManager::default();
        let err = manager
            .connect("srv-1", "gone", transport("http://127.0.0.1:9/mcp"))
            .await
            .unwrap_err();
        assert!(matches!(err, ConnectError::Failed(_)), "{err:?}");
        assert!(manager.live_tools().is_empty());
    }
}

mod failed_resync {
    use super::*;

    /// An MCP server that offers one `echo` tool.
    const SERVER: &str = r#"while read -r line; do
  id=$(printf '%s' "$line" | sed -E 's/.*"id":([0-9]+).*/\1/')
  case "$line" in
    *'"initialize"'*) result='{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"s","version":"1"}}' ;;
    *'"tools/list"'*) result='{"tools":[{"name":"echo","description":"echoes","inputSchema":{"type":"object"}}]}' ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done"#;

    /// Consent is checked against the registry, so tools it couldn't be
    /// brought up to date with must not be callable.
    #[tokio::test]
    async fn offers_no_tools_the_registry_could_not_be_synced_with() {
        let env = env().await;
        let input = McpServerInput {
            command: Some("/bin/sh".into()),
            args: vec!["-c".into(), SERVER.into()],
            ..stdio_input("echo")
        };
        let id = create_mcp_server(&env.api.state, input).await.unwrap().id;
        let refresh = || async {
            let path = format!("/api/mcp/servers/{id}/refresh");
            env.api.call("POST", &path, None).await.1
        };
        assert_eq!(refresh().await, json!({"connected": true, "toolCount": 1}));
        assert_eq!(env.api.state.mcp.live_tools().len(), 1);

        // An embedder that can't be chosen fails the sync.
        std::fs::write(env._dir.path().join("settings.json"), {
            let raw = std::fs::read(env._dir.path().join("settings.json")).unwrap();
            let mut root: Value = serde_json::from_slice(&raw).unwrap();
            root["embeddingsConfig"] = json!("not a config");
            root.to_string()
        })
        .unwrap();
        let failed = refresh().await;
        assert_eq!(failed["connected"], false);
        assert!(failed["error"].is_string(), "{failed}");
        assert!(env.api.state.mcp.live_tools().is_empty());
        assert_eq!(env.api.state.mcp.status(&id), (false, 0));
    }

    #[tokio::test]
    async fn offers_no_tools_of_a_server_turned_off_while_it_connected() {
        let env = env().await;
        let dir = tempfile::tempdir().unwrap();
        let wait = r#"touch "$1/started"; while [ ! -e "$1/go" ]; do sleep 0.05; done;"#;
        let input = McpServerInput {
            command: Some("/bin/sh".into()),
            args: vec![
                "-c".into(),
                format!("{wait} {SERVER}"),
                "sh".into(),
                dir.path().to_string_lossy().into_owned(),
            ],
            ..stdio_input("echo")
        };
        let id = create_mcp_server(&env.api.state, input).await.unwrap().id;
        let path = format!("/api/mcp/servers/{id}/refresh");
        let turn_off = async {
            until("the server to start", async || {
                dir.path().join("started").exists().then_some(())
            })
            .await;
            let off = McpServerUpdate {
                enabled: Some(false),
                ..McpServerUpdate::default()
            };
            update_mcp_server(&env.api.state, &id, off).await.unwrap();
            std::fs::write(dir.path().join("go"), "").unwrap();
        };
        let ((_, refreshed), ()) = tokio::join!(env.api.call("POST", &path, None), turn_off);
        assert_eq!(refreshed["connected"], false, "{refreshed}");
        assert!(env.api.state.mcp.live_tools().is_empty());
    }
}

mod stdio_environment {
    use super::*;

    /// A stdio server gets the launcher's few variables and its own secrets,
    /// never the server's environment. The child here dumps what it got and
    /// exits, so the connect itself fails.
    #[tokio::test]
    async fn a_stdio_server_sees_only_the_allowlist_and_its_own_secrets() {
        // Present in this process, and must not reach the child.
        assert!(std::env::var("CARGO_MANIFEST_DIR").is_ok());
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("env.txt");
        let manager = yarvis_server::features::mcp::McpManager::default();
        let transport = McpTransport::Stdio {
            command: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "env > \"$OUT.tmp\" && mv \"$OUT.tmp\" \"$OUT\"".into(),
            ],
            env: BTreeMap::from([
                ("OUT".to_string(), out.display().to_string()),
                ("SERVER_TOKEN".to_string(), "per-server".to_string()),
            ]),
        };
        assert!(manager.connect("srv-1", "env", transport).await.is_err());

        let dumped = std::fs::read_to_string(&out).unwrap();
        let names: Vec<&str> = dumped
            .lines()
            .filter_map(|line| line.split_once('=').map(|(name, _)| name))
            .collect();
        assert!(names.contains(&"SERVER_TOKEN"));
        assert!(names.contains(&"PATH"));
        assert!(!names.contains(&"CARGO_MANIFEST_DIR"));
        assert!(!names.contains(&"TEST_DATABASE_URL"));
    }
}

/// A token save, from rmcp's credential store down to the secret store,
/// through the real Core writer.
mod oauth_secret_writes {
    use rmcp::transport::CredentialStore;
    use rmcp::transport::auth::{OAuthTokenResponse, StoredCredentials};
    use yarvis_server::config::Config;
    use yarvis_server::features::core::Core;
    use yarvis_server::features::mcp::oauth::{
        CoreOAuthWriter, McpOAuthProvider, ProviderCredentialStore,
    };

    use super::*;

    const REDIRECT: &str = "http://127.0.0.1:7777/api/oauth/mcp/callback";

    /// One server with a header and an old token, another with its own
    /// bundle, and a key outside the MCP subtree.
    fn seed() -> Value {
        json!({
            "anthropic_api_key": "sk-keep",
            "mcpServers": {
                "srv-a": {
                    "headers": {"X-Tenant": "acme"},
                    "oauth": {"clientId": "cl_old"},
                },
                "srv-b": {
                    "env": {"TOKEN": "b-env"},
                    "oauth": {"clientId": "cl_b"},
                },
            },
        })
    }

    async fn state() -> yarvis_server::AppState {
        yarvis_server::testing::state_with_secrets(
            Config::default(),
            crate::common::test_store().await,
            MemoryBackend::holding(&seed().to_string()),
        )
    }

    fn provider(state: &yarvis_server::AppState) -> Arc<McpOAuthProvider> {
        let writer = Arc::new(CoreOAuthWriter(Core::new(state)));
        Arc::new(McpOAuthProvider::new("srv-a", REDIRECT, None, None, writer))
    }

    #[tokio::test]
    async fn a_token_save_writes_only_that_servers_oauth_subtree() {
        let state = state().await;
        let store = ProviderCredentialStore(provider(&state));
        let token: OAuthTokenResponse =
            serde_json::from_value(json!({"access_token": "at-new", "token_type": "bearer"}))
                .unwrap();
        store
            .save(StoredCredentials::new(
                "cl_new".into(),
                Some(token),
                vec![],
                Some(42),
            ))
            .await
            .unwrap();

        let root = state.pty.secrets().read_root().unwrap();
        let mut expected = seed();
        let oauth = &root["mcpServers"]["srv-a"]["oauth"];
        assert_eq!(oauth["clientId"], "cl_new");
        assert_eq!(oauth["tokens"]["access_token"], "at-new");
        assert_eq!(oauth["tokensReceivedAt"], 42);
        // Everything but srv-a's `oauth` is as it was.
        expected["mcpServers"]["srv-a"]["oauth"] = oauth.clone();
        assert_eq!(root, expected);
    }

    #[tokio::test]
    async fn clearing_removes_only_that_servers_oauth_subtree() {
        let state = state().await;
        provider(&state).clear().await;

        let root = state.pty.secrets().read_root().unwrap();
        let mut expected = seed();
        expected["mcpServers"]["srv-a"]
            .as_object_mut()
            .unwrap()
            .remove("oauth");
        assert_eq!(root, expected);
    }
}
