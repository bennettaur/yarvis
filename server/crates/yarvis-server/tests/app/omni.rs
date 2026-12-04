//! Ported from `sidecar/src/omni/service.test.ts` and `routes.test.ts`.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::{StreamExt, stream};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tower::ServiceExt;
use yarvis_llm::catalog::{ModelCapability, ModelInfo};
use yarvis_llm::error::client_error;
use yarvis_llm::registry::{CustomProviderApiKind, resolve_model};
use yarvis_server::app;
use yarvis_server::auth::Scope;
use yarvis_server::custom_providers::set_custom_provider_secret;
use yarvis_server::features::custom_providers::{CustomProviderInput, create_custom_provider};
use yarvis_server::features::llm::provider_context_with;
use yarvis_server::secret_blob::{SecretBlob, Store as SecretStore};
use yarvis_server::secret_store::memory::MemoryBackend;
use yarvis_server::settings::SettingsStore;

use crate::common::features::Api;

const MISSING: &str = "00000000-0000-0000-0000-000000000000";

fn sample_spec() -> Value {
    json!({ "root": "root", "elements": { "root": { "type": "Tasks", "props": {}, "children": [] } } })
}

mod service {
    use sqlx::PgPool;
    use yarvis_server::features::omni::*;

    use super::*;

    async fn pool() -> PgPool {
        yarvis_db::testing::db().await.pool().unwrap().clone()
    }

    fn rows_spec() -> Value {
        json!({ "root": "root", "elements": {
            "root": { "type": "Row", "props": {}, "children": ["tasks"] },
            "tasks": { "type": "Tasks", "props": {}, "children": [] },
        }})
    }

    #[tokio::test]
    async fn saves_and_reads_back_a_layout() {
        let pool = pool().await;
        let saved = save_layout(&pool, "My dashboard", &rows_spec())
            .await
            .unwrap();
        assert_eq!(saved.name, "My dashboard");
        let fetched = get_layout(&pool, saved.id).await.unwrap().unwrap();
        assert_eq!(fetched.spec, rows_spec());
    }

    #[tokio::test]
    async fn upserts_by_name_instead_of_duplicating() {
        let pool = pool().await;
        let first = save_layout(&pool, "Daily", &rows_spec()).await.unwrap();
        let updated = json!({ "root": "root", "elements": { "root": { "type": "Chat", "props": {}, "children": [] } } });
        let second = save_layout(&pool, "Daily", &updated).await.unwrap();
        assert_eq!(second.id, first.id);
        assert_eq!(list_layout_summaries(&pool).await.unwrap().len(), 1);
        let stored = get_layout(&pool, first.id).await.unwrap().unwrap();
        assert_eq!(stored.spec, updated);
    }

    #[tokio::test]
    async fn orders_layouts_by_most_recently_updated() {
        let pool = pool().await;
        save_layout(&pool, "Older", &rows_spec()).await.unwrap();
        save_layout(&pool, "Newer", &rows_spec()).await.unwrap();
        let names: Vec<_> = list_layout_summaries(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|l| l.name)
            .collect();
        assert_eq!(names, ["Newer", "Older"]);
    }

    #[tokio::test]
    async fn deletes_a_layout() {
        let pool = pool().await;
        let saved = save_layout(&pool, "Temp", &rows_spec()).await.unwrap();
        assert!(delete_layout(&pool, saved.id).await.unwrap());
        assert!(get_layout(&pool, saved.id).await.unwrap().is_none());
        assert!(!delete_layout(&pool, saved.id).await.unwrap());
    }
}

mod routes {
    use super::*;

    /// An app whose settings file and secrets store are its own, with no
    /// provider keys.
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

    fn turn() -> Value {
        json!({ "role": "user", "content": "show my tasks" })
    }

    /// A provider nothing configures, so a request that gets this far reaches
    /// no real one, whatever keys the shell holds.
    const UNCONFIGURED: &str = "nope";

    /// A valid generate request, with `changes` laid over it.
    fn request_body(changes: Value) -> Value {
        let mut body = json!({
            "messages": [turn()],
            "provider": UNCONFIGURED,
            "model": "claude-sonnet-4-6",
        });
        for (key, value) in changes.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    }

    impl Env {
        async fn generate(&self, changes: Value) -> (StatusCode, Value) {
            self.api
                .call("POST", "/api/omni/generate", Some(request_body(changes)))
                .await
        }

        /// Whether the body got past the schema, to fail on the unconfigured
        /// provider.
        async fn accepted(&self, changes: Value) -> bool {
            let (status, body) = self.generate(changes).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            body["error"] == format!("unknown provider: {UNCONFIGURED}")
        }

