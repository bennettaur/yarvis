use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use yarvis_llm::catalog::{ModelCapability, ModelInfo};
use yarvis_llm::registry::CustomProviderApiKind;
use yarvis_server::custom_providers::set_custom_provider_secret;
use yarvis_server::features::custom_providers::*;
use yarvis_server::secret_blob::{SecretBlob, Store as SecretStore};
use yarvis_server::secret_store::memory::MemoryBackend;
use yarvis_server::settings::{SectionUpdate, SettingsStore};

use crate::common::features::Api;

fn temp_store() -> (tempfile::TempDir, SettingsStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SettingsStore::new(dir.path().join("settings.json"));
    (dir, store)
}

fn chat(id: &str) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        capabilities: vec![ModelCapability::Chat],
        compact_at_tokens: None,
    }
}

fn input() -> CustomProviderInput {
    CustomProviderInput {
        name: "litellm".into(),
        base_url: "https://litellm.example.com/v1".into(),
        api_kind: CustomProviderApiKind::Openai,
        models: vec![chat("gpt-4o")],
        header_names: vec!["X-Tenant".into()],
    }
}

fn named(name: &str) -> CustomProviderInput {
    CustomProviderInput {
        name: name.into(),
        ..input()
    }
}

fn put_section(store: &SettingsStore, section: Value) {
    store
        .with_section("customProviders", |_: Option<Value>| {
            (SectionUpdate::Save(section), ())
        })
        .unwrap();
}

fn models_json(row: &CustomProviderRow) -> Value {
    serde_json::to_value(&row.models).unwrap()
}

mod service {
    use super::*;