        /// A generation's response, its event stream not yet read.
        async fn respond(&self, changes: Value) -> Response {
            let request = Request::builder()
                .method("POST")
                .uri("/api/sidecar/api/omni/generate")
                .header("host", "localhost")
                .header("authorization", format!("Bearer {}", self.api.token))
                .body(Body::from(request_body(changes).to_string()))
                .unwrap();
            let response = app(self.api.state.clone()).oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "text/event-stream"
            );
            response
        }

        /// The raw event stream of a generation.
        async fn stream(&self, changes: Value) -> String {
            let body = self.respond(changes).await.into_body();
            let bytes = body.collect().await.unwrap().to_bytes();
            String::from_utf8(bytes.to_vec()).unwrap()
        }

        /// Saves a custom provider at `addr` and returns its provider id.
        async fn provider_at(
            &self,
            addr: SocketAddr,
            api_kind: CustomProviderApiKind,
            model: &str,
        ) -> String {
            let row = create_custom_provider(
                &self.api.state.settings,
                CustomProviderInput {
                    name: "litellm".into(),
                    base_url: format!("http://{addr}/v1"),
                    api_kind,
                    models: vec![ModelInfo {
                        id: model.into(),
                        capabilities: vec![ModelCapability::Chat, ModelCapability::Reasoning],
                        compact_at_tokens: None,
                    }],
                    header_names: vec![],
                },
            )
            .await
            .unwrap();
            set_custom_provider_secret(
                &self.api.state.secrets,
                row.id.clone(),
                "apiKey".into(),
                "sk-fake".into(),
            )
            .unwrap();
            format!("custom:{}", row.id)
        }
    }

    type Bodies = Arc<Mutex<Vec<Value>>>;

    /// A fake provider on loopback that answers every request with `reply` and
    /// keeps the bodies it was sent.
    async fn serve(
        status: StatusCode,
        content_type: &'static str,
        reply: String,
    ) -> (SocketAddr, Bodies) {
        let bodies = Bodies::default();
        let log = bodies.clone();
        let router = axum::Router::new().fallback(move |body: Bytes| {
            let (log, reply) = (log.clone(), reply.clone());
            async move {
                log.lock()
                    .unwrap()
                    .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
                (status, [(header::CONTENT_TYPE, content_type)], reply).into_response()
            }
        });
        (listen(router).await, bodies)
    }

    async fn listen(router: axum::Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        addr
    }

    #[tokio::test]
    async fn rejects_a_generate_request_with_an_invalid_body() {
        let env = env().await;
        let (status, _) = env
            .api
            .call(
                "POST",
                "/api/omni/generate",
                Some(json!({ "messages": [] })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn rejects_a_generate_request_that_sends_its_own_system_prompt() {
        let env = env().await;
        let (status, body) = env.generate(json!({ "system": "You generate UI." })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // The schema's error, not the missing provider key's: the body is
        // refused before any model is resolved.
        assert!(body["error"].as_str().unwrap().contains("system"));
    }

    #[tokio::test]
    async fn returns_400_when_the_chosen_provider_has_no_configured_key() {
        let env = env().await;
        // The route would read the shell's ANTHROPIC_API_KEY, so this resolves
        // as it does, with an empty environment.
        let context =
            provider_context_with(&env.api.state.secrets, &env.api.state.settings, |_| None)
                .await
                .unwrap();
        let error = resolve_model(&context, "anthropic", "claude-sonnet-4-6", None)
            .err()
            .unwrap();
        assert!(client_error(&error).contains("Anthropic API key"));
    }

    #[tokio::test]
    async fn rejects_a_conversation_that_ends_on_an_assistant_turn() {
        let env = env().await;
        let messages = json!([turn(), { "role": "assistant", "content": "Sure, here is" }]);
        assert!(!env.accepted(json!({ "messages": messages })).await);
    }

    #[tokio::test]
    async fn sends_the_model_the_catalogs_prompt_and_streams_its_reply() {
        let env = env().await;
        let chunk = |delta: Value, finish: Value| {
            let data = json!({
                "id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "m1",
                "choices": [{ "index": 0, "delta": delta, "finish_reason": finish }],
            });
            format!("data: {data}\n\n")
        };
        let reply = chunk(json!({ "content": "Here you go." }), Value::Null)
            + &chunk(json!({}), json!("stop"))
            + "data: [DONE]\n\n";
        let (addr, bodies) = serve(StatusCode::OK, "text/event-stream", reply).await;
        let provider = env
            .provider_at(addr, CustomProviderApiKind::OpenaiChat, "m1")
            .await;
        let stream = env
            .stream(json!({ "provider": provider, "model": "m1" }))
            .await;
        assert_eq!(
            stream,
            "data: {\"type\":\"delta\",\"text\":\"Here you go.\"}\n\ndata: {\"type\":\"done\"}\n\n"
        );
        let sent = bodies.lock().unwrap()[0].clone();
        assert_eq!(
            sent["messages"][0],
            json!({
                "role": "system",
                "content": include_str!("../../src/features/omni_prompt.md"),
            })
        );
        assert_eq!(sent["messages"][1]["role"], "user");
        assert_eq!(sent["messages"].as_array().unwrap().len(), 2);
        let cap = sent.get("max_tokens").or(sent.get("max_completion_tokens"));
        assert_eq!(cap, Some(&json!(8000)));
    }

    #[tokio::test]
    async fn holds_a_generate_request_to_its_message_and_field_limits() {
        let env = env().await;
        let with =
            |content: String| json!({ "messages": [{ "role": "user", "content": content }] });
        // The length cap counts code points, so an astral character counts once.
        assert!(env.accepted(with("😀".repeat(32 * 1024))).await);
        assert!(!env.accepted(with("a".repeat(32 * 1024 + 1))).await);
        assert!(env.accepted(json!({ "messages": vec![turn(); 200] })).await);
        assert!(!env.accepted(json!({ "messages": vec![turn(); 201] })).await);
        for bad in [
            json!({ "messages": [{ "role": "system", "content": "x" }] }),
            json!({ "messages": [{ "role": "user" }] }),
            json!({ "provider": "" }),
            json!({ "model": "" }),
            json!({ "effort": null }),
        ] {
            assert!(!env.accepted(bad.clone()).await, "accepted {bad}");
        }
        // Only the top level is strict.
        let message = json!({ "role": "user", "content": "x", "id": "m1" });
        assert!(env.accepted(json!({ "messages": [message] })).await);
    }

    #[tokio::test]
    async fn accepts_the_longest_conversation_the_limits_allow() {
        let env = env().await;
        let message = json!({ "role": "user", "content": "a".repeat(32 * 1024) });
        assert!(
            env.accepted(json!({ "messages": vec![message; 200] }))
                .await
        );
    }

    #[tokio::test]
    async fn returns_400_for_a_provider_that_doesnt_exist() {
        let env = env().await;
        for (provider, expected) in [
            ("nope", "unknown provider: nope"),
            ("custom:missing", "unknown custom provider: missing"),
        ] {
            let (status, body) = env.generate(json!({ "provider": provider })).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body["error"], expected);
        }
    }

    #[tokio::test]
    async fn ends_the_stream_with_an_error_event_when_the_provider_fails() {
        let env = env().await;
        let reply = json!({ "error": { "message": "model not found" } }).to_string();
        let (addr, _) = serve(StatusCode::NOT_FOUND, "application/json", reply).await;
        let provider = env
            .provider_at(addr, CustomProviderApiKind::OpenaiChat, "m1")
            .await;
        let stream = env
            .stream(json!({ "provider": provider, "model": "m1" }))
            .await;
        assert_eq!(
            stream,
            "data: {\"type\":\"error\",\"message\":\"model not found (status 404)\"}\n\n"
        );
    }

    #[tokio::test]
    async fn rejects_an_effort_level_the_sdk_doesnt_name() {
        let env = env().await;
        assert!(!env.accepted(json!({ "effort": "ludicrous" })).await);
    }

    #[tokio::test]
    async fn streams_through_a_litellm_shaped_proxy_and_sends_the_chosen_effort() {
        let env = env().await;
        // A streamed Responses reply whose reasoning item has no `summary`, as
        // LiteLLM sends one.
        let reasoning =
            json!({ "type": "reasoning", "id": "rs_1", "content": [], "encrypted_content": "sig" });
        let done = json!({
            "type": "message", "id": "msg_1", "status": "completed", "role": "assistant",
            "content": [{ "type": "output_text", "text": "Here.", "annotations": [] }],
        });
        let events = [
            json!({ "type": "response.created", "response": { "id": "resp_1", "status": "in_progress", "output": [] } }),
            json!({ "type": "response.output_item.added", "output_index": 0, "item": reasoning }),
            json!({ "type": "response.output_item.done", "output_index": 0, "item": reasoning }),
            json!({ "type": "response.output_item.added", "output_index": 1,
                "item": { "type": "message", "id": "msg_1", "status": "in_progress", "role": "assistant", "content": [] } }),
            json!({ "type": "response.output_text.delta", "item_id": "msg_1", "output_index": 1,
                "content_index": 0, "delta": "Here." }),
            json!({ "type": "response.output_item.done", "output_index": 1, "item": done }),
            json!({ "type": "response.completed", "response": {
                "id": "resp_1", "status": "completed", "output": [reasoning, done],
                "usage": { "input_tokens": 1, "output_tokens": 1, "total_tokens": 2 },
            }}),
        ];
        let reply: String = events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
            .collect();
        let (addr, bodies) = serve(StatusCode::OK, "text/event-stream", reply).await;
        let model = "bedrock-claude-opus-5-5";
        let provider = env
            .provider_at(addr, CustomProviderApiKind::Openai, model)
            .await;
        let stream = env
            .stream(json!({ "provider": provider, "model": model, "effort": "medium" }))
            .await;
        assert!(stream.contains("Here."));
        assert!(!stream.contains("\"type\":\"error\""));
        let sent = bodies.lock().unwrap()[0].clone();
        assert_eq!(sent["reasoning"]["effort"], "medium");
        assert_eq!(sent["store"], false);
    }

    #[tokio::test]
    async fn cancels_the_provider_call_when_the_client_disconnects() {
        let env = env().await;
        // Sends one chunk, then holds the response open. The sender lives in
        // the response body, so it drops only when the connection does.
        let (open, closed) = oneshot::channel::<()>();
        let open = Arc::new(Mutex::new(Some(open)));
        let router = axum::Router::new().fallback(move || {
            let open = open.lock().unwrap().take();
            async move {
                let data = json!({
                    "id": "c1", "object": "chat.completion.chunk", "created": 0, "model": "m1",
                    "choices": [{ "index": 0, "delta": { "content": "Here" }, "finish_reason": null }],
                });
                let first = Ok::<_, Infallible>(Bytes::from(format!("data: {data}\n\n")));
                let rest = stream::pending().inspect(move |_| {
                    let _held = &open;
                });
                let body = Body::from_stream(stream::iter([first]).chain(rest));
                ([(header::CONTENT_TYPE, "text/event-stream")], body)
            }
        });
        let addr = listen(router).await;
        let provider = env
            .provider_at(addr, CustomProviderApiKind::OpenaiChat, "m1")
            .await;
        let mut body = env
            .respond(json!({ "provider": provider, "model": "m1" }))
            .await
            .into_body();
        let frame = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(frame, "data: {\"type\":\"delta\",\"text\":\"Here\"}\n\n");
        drop(body);
        tokio::time::timeout(Duration::from_secs(10), closed)
            .await
            .expect("the provider connection stayed open")
            .unwrap_err();
    }

    #[tokio::test]
    async fn refuses_a_body_over_the_cap() {
        let env = env().await;
        let body = vec![b' '; 40 * 1024 * 1024 + 1];
        let (status, _) = env.api.call_raw("POST", "/api/omni/generate", &body).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn refuses_writes_from_a_read_only_device() {
        let env = env().await;
        let token = env.api.token_with(&[Scope::Read]).await;
        let layout = json!({ "name": "x", "spec": sample_spec() });
        for (path, body) in [
            ("/api/omni/generate", request_body(json!({}))),
            ("/api/omni/layouts", layout),
        ] {
            let (status, _) = env
                .api
                .call_as(Some(&token), "POST", path, Some(body))
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        }
    }

    #[tokio::test]
    async fn requires_the_bearer_token() {
        let env = env().await;
        let (status, _) = env
            .api
            .call_as(
                None,
                "POST",
                "/api/omni/generate",
                Some(request_body(json!({}))),
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn returns_503_for_layout_routes_when_no_database_is_configured() {
        let api = Api::without_db().await;
        let (status, _) = api.get("/api/omni/layouts").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        let body = json!({ "name": "x", "spec": { "root": "r", "elements": {} } });
        let (status, _) = api.call("POST", "/api/omni/layouts", Some(body)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }
}

mod layout_routes {
    use super::*;

    async fn save(api: &Api, name: &str, spec: Value) -> (StatusCode, Value) {
        let body = json!({ "name": name, "spec": spec });
        api.call("POST", "/api/omni/layouts", Some(body)).await
    }

    async fn saved_id(api: &Api, name: &str) -> String {
        let (_, row) = save(api, name, sample_spec()).await;
        row["id"].as_str().unwrap().to_string()
    }

    fn path(id: &str) -> String {
        format!("/api/omni/layouts/{id}")
    }

    #[tokio::test]
    async fn saves_a_layout_and_lists_it_as_a_summary_without_the_spec() {
        let api = Api::new().await;
        let (status, _) = save(&api, "Dashboard", sample_spec()).await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, rows) = api.get("/api/omni/layouts").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(rows.as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["name"], "Dashboard");
        let keys: Vec<_> = rows[0].as_object().unwrap().keys().collect();
        assert_eq!(keys, ["createdAt", "id", "name", "updatedAt"]);
    }

    #[tokio::test]
    async fn round_trips_the_full_spec_on_get_by_id() {
        let api = Api::new().await;
        let id = saved_id(&api, "Daily").await;
        let (status, row) = api.get(&path(&id)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(row["spec"], sample_spec());
    }

    #[tokio::test]
    async fn answers_a_save_with_the_whole_row_and_re_saving_a_name_keeps_its_id() {
        let api = Api::new().await;
        let (status, row) = save(&api, "Daily", sample_spec()).await;
        assert_eq!(status, StatusCode::CREATED);
        let keys: Vec<_> = row.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["createdAt", "id", "name", "spec", "updatedAt"]);
        assert_eq!(row["spec"], sample_spec());

        let other = json!({ "root": "r", "elements": {} });
        let (status, updated) = save(&api, "Daily", other.clone()).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(updated["id"], row["id"]);
        assert_eq!(updated["createdAt"], row["createdAt"]);
        assert_eq!(updated["spec"], other);
    }

    #[tokio::test]
    async fn keeps_spec_keys_it_doesnt_name_and_ignores_other_body_keys() {
        let api = Api::new().await;
        let mut spec = sample_spec();
        spec["state"] = json!({ "tab": 1 });
        let body = json!({ "name": "x", "spec": spec, "extra": true });
        let (status, row) = api.call("POST", "/api/omni/layouts", Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(row["spec"], spec);
    }

    #[tokio::test]
    async fn holds_a_saved_layout_to_its_name_and_spec_rules() {
        let api = Api::new().await;
        let (status, _) = save(&api, &"😀".repeat(120), sample_spec()).await;
        assert_eq!(status, StatusCode::CREATED);
        for body in [
            json!({ "name": "", "spec": sample_spec() }),
            json!({ "name": "a".repeat(121), "spec": sample_spec() }),
            json!({ "spec": sample_spec() }),
            json!({ "name": "x" }),
            json!({ "name": "x", "spec": { "root": "", "elements": {} } }),
            json!({ "name": "x", "spec": { "root": "r" } }),
            json!({ "name": "x", "spec": { "root": "r", "elements": [] } }),
            json!({ "name": "x", "spec": [] }),
        ] {
            let (status, _) = api
                .call("POST", "/api/omni/layouts", Some(body.clone()))
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "accepted {body}");
        }
        let (status, _) = api.call_raw("POST", "/api/omni/layouts", b"not json").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn answers_a_delete_with_ok() {
        let api = Api::new().await;
        let id = saved_id(&api, "Temp").await;
        let (_, body) = api.call("DELETE", &path(&id), None).await;
        assert_eq!(body, json!({ "ok": true }));
    }

    #[tokio::test]
    async fn refuses_an_id_that_isnt_an_rfc_uuid() {
        let api = Api::new().await;
        for (id, expected) in [
            // Right shape, but no such version or variant.
            ("11111111-1111-1111-1111-111111111111", 400),
            ("11111111-1111-9111-8111-111111111111", 400),
            ("ffffffff-ffff-ffff-ffff-ffffffffffff", 404),
            ("ABCDEF00-0000-4000-A000-000000000000", 404),
        ] {
            let (status, _) = api.get(&path(id)).await;
            assert_eq!(status.as_u16(), expected, "{id}");
        }
    }

    #[tokio::test]
    async fn rejects_a_layout_with_a_malformed_spec() {
        let api = Api::new().await;
        let (status, _) = save(&api, "Bad", json!({ "elements": {} })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn returns_400_for_a_non_uuid_id_and_404_for_an_unknown_one() {
        let api = Api::new().await;
        let (status, _) = api.get(&path("not-a-uuid")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = api.get(&path(MISSING)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = api.call("DELETE", &path(MISSING), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn deletes_a_saved_layout() {
        let api = Api::new().await;
        let id = saved_id(&api, "Temp").await;
        let (status, _) = api.call("DELETE", &path(&id), None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = api.get(&path(&id)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