    #[tokio::test]
    async fn lists_an_empty_array_initially() {
        let (_dir, store) = temp_store();
        assert!(list_custom_providers(&store).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn lists_providers_sorted_by_name() {
        let (_dir, store) = temp_store();
        for name in ["zeta", "alpha", "mike"] {
            create_custom_provider(&store, named(name)).await.unwrap();
        }
        let names: Vec<_> = list_custom_providers(&store)
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.name)
            .collect();
        assert_eq!(names, ["alpha", "mike", "zeta"]);
    }

    #[tokio::test]
    async fn creates_a_provider_with_a_generated_id_and_timestamps() {
        let (_dir, store) = temp_store();
        let row = create_custom_provider(&store, input()).await.unwrap();
        assert!(!row.id.is_empty());
        assert_eq!(row.name, "litellm");
        assert_eq!(row.created_at, row.updated_at);
        assert!(yarvis_db::Timestamp::parse(&row.created_at).is_some());
    }

    #[tokio::test]
    async fn gets_a_provider_by_id() {
        let (_dir, store) = temp_store();
        let row = create_custom_provider(&store, input()).await.unwrap();
        assert_eq!(
            get_custom_provider(&store, &row.id).await.unwrap(),
            Some(row)
        );
    }

    #[tokio::test]
    async fn reads_a_provider_saved_with_bare_model_ids_as_chat_models() {
        let (_dir, store) = temp_store();
        put_section(
            &store,
            json!({ "legacy": {
                "id": "legacy", "name": "litellm", "baseUrl": "https://litellm.example.com/v1",
                "apiKind": "openai", "headerNames": ["X-Tenant"], "models": ["gpt-4o"],
                "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z",
            }}),
        );
        let row = get_custom_provider(&store, "legacy")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            models_json(&row),
            json!([{ "id": "gpt-4o", "capabilities": ["chat"] }])
        );
        // An update that leaves the models alone still writes them back tagged.
        let patch = CustomProviderUpdate {
            name: Some("renamed".into()),
            ..Default::default()
        };
        let updated = update_custom_provider(&store, "legacy", patch)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            models_json(&updated),
            json!([{ "id": "gpt-4o", "capabilities": ["chat"] }])
        );
    }

    #[tokio::test]
    async fn drops_unknown_tags_and_skips_entries_it_cant_read_rather_than_failing_the_section() {
        let (_dir, store) = temp_store();
        put_section(
            &store,
            json!({ "edited": {
                "id": "edited", "name": "litellm", "baseUrl": "https://litellm.example.com/v1",
                "apiKind": "openai", "headerNames": [],
                "models": [
                    { "id": "gpt-4o", "capabilities": ["chat", "telepathy"] },
                    { "id": "no-tags" },
                    { "capabilities": ["chat"] },
                    null,
                ],
                "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z",
            }}),
        );
        let rows = list_custom_providers(&store).await.unwrap();
        assert_eq!(
            models_json(&rows[0]),
            json!([
                { "id": "gpt-4o", "capabilities": ["chat"] },
                { "id": "no-tags", "capabilities": [] },
            ])
        );
    }

    #[tokio::test]
    async fn returns_none_getting_an_unknown_id() {
        let (_dir, store) = temp_store();
        assert_eq!(
            get_custom_provider(&store, "does-not-exist").await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn update_merges_the_patch_and_bumps_updated_at() {
        let (_dir, store) = temp_store();
        let row = create_custom_provider(&store, input()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        let patch = CustomProviderUpdate {
            models: Some(vec![chat("gpt-4o-mini")]),
            ..Default::default()
        };
        let updated = update_custom_provider(&store, &row.id, patch)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.models, [chat("gpt-4o-mini")]);
        assert_eq!(updated.name, row.name);
        assert_eq!(updated.created_at, row.created_at);
        assert_ne!(updated.updated_at, row.created_at);
    }

    #[tokio::test]
    async fn returns_none_updating_an_unknown_id() {
        let (_dir, store) = temp_store();
        let patch = CustomProviderUpdate {
            name: Some("x".into()),
            ..Default::default()
        };
        assert_eq!(
            update_custom_provider(&store, "does-not-exist", patch)
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn deletes_a_provider_returning_true_then_false_for_the_same_id() {
        let (_dir, store) = temp_store();
        let row = create_custom_provider(&store, input()).await.unwrap();
        assert!(delete_custom_provider(&store, &row.id).await.unwrap());
        assert!(!delete_custom_provider(&store, &row.id).await.unwrap());
        assert_eq!(get_custom_provider(&store, &row.id).await.unwrap(), None);
    }

    fn write_hand_edited(store: &SettingsStore, models: Value) {
        std::fs::write(
            store.path(),
            json!({ "customProviders": { "p": {
                "id": "p", "name": "litellm", "baseUrl": "https://litellm.example.com/v1",
                "apiKind": "openai", "headerNames": ["X-Tenant"],
                "createdAt": "x", "updatedAt": "x", "models": models,
            }}})
            .to_string(),
        )
        .unwrap();
    }

    fn hand_edited_models() -> Value {
        json!(["gpt-4o", { "id": "gemini-4-argon", "capabilities": ["chat"] }, { "name": "x" }, 7])
    }

    fn read_back() -> Value {
        json!([
            { "id": "gpt-4o", "capabilities": ["chat"] },
            { "id": "gemini-4-argon", "capabilities": ["chat"] },
        ])
    }

    #[tokio::test]
    async fn keeps_a_hand_edited_model_object_tags_and_all_and_drops_what_it_cant_read() {
        let (_dir, store) = temp_store();
        write_hand_edited(&store, hand_edited_models());
        let row = get_custom_provider(&store, "p").await.unwrap().unwrap();
        assert_eq!(models_json(&row), read_back());
        let rows = list_custom_providers(&store).await.unwrap();
        assert_eq!(models_json(&rows[0]), read_back());
    }

    #[tokio::test]
    async fn reads_a_hand_edited_models_value_that_isnt_a_list_as_no_models() {
        let (_dir, store) = temp_store();
        write_hand_edited(&store, json!("gpt-4o"));
        let row = get_custom_provider(&store, "p").await.unwrap().unwrap();
        assert!(row.models.is_empty());
    }

    #[tokio::test]
    async fn saves_the_read_models_when_an_update_leaves_hand_edited_models_alone() {
        let (_dir, store) = temp_store();
        write_hand_edited(&store, hand_edited_models());
        let patch = CustomProviderUpdate {
            name: Some("renamed".into()),
            ..Default::default()
        };
        let updated = update_custom_provider(&store, "p", patch)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(models_json(&updated), read_back());
        let row = get_custom_provider(&store, "p").await.unwrap().unwrap();
        assert_eq!(models_json(&row), read_back());
    }

    /// A key this build doesn't model rides along, on the row it belongs to and
    /// on the other rows a write touches.
    #[tokio::test]
    async fn keeps_keys_it_doesnt_model_through_a_write() {
        let (_dir, store) = temp_store();
        put_section(
            &store,
            json!({
                "a": { "id": "a", "name": "a", "baseUrl": "https://a.example.com", "apiKind": "future-kind",
                       "headerNames": [], "createdAt": "x", "updatedAt": "x", "color": "teal",
                       "models": [{ "id": "m", "capabilities": ["chat", "telepathy"] }] },
            }),
        );
        create_custom_provider(&store, named("b")).await.unwrap();
        let on_disk: Value =
            serde_json::from_str(&std::fs::read_to_string(store.path()).unwrap()).unwrap();
        let a = &on_disk["customProviders"]["a"];
        assert_eq!(a["color"], "teal");
        assert_eq!(a["apiKind"], "future-kind");
        // Untouched rows keep a tag only a newer build knows.
        assert_eq!(a["models"][0]["capabilities"], json!(["chat", "telepathy"]));

        let patch = CustomProviderUpdate {
            name: Some("renamed".into()),
            ..Default::default()
        };
        let updated = update_custom_provider(&store, "a", patch)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(updated.extra["color"], "teal");
        assert_eq!(serde_json::to_value(&updated).unwrap()["color"], "teal");
    }
}

/// An app on a fresh schema whose settings file and secrets store are its own.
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
    Env { api, _dir: dir }
}

impl Env {
    async fn create(&self, body: Value) -> (StatusCode, Value) {
        self.api
            .call("POST", "/api/custom-providers", Some(body))
            .await
    }
}

fn valid() -> Value {
    json!({ "name": "litellm", "baseUrl": "https://litellm.example.com/v1", "apiKind": "openai" })
}

fn with(mut base: Value, key: &str, value: Value) -> Value {
    base[key] = value;
    base
}

mod routes {
    use super::*;

    #[tokio::test]
    async fn creates_lists_and_updates_a_provider() {
        let env = env().await;
        let (status, created) = env
            .create(json!({
                "name": "litellm", "baseUrl": "https://litellm.example.com/v1", "apiKind": "openai",
                "models": ["gpt-4o"], "headerNames": ["X-Tenant"],
            }))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(created["name"], "litellm");
        let id = created["id"].as_str().unwrap();

        let (status, rows) = env.api.get("/api/custom-providers").await;
        assert_eq!(status, StatusCode::OK);
        assert!(rows.as_array().unwrap().iter().any(|r| r["id"] == id));

        let (status, updated) = env
            .api
            .call(
                "PATCH",
                &format!("/api/custom-providers/{id}"),
                Some(json!({ "models": ["gpt-4o-mini"] })),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        // A bare id is still accepted and reads back as a chat model.
        assert_eq!(
            updated["models"],
            json!([{ "id": "gpt-4o-mini", "capabilities": ["chat"] }])
        );
    }

    #[tokio::test]
    async fn rejects_invalid_input() {
        let env = env().await;
        let (status, _) = env
            .create(json!({ "name": "x", "baseUrl": "not-a-url", "apiKind": "openai" }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn accepts_a_loopback_base_url_for_a_local_provider() {
        let env = env().await;
        let body = json!({ "name": "ollama", "baseUrl": "http://localhost:11434/v1", "apiKind": "openai-chat" });
        assert_eq!(env.create(body).await.0, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn accepts_an_ollama_kind_provider_at_the_server_root() {
        let env = env().await;
        let body = json!({ "name": "ollama native", "baseUrl": "http://localhost:11434", "apiKind": "ollama" });
        assert_eq!(env.create(body).await.0, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn accepts_a_systemone_kind_provider() {
        let env = env().await;
        let body = json!({ "name": "system one", "baseUrl": "http://localhost:11434", "apiKind": "systemone" });
        assert_eq!(env.create(body).await.0, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn still_rejects_non_loopback_private_base_urls() {
        let env = env().await;
        let body = json!({ "name": "lan", "baseUrl": "http://192.168.1.10:11434/v1", "apiKind": "openai-chat" });
        assert_eq!(env.create(body).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn deletes_a_provider() {
        let env = env().await;
        let (_, created) = env
            .create(json!({
                "name": "doomed", "baseUrl": "https://example.com", "apiKind": "anthropic",
                "models": [], "headerNames": [],
            }))
            .await;
        let path = format!("/api/custom-providers/{}", created["id"].as_str().unwrap());
        let (status, body) = env.api.call("DELETE", &path, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(body, Value::Null);
        assert_eq!(env.api.get(&path).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn requires_authentication() {
        let env = env().await;
        let (status, _) = env
            .api
            .call_as(None, "GET", "/api/custom-providers", None)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn gets_one_provider_by_id() {
        let env = env().await;
        let (_, created) = env.create(valid()).await;
        let (status, row) = env
            .api
            .get(&format!(
                "/api/custom-providers/{}",
                created["id"].as_str().unwrap()
            ))
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row, created);
        assert_eq!(created["models"], json!([]));
        assert_eq!(created["headerNames"], json!([]));
    }

    #[tokio::test]
    async fn answers_404_updating_or_deleting_an_unknown_provider() {
        let env = env().await;
        let (status, body) = env
            .api
            .call(
                "PATCH",
                "/api/custom-providers/missing",
                Some(json!({ "name": "x" })),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(body, json!({ "error": "not found" }));
        let (status, _) = env
            .api
            .call("DELETE", "/api/custom-providers/missing", None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn validates_a_patch_before_looking_the_provider_up() {
        let env = env().await;
        let (status, _) = env
            .api
            .call(
                "PATCH",
                "/api/custom-providers/missing",
                Some(json!({ "baseUrl": "http://10.0.0.1/v1" })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rejects_a_patch_that_nulls_a_field_or_empties_the_name() {
        let env = env().await;
        let (_, created) = env.create(valid()).await;
        let path = format!("/api/custom-providers/{}", created["id"].as_str().unwrap());
        for body in [
            json!({ "name": null }),
            json!({ "name": "" }),
            json!({ "models": null }),
            json!({ "apiKind": "grpc" }),
        ] {
            let (status, _) = env.api.call("PATCH", &path, Some(body.clone())).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
    }

    #[tokio::test]
    async fn rejects_a_body_that_isnt_json_or_a_null_list_on_create() {
        let env = env().await;
        let (status, _) = env
            .api
            .call_raw("POST", "/api/custom-providers", "{not json")
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        for body in [
            with(valid(), "models", Value::Null),
            with(valid(), "headerNames", Value::Null),
            with(valid(), "name", json!("")),
            with(valid(), "name", json!("line\nbreak")),
            with(valid(), "name", json!("tab\there")),
        ] {
            assert_eq!(
                env.create(body.clone()).await.0,
                StatusCode::BAD_REQUEST,
                "{body}"
            );
        }
    }

    /// A section this build can't read answers 500 and is never saved over.
    #[tokio::test]
    async fn answers_500_for_a_malformed_section_and_leaves_the_file_alone() {
        let env = env().await;
        let path = env.api.state.settings.path().to_path_buf();
        let original = r#"{"customProviders":{"p":5},"other":true}"#;
        std::fs::write(&path, original).unwrap();
        let (status, body) = env.api.get("/api/custom-providers").await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(body, json!({ "error": "internal error" }));
        assert_eq!(
            env.api.get("/api/custom-providers/p").await.0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            env.create(valid()).await.0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        let (status, _) = env
            .api
            .call("DELETE", "/api/custom-providers/p", None)
            .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }

    #[tokio::test]
    async fn refuses_reserved_and_malformed_header_names() {
        let env = env().await;
        for name in [
            "Authorization",
            "cookie",
            "HOST",
            "Transfer-Encoding",
            "bad name",
            "",
            &"x".repeat(65),
        ] {
            let body = with(valid(), "headerNames", json!([name]));
            assert_eq!(env.create(body).await.0, StatusCode::BAD_REQUEST, "{name}");
        }
        let body = with(valid(), "headerNames", json!(["X-Tenant_1.v2~"]));
        assert_eq!(env.create(body).await.0, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn trims_model_ids_and_refuses_ones_with_spaces_control_characters_or_unknown_tags() {
        let env = env().await;
        let (status, created) = env
            .create(with(
                valid(),
                "models",
                json!(["  gpt-4o  ", { "id": " o3 ", "capabilities": ["chat", "chat"] }]),
            ))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(
            created["models"],
            json!([
                { "id": "gpt-4o", "capabilities": ["chat"] },
                { "id": "o3", "capabilities": ["chat", "chat"] },
            ])
        );
        for models in [
            json!(["gpt 4o"]),
            json!(["gpt\u{7}"]),
            json!(["   "]),
            json!(["x".repeat(257)]),
            json!([{ "id": "m", "capabilities": ["telepathy"] }]),
            json!([{ "id": "m" }]),
            json!([7]),
        ] {
            let body = with(valid(), "models", models.clone());
            assert_eq!(
                env.create(body).await.0,
                StatusCode::BAD_REQUEST,
                "{models}"
            );
        }
    }

    #[tokio::test]
    async fn drops_extra_keys_from_a_model_object() {
        let env = env().await;
        let (_, created) = env
            .create(with(
                valid(),
                "models",
                json!([{ "id": "m", "capabilities": ["chat"], "compactAtTokens": 50_000 }]),
            ))
            .await;
        assert_eq!(
            created["models"],
            json!([{ "id": "m", "capabilities": ["chat"] }])
        );
    }

    #[tokio::test]
    async fn refuses_base_urls_the_ssrf_guard_refuses() {
        let env = env().await;
        for base_url in [
            "file:///etc/passwd".to_string(),
            "http://user:pw@example.com/v1".into(),
            "http://169.254.169.254/latest".into(),
            "http://[fd00::1]/v1".into(),
            "http://printer.local/v1".into(),
            format!("https://example.com/{}", "a".repeat(2048)),
        ] {
            let body = with(valid(), "baseUrl", json!(base_url));
            assert_eq!(
                env.create(body).await.0,
                StatusCode::BAD_REQUEST,
                "{base_url}"
            );
        }
        let body = with(valid(), "baseUrl", json!("http://[::1]:11434"));
        assert_eq!(env.create(body).await.0, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn rejects_a_model_with_no_capabilities() {
        let env = env().await;
        let body = with(
            valid(),
            "models",
            json!([{ "id": "gpt-4o", "capabilities": [] }]),
        );
        assert_eq!(env.create(body).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn saves_capability_tags_per_model() {
        let env = env().await;
        let models = json!([
            { "id": "bedrock-claude-opus-5-5", "capabilities": ["chat", "vision", "reasoning"] },
            { "id": "whisper-1", "capabilities": ["stt"] },
        ]);
        let (status, created) = env.create(with(valid(), "models", models.clone())).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(created["models"], models);
    }
}

mod connection_tests {
    use super::*;

    const API_KEY: &str = "sk-test-0123456789abcdef";
    const TENANT: &str = "tenant-secret-value";

    /// One request the fake proxy received.
    #[derive(Clone, Debug)]
    struct Seen {
        path: String,
        headers: HeaderMap,
        /// `Null` when the request wasn't JSON.
        body: Value,
        raw: Vec<u8>,
    }

    type Reply = Arc<dyn Fn(&Seen, usize) -> Response + Send + Sync>;

    struct Proxy {
        addr: SocketAddr,
        seen: Arc<Mutex<Vec<Seen>>>,
    }

    impl Proxy {
        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    /// A fake proxy on loopback. `reply` gets each request and how many came
    /// before it.
    async fn serve(reply: impl Fn(&Seen, usize) -> Response + Send + Sync + 'static) -> Proxy {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let reply: Reply = Arc::new(reply);
        let log = seen.clone();
        let router = axum::Router::new().fallback(move |request: Request| {
            let (log, reply) = (log.clone(), reply.clone());
            async move {
                let (parts, body) = request.into_parts();
                let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
                let seen = Seen {
                    path: parts.uri.path().to_string(),
                    headers: parts.headers,
                    body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
                    raw: bytes.to_vec(),
                };
                let count = {
                    let mut log = log.lock().unwrap();
                    log.push(seen.clone());
                    log.len() - 1
                };
                reply(&seen, count)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Proxy { addr, seen }
    }

    /// Saves a provider at `proxy` with no credentials.
    async fn saved_at(
        env: &Env,
        proxy: &Proxy,
        api_kind: &str,
        path: &str,
        models: Value,
    ) -> String {
        let (status, created) = env
            .create(json!({
                "name": "fake",
                "baseUrl": format!("http://{}{path}", proxy.addr),
                "apiKind": api_kind,
                "models": models,
            }))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        created["id"].as_str().unwrap().to_string()
    }

    /// Saves a provider at `proxy` with `API_KEY` and an `X-Tenant` header.
    async fn provider_at(
        env: &Env,
        proxy: &Proxy,
        api_kind: &str,
        path: &str,
        models: Value,
    ) -> String {
        let id = saved_at(env, proxy, api_kind, path, models).await;
        let blob = &env.api.state.secrets;
        set_custom_provider_secret(blob, id.clone(), "apiKey".into(), API_KEY.into()).unwrap();
        set_custom_provider_secret(blob, id.clone(), "header:X-Tenant".into(), TENANT.into())
            .unwrap();
        id
    }

    async fn openai_provider(env: &Env, proxy: &Proxy) -> String {
        provider_at(env, proxy, "openai", "/v1", json!(["m1"])).await
    }

    async fn test(env: &Env, id: &str) -> Value {
        let (status, body) = env
            .api
            .call("POST", &format!("/api/custom-providers/{id}/test"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        body
    }

    async fn test_model(env: &Env, id: &str, body: Value) -> (StatusCode, Value) {
        env.api
            .call(
                "POST",
                &format!("/api/custom-providers/{id}/test-model"),
                Some(body),
            )
            .await
    }

    /// The result of the one check a model test ran.
    fn only_check<'a>(body: &'a Value, check: &str) -> &'a Value {
        let checks = body["checks"].as_array().unwrap();
        assert_eq!(checks.len(), 1, "{body}");
        assert_eq!(checks[0]["check"], check);
        &checks[0]
    }

    /// Tests `m1`, tagged `capabilities`, on a proxy speaking `api_kind`.
    async fn test_tagged(
        env: &Env,
        proxy: &Proxy,
        api_kind: &str,
        capabilities: Value,
    ) -> (StatusCode, Value) {
        let path = match api_kind {
            "ollama" | "systemone" => "",
            _ => "/v1",
        };
        let models = json!([{ "id": "m1", "capabilities": capabilities }]);
        let id = provider_at(env, proxy, api_kind, path, models).await;
        test_model(env, &id, json!({ "model": "m1" })).await
    }

    fn paths(proxy: &Proxy) -> Vec<String> {
        proxy.seen().into_iter().map(|s| s.path).collect()
    }

    fn json_reply(value: Value) -> Response {
        Json(value).into_response()
    }

    fn redirect(status: StatusCode, location: &str) -> Response {
        (status, [(header::LOCATION, location.to_string())]).into_response()
    }

    fn responses_reply(text: &str) -> Response {
        json_reply(json!({
            "id": "resp_1", "created_at": 0, "model": "m1", "object": "response", "status": "completed",
            "output": [{
                "type": "message", "id": "msg_1", "role": "assistant", "status": "completed",
                "content": [{ "type": "output_text", "text": text, "annotations": [] }],
            }],
            "usage": { "input_tokens": 1, "output_tokens": 1, "total_tokens": 2 },
        }))
    }

    fn header<'a>(seen: &'a Seen, name: &str) -> Option<&'a str> {
        seen.headers.get(name).and_then(|v| v.to_str().ok())
    }

    #[tokio::test]
    async fn lists_the_proxys_models_using_the_saved_credentials() {
        let env = env().await;
        let proxy =
            serve(|_, _| json_reply(json!({ "data": [{ "id": "m1" }, { "id": "m2" }] }))).await;
        let id = openai_provider(&env, &proxy).await;
        let body = test(&env, &id).await;
        assert_eq!(body["ok"], true);
        assert_eq!(body["models"], json!(["m1", "m2"]));
        let seen = proxy.seen();
        assert_eq!(
            header(&seen[0], "authorization"),
            Some(&*format!("Bearer {API_KEY}"))
        );
        assert_eq!(header(&seen[0], "x-tenant"), Some(TENANT));
    }

    #[tokio::test]
    async fn sends_an_anthropic_kind_providers_key_as_x_api_key() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({ "data": [{ "id": "claude-x" }] }))).await;
        let id = provider_at(&env, &proxy, "anthropic", "/v1", json!(["m1"])).await;
        let body = test(&env, &id).await;
        assert_eq!(body["models"], json!(["claude-x"]));
        let seen = proxy.seen();
        assert_eq!(header(&seen[0], "x-api-key"), Some(API_KEY));
        assert_eq!(header(&seen[0], "authorization"), None);
    }

    #[tokio::test]
    async fn reports_a_refused_model_list_as_a_failed_test_with_the_status() {
        let env = env().await;
        let proxy = serve(|_, _| {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "bad key" })),
            )
                .into_response()
        })
        .await;
        let id = openai_provider(&env, &proxy).await;
        let body = test(&env, &id).await;
        assert_eq!(body["ok"], false);
        assert!(body["error"].as_str().unwrap().contains("401"), "{body}");
        assert!(
            body["detail"].as_str().unwrap().contains("bad key"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn sends_a_model_one_prompt_through_the_chat_path() {
        let env = env().await;
        let proxy = serve(|_, _| responses_reply(" OK ")).await;
        let id = openai_provider(&env, &proxy).await;
        let (status, body) = test_model(&env, &id, json!({ "model": "m1" })).await;
        assert_eq!(status, StatusCode::OK);
        let check = only_check(&body, "chat");
        assert_eq!(check["ok"], true, "{body}");
        assert_eq!(check["reply"], "OK");
    }

    #[tokio::test]
    async fn reports_a_model_the_proxy_rejects_as_a_failed_test() {
        let env = env().await;
        let proxy = serve(|_, _| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": { "message": "model not found" } })),
            )
                .into_response()
        })
        .await;
        let id = openai_provider(&env, &proxy).await;
        let (_, body) = test_model(&env, &id, json!({ "model": "nope" })).await;
        let body = only_check(&body, "chat");
        assert_eq!(body["ok"], false);
        assert!(
            body["error"].as_str().unwrap().contains("model not found"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn lists_an_ollama_servers_models_from_api_tags_at_the_server_root() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({ "models": [{ "name": "llama3.2" }] }))).await;
        let id = provider_at(&env, &proxy, "ollama", "", json!(["m1"])).await;
        let body = test(&env, &id).await;
        let paths: Vec<_> = proxy.seen().into_iter().map(|s| s.path).collect();
        assert_eq!(paths, ["/api/tags"]);
        assert_eq!(body["models"], json!(["llama3.2"]));
    }

    #[tokio::test]
    async fn refuses_to_follow_a_redirect_to_another_host_so_the_credentials_stay_put() {
        let env = env().await;
        let elsewhere = serve(|_, _| json_reply(json!({ "data": [] }))).await;
        let target = format!("http://{}/v1/models", elsewhere.addr);
        let proxy = serve(move |_, _| redirect(StatusCode::FOUND, &target)).await;
        let id = openai_provider(&env, &proxy).await;
        let body = test(&env, &id).await;
        assert_eq!(body["ok"], false);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("refused a redirect to another origin"),
            "{body}"
        );
        assert!(elsewhere.seen().is_empty());
    }

    #[tokio::test]
    async fn follows_a_redirect_on_the_same_origin_keeping_the_credentials() {
        let env = env().await;
        let proxy = serve(|seen, _| {
            if seen.path == "/v1/models" {
                redirect(StatusCode::TEMPORARY_REDIRECT, "/v2/models")
            } else {
                json_reply(json!({ "data": [{ "id": "moved" }] }))
            }
        })
        .await;
        let id = openai_provider(&env, &proxy).await;
        let body = test(&env, &id).await;
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(body["models"], json!(["moved"]));
        let bearer = format!("Bearer {API_KEY}");
        let seen: Vec<_> = proxy
            .seen()
            .iter()
            .map(|s| {
                (
                    s.path.clone(),
                    header(s, "authorization").map(str::to_string),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("/v1/models".to_string(), Some(bearer.clone())),
                ("/v2/models".to_string(), Some(bearer)),
            ]
        );
    }

    #[tokio::test]
    async fn gives_up_after_five_redirects() {
        let env = env().await;
        let proxy =
            serve(|_, count| redirect(StatusCode::FOUND, &format!("/v1/models?n={}", count + 1)))
                .await;
        let id = openai_provider(&env, &proxy).await;
        let body = test(&env, &id).await;
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], "too many redirects");
        assert_eq!(proxy.seen().len(), 6);
    }

    #[tokio::test]
    async fn reports_a_redirect_with_no_location() {
        let env = env().await;
        let proxy = serve(|_, _| (StatusCode::FOUND, "moved").into_response()).await;
        let id = openai_provider(&env, &proxy).await;
        let body = test(&env, &id).await;
        assert_eq!(body["ok"], false);
        assert_eq!(
            body["error"],
            "The provider redirected without saying where (status 302)"
        );
        assert!(
            body["detail"].as_str().unwrap().contains("body=moved"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn asks_for_the_model_list_once_at_the_base_url_without_its_trailing_slashes() {
        let env = env().await;
        let proxy = serve(|_, _| {
            json_reply(
                json!({ "data": [{ "id": "m1" }, { "id": "" }, { "name": "m2" }, { "id": 7 }] }),
            )
        })
        .await;
        let id = provider_at(&env, &proxy, "openai", "/v1//", json!(["m1"])).await;
        let body = test(&env, &id).await;
        let paths: Vec<_> = proxy.seen().into_iter().map(|s| s.path).collect();
        assert_eq!(paths, ["/v1/models"]);
        assert_eq!(body["models"], json!(["m1", "m2"]));
    }

    /// Edits the saved row the way a hand edit of `settings.json` would.
    fn edit_row(env: &Env, id: &str, key: &str, value: Value) {
        let id = id.to_string();
        let key = key.to_string();
        env.api
            .state
            .settings
            .with_section("customProviders", move |current: Option<Value>| {
                let mut section = current.unwrap();
                section[&id][&key] = value;
                (SectionUpdate::Save(section), ())
            })
            .unwrap();
    }

    #[tokio::test]
    async fn refuses_a_hand_edited_base_url_the_ssrf_guard_refuses_sending_nothing() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({ "data": [] }))).await;
        let id = openai_provider(&env, &proxy).await;
        edit_row(&env, &id, "baseUrl", json!("http://169.254.169.254/v1"));
        let body = test(&env, &id).await;
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], "refusing to reach a private address");
        let (_, body) = test_model(&env, &id, json!({ "model": "m1" })).await;
        let body = only_check(&body, "chat");
        assert_eq!(body["ok"], false);
        assert_eq!(body["error"], "refusing to reach a private address");
        assert!(proxy.seen().is_empty());
    }

    #[tokio::test]
    async fn sends_no_auth_when_no_key_is_saved() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({ "data": [{ "id": "m1" }] }))).await;
        let id = saved_at(&env, &proxy, "openai", "/v1", json!(["m1"])).await;
        assert_eq!(test(&env, &id).await["ok"], true);
        let seen = proxy.seen();
        assert_eq!(header(&seen[0], "authorization"), None);
        assert_eq!(header(&seen[0], "x-tenant"), None);
    }

    #[tokio::test]
    async fn reads_a_malformed_secrets_entry_as_no_credentials() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({ "data": [{ "id": "m1" }] }))).await;
        let id = saved_at(&env, &proxy, "openai", "/v1", json!(["m1"])).await;
        let entry = id.clone();
        env.api
            .state
            .secrets
            .update_subtree("customProviders", move |providers| {
                providers[&entry] = json!("oops");
                Ok(true)
            })
            .unwrap();
        let (status, body) = env
            .api
            .call("POST", &format!("/api/custom-providers/{id}/test"), None)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["ok"], true, "{body}");
        assert_eq!(header(&proxy.seen()[0], "authorization"), None);
    }

    #[tokio::test]
    async fn skips_a_saved_header_whose_name_isnt_allowed() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({ "data": [{ "id": "m1" }] }))).await;
        let id = saved_at(&env, &proxy, "openai", "/v1", json!(["m1"])).await;
        let entry = id.clone();
        // Written past the store's own check, as a hand edit would be.
        env.api
            .state
            .secrets
            .update_subtree("customProviders", move |providers| {
                providers[&entry] =
                    json!({ "headers": { "Host": "evil.example", "X-Ok": "fine-value" } });
                Ok(true)
            })
            .unwrap();
        assert_eq!(test(&env, &id).await["ok"], true);
        let seen = proxy.seen();
        assert_eq!(header(&seen[0], "x-ok"), Some("fine-value"));
        assert_ne!(header(&seen[0], "host"), Some("evil.example"));
    }

    #[tokio::test]
    async fn scrubs_the_saved_key_and_header_values_out_of_a_failed_model_test() {
        let env = env().await;
        let proxy = serve(|seen, _| {
            let tenant = header(seen, "x-tenant").unwrap_or_default();
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": { "message": format!("bad key {API_KEY} for tenant {tenant}") } })),
            )
                .into_response()
        })
        .await;
        let id = openai_provider(&env, &proxy).await;
        let (_, body) = test_model(&env, &id, json!({ "model": "m1" })).await;
        let text = body.to_string();
        assert_eq!(only_check(&body, "chat")["ok"], false);
        assert!(text.contains("bad key"), "{text}");
        assert!(!text.contains(API_KEY), "{text}");
        assert!(!text.contains(TENANT), "{text}");
    }

    #[tokio::test]
    async fn takes_the_reasoning_tag_from_a_saved_catalogue_row() {
        let env = env().await;
        let proxy = serve(|_, _| responses_reply("OK")).await;
        // The provider's own list says chat only.
        let id = openai_provider(&env, &proxy).await;
        test_model(&env, &id, json!({ "model": "m1" })).await;
        assert_eq!(proxy.seen()[0].body.get("reasoning"), None);

        let provider = format!("custom:{id}");
        env.api
            .state
            .settings
            .with_section("providerModels", move |_: Option<Value>| {
                let rows = json!({ provider: [{
                    "modelId": "m1", "capabilities": ["chat", "reasoning"],
                    "enabled": true, "sortOrder": 0,
                }]});
                (SectionUpdate::Save(rows), ())
            })
            .unwrap();
        test_model(&env, &id, json!({ "model": "m1" })).await;
        assert_eq!(proxy.seen()[1].body["reasoning"]["effort"], "low");
    }

    #[tokio::test]
    async fn fails_with_the_body_when_the_model_list_isnt_json() {
        let env = env().await;
        let proxy = serve(|_, _| {
            (
                [(header::CONTENT_TYPE, "text/html")],
                "<html>Sign in</html>",
            )
                .into_response()
        })
        .await;
        let id = openai_provider(&env, &proxy).await;
        let body = test(&env, &id).await;
        assert_eq!(body["ok"], false);
        assert!(
            body["error"].as_str().unwrap().contains("wasn't JSON"),
            "{body}"
        );
        assert!(
            body["detail"].as_str().unwrap().contains("Sign in"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn fails_when_a_200_reply_isnt_a_model_list() {
        let env = env().await;
        let proxy =
            serve(|_, _| json_reply(json!({ "error": { "message": "no such route" } }))).await;
        let id = openai_provider(&env, &proxy).await;
        let body = test(&env, &id).await;
        assert_eq!(body["ok"], false);
        assert!(
            body["error"]
                .as_str()
                .unwrap()
                .contains("wasn't a model list"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn scrubs_the_saved_key_and_header_values_out_of_an_echoed_refusal() {
        let env = env().await;
        let proxy = serve(|seen, _| {
            let tenant = header(seen, "x-tenant").unwrap_or_default();
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": format!("bad key {API_KEY} for tenant {tenant}") })),
            )
                .into_response()
        })
        .await;
        let id = openai_provider(&env, &proxy).await;
        let text = test(&env, &id).await.to_string();
        assert!(text.contains("bad key"), "{text}");
        assert!(!text.contains(API_KEY), "{text}");
        assert!(!text.contains(TENANT), "{text}");
    }

    #[tokio::test]
    async fn keeps_a_saved_header_value_cut_short_out_of_a_refusal() {
        let env = env().await;
        // The detail keeps 4000 characters of the body, ending inside the value.
        let proxy = serve(|_, _| {
            (
                StatusCode::UNAUTHORIZED,
                format!("{}{TENANT}", "x ".repeat(1995)),
            )
                .into_response()
        })
        .await;
        let id = openai_provider(&env, &proxy).await;
        let body = test(&env, &id).await;
        let detail = body["detail"].as_str().unwrap();
        assert!(detail.contains("x x"), "{detail}");
        assert!(!detail.contains(&TENANT[..6]), "{detail}");
    }

    #[tokio::test]
    async fn scrubs_a_short_saved_value_only_where_it_stands_alone() {
        let env = env().await;
        let proxy = serve(|_, _| {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "bad pin x7q for box7qa" })),
            )
                .into_response()
        })
        .await;
        let id = openai_provider(&env, &proxy).await;
        set_custom_provider_secret(
            &env.api.state.secrets,
            id.clone(),
            "header:X-Pin".into(),
            "x7q".into(),
        )
        .unwrap();
        let body = test(&env, &id).await;
        let detail = body["detail"].as_str().unwrap();
        assert!(detail.contains("bad pin [redacted] for box7qa"), "{detail}");
    }

    #[tokio::test]
    async fn tests_a_model_tagged_reasoning_with_an_effort() {
        let env = env().await;
        let proxy = serve(|_, _| responses_reply("OK")).await;
        let id = provider_at(
            &env,
            &proxy,
            "openai",
            "/v1",
            json!([{ "id": "m1", "capabilities": ["chat", "reasoning"] }]),
        )
        .await;
        test_model(&env, &id, json!({ "model": "m1" })).await;
        assert_eq!(proxy.seen()[0].body["reasoning"]["effort"], "low");
    }

    #[tokio::test]
    async fn scrubs_a_saved_header_value_out_of_a_models_reply() {
        let env = env().await;
        let proxy = serve(|_, _| responses_reply(&format!("OK {TENANT}"))).await;
        let id = openai_provider(&env, &proxy).await;
        let (_, body) = test_model(&env, &id, json!({ "model": "m1" })).await;
        assert_eq!(only_check(&body, "chat")["reply"], "OK [redacted]");
    }

    #[tokio::test]
    async fn asks_a_system_one_model_a_decision_question_whatever_its_tags() {
        let env = env().await;
        let proxy =
            serve(|_, _| json_reply(json!({ "answers": { "answer": { "noul": 0.97 } } }))).await;
        let (_, body) = test_tagged(&env, &proxy, "systemone", json!(["chat"])).await;
        let check = only_check(&body, "decision");
        assert_eq!(check["ok"], true, "{body}");
        assert_eq!(check["reply"], "Yes");
        assert_eq!(paths(&proxy), ["/v1/systemone"]);
        assert_eq!(proxy.seen()[0].body["questions"]["answer"]["type"], "noul");
    }

    #[tokio::test]
    async fn reads_an_unlikely_system_one_answer_as_no() {
        let env = env().await;
        let proxy =
            serve(|_, _| json_reply(json!({ "answers": { "answer": { "noul": 0.1 } } }))).await;
        let (_, body) = test_tagged(&env, &proxy, "systemone", json!(["decision"])).await;
        assert_eq!(only_check(&body, "decision")["reply"], "No", "{body}");
    }

    #[tokio::test]
    async fn shows_a_decision_models_first_failure_without_retrying() {
        let env = env().await;
        let proxy = serve(|_, _| {
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "30")],
                Json(json!({ "error": { "message": "slow down" } })),
            )
                .into_response()
        })
        .await;
        let (_, body) = test_tagged(&env, &proxy, "openai", json!(["decision"])).await;
        let error = only_check(&body, "decision")["error"].as_str().unwrap();
        assert!(error.contains("429"), "{error}");
        assert_eq!(proxy.seen().len(), 1);
    }

    #[tokio::test]
    async fn fails_the_check_of_a_provider_with_an_unknown_api_kind() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({}))).await;
        let id = openai_provider(&env, &proxy).await;
        edit_row(&env, &id, "apiKind", json!("telepathy"));
        let (status, body) = test_model(&env, &id, json!({ "model": "m1" })).await;
        assert_eq!(status, StatusCode::OK);
        let check = only_check(&body, "chat");
        assert_eq!(check["ok"], false);
        assert_eq!(check["error"], "unknown api kind: telepathy");
    }

    #[tokio::test]
    async fn keeps_a_saved_header_value_cut_short_out_of_a_transcription_error() {
        let env = env().await;
        // The error keeps 300 characters of the body, ending inside the value.
        let proxy = serve(|_, _| {
            (
                StatusCode::BAD_REQUEST,
                format!("{}{TENANT}", "x ".repeat(145)),
            )
                .into_response()
        })
        .await;
        let (_, body) = test_tagged(&env, &proxy, "openai", json!(["stt"])).await;
        let error = only_check(&body, "transcription")["error"]
            .as_str()
            .unwrap();
        assert!(error.contains("x x"), "{error}");
        assert!(!error.contains(&TENANT[..6]), "{error}");
    }

    #[tokio::test]
    async fn lists_a_system_one_servers_models_under_its_root() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({ "data": [{ "id": "nimble" }] }))).await;
        let id = provider_at(&env, &proxy, "systemone", "", json!(["nimble"])).await;
        assert_eq!(test(&env, &id).await["models"], json!(["nimble"]));
        assert_eq!(paths(&proxy), ["/v1/models"]);
        let bearer = format!("Bearer {API_KEY}");
        assert_eq!(header(&proxy.seen()[0], "authorization"), Some(&*bearer));
    }

    #[tokio::test]
    async fn asks_an_ollama_decision_model_through_the_native_api() {
        let env = env().await;
        let proxy = serve(|_, _| {
            json_reply(json!({
                "message": { "role": "assistant", "content": "{\"answer\":false}" },
                "done": true, "done_reason": "stop",
            }))
        })
        .await;
        let (_, body) = test_tagged(&env, &proxy, "ollama", json!(["decision"])).await;
        let check = only_check(&body, "decision");
        assert_eq!(check["ok"], true, "{body}");
        assert_eq!(check["reply"], "No");
        assert_eq!(paths(&proxy), ["/api/chat"]);
    }

    #[tokio::test]
    async fn fails_a_decision_model_that_answers_in_prose() {
        let env = env().await;
        let proxy = serve(|_, _| responses_reply("Yes, it is open.")).await;
        let (_, body) = test_tagged(&env, &proxy, "openai", json!(["decision"])).await;
        let check = only_check(&body, "decision");
        assert_eq!(check["ok"], false);
        assert!(
            check["error"].as_str().unwrap().contains("didn't fit"),
            "{body}"
        );
    }

    #[tokio::test]
    async fn tests_a_speech_model_by_transcribing_the_bundled_clip() {
        let env = env().await;
        let proxy =
            serve(|_, _| json_reply(json!({ "text": " And so, my fellow Americans " }))).await;
        let (_, body) = test_tagged(&env, &proxy, "openai", json!(["stt"])).await;
        let check = only_check(&body, "transcription");
        assert_eq!(check["ok"], true, "{body}");
        assert_eq!(check["reply"], "And so, my fellow Americans");
        assert_eq!(paths(&proxy), ["/v1/audio/transcriptions"]);
        let seen = &proxy.seen()[0];
        let clip = include_bytes!("../../assets/voice/test_speech.wav");
        assert!(seen.raw.windows(clip.len()).any(|w| w == clip));
        assert_eq!(header(seen, "x-tenant"), Some(TENANT));
    }

    #[tokio::test]
    async fn fails_a_speech_model_that_hears_nothing() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({ "text": " " }))).await;
        let (_, body) = test_tagged(&env, &proxy, "openai-chat", json!(["stt"])).await;
        let check = only_check(&body, "transcription");
        assert_eq!(check["ok"], false);
        assert_eq!(
            check["error"],
            "The provider heard no speech in the test clip"
        );
    }

    #[tokio::test]
    async fn reports_each_check_of_a_model_with_several_uses_on_its_own() {
        let env = env().await;
        let proxy = serve(|seen, _| {
            if seen.path == "/v1/audio/transcriptions" {
                let error = format!("no audio for {API_KEY}");
                (StatusCode::NOT_FOUND, Json(json!({ "error": error }))).into_response()
            } else if seen.body.to_string().contains("front door") {
                responses_reply("{\"answer\":true}")
            } else {
                responses_reply("OK")
            }
        })
        .await;
        let tags = json!(["stt", "decision", "chat", "vision"]);
        let (_, body) = test_tagged(&env, &proxy, "openai", tags).await;
        let checks: Vec<_> = body["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| (c["check"].as_str().unwrap(), c["ok"].as_bool().unwrap()))
            .collect();
        assert_eq!(
            checks,
            [("chat", true), ("decision", true), ("transcription", false)]
        );
        let error = body["checks"][2]["error"].as_str().unwrap();
        assert!(error.contains("(404)"), "{error}");
        assert!(!error.contains(API_KEY), "{error}");
    }

    #[tokio::test]
    async fn skips_transcription_on_an_api_with_no_audio_endpoint() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({}))).await;
        let (_, body) = test_tagged(&env, &proxy, "anthropic", json!(["chat", "stt"])).await;
        only_check(&body, "chat");
        assert_eq!(paths(&proxy), ["/v1/messages"]);
    }

    #[tokio::test]
    async fn refuses_to_test_a_model_with_no_testable_tag_sending_nothing() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({}))).await;
        for (api_kind, tags) in [
            ("openai", json!(["tts", "embed"])),
            ("anthropic", json!(["stt"])),
        ] {
            let (status, body) = test_tagged(&env, &proxy, api_kind, tags).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(body.to_string().contains("nothing to test"), "{body}");
        }
        assert!(proxy.seen().is_empty());
    }

    #[tokio::test]
    async fn picks_the_checks_from_a_saved_catalogue_row_over_the_providers_own_tags() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({ "text": "hello" }))).await;
        // The provider's own list says chat only.
        let id = openai_provider(&env, &proxy).await;
        let provider = format!("custom:{id}");
        env.api
            .state
            .settings
            .with_section("providerModels", move |_: Option<Value>| {
                let rows = json!({ provider: [{
                    "modelId": "m1", "capabilities": ["stt"], "enabled": true, "sortOrder": 0,
                }]});
                (SectionUpdate::Save(rows), ())
            })
            .unwrap();
        let (_, body) = test_model(&env, &id, json!({ "model": "m1" })).await;
        only_check(&body, "transcription");
    }

    #[tokio::test]
    async fn uses_the_providers_own_tags_for_a_model_the_saved_catalogue_lacks_or_disables() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({ "text": "hello" }))).await;
        let models = json!([
            { "id": "m1", "capabilities": ["stt"] },
            { "id": "off", "capabilities": ["stt"] },
        ]);
        let id = provider_at(&env, &proxy, "openai", "/v1", models).await;
        let provider = format!("custom:{id}");
        env.api
            .state
            .settings
            .with_section("providerModels", move |_: Option<Value>| {
                let rows = json!({ provider: [
                    { "modelId": "m2", "capabilities": ["chat"], "enabled": true, "sortOrder": 0 },
                    { "modelId": "off", "capabilities": ["chat"], "enabled": false, "sortOrder": 1 },
                ]});
                (SectionUpdate::Save(rows), ())
            })
            .unwrap();
        for model in ["m1", "off"] {
            let (_, body) = test_model(&env, &id, json!({ "model": model })).await;
            only_check(&body, "transcription");
        }
    }

    #[tokio::test]
    async fn rejects_a_test_model_request_with_no_usable_model_id() {
        let env = env().await;
        let proxy = serve(|_, _| json_reply(json!({}))).await;
        let id = openai_provider(&env, &proxy).await;
        assert_eq!(
            test_model(&env, &id, json!({})).await.0,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            test_model(&env, &id, json!({ "model": "a b" })).await.0,
            StatusCode::BAD_REQUEST
        );
    }

    /// The secrets store can be a slow `op` call, so an unknown id never
    /// reaches it: with a store that can't be read, the answer is still 404.
    #[tokio::test]
    async fn answers_404_for_an_unknown_provider_without_reading_the_secrets() {
        let mut env = env().await;
        env.api.state.secrets = SecretBlob::with_store(
            SecretStore {
                label: "the fake store",
                backend: MemoryBackend::unreadable(),
            },
            env.api.state.settings.clone(),
        );
        let (status, _) = env
            .api
            .call("POST", "/api/custom-providers/missing/test", None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            test_model(&env, "missing", json!({ "model": "m" })).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn answers_404_for_an_unknown_provider() {
        let env = env().await;
        let (status, _) = env
            .api
            .call("POST", "/api/custom-providers/missing/test", None)
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            test_model(&env, "missing", json!({ "model": "m" })).await.0,
            StatusCode::NOT_FOUND
        );
    }
}
