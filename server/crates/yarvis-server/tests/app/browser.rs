//! Tests for the browser bridge: its `/browser` routes, the side panel's
//! chat routes, and `yarvis-server browser-host` against a real server.
//! Ported from `sidecar/src/browser/{routes,chat}.test.ts`; the host's own
//! helpers are unit tests in `features/browser/host`.

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use yarvis_server::AppState;
use yarvis_server::features::browser::bridge::{BrowserCommand, REQUEST_TIMEOUT};
use yarvis_server::features::browser::discovery::{InstanceDiscovery, write_entry};
use yarvis_server::features::browser::host::frames::{FrameDecoder, encode_frame};
use yarvis_server::features::browser::host::{instances::my_uid, run_with};

use crate::common::features::Api;
use crate::common::until;

const HOST: &str = "127.0.0.1:8765";

fn app(state: &AppState) -> Router {
    Router::new()
        .nest("/browser", yarvis_server::features::browser::router())
        .with_state(state.clone())
}

struct Call<'a> {
    method: &'a str,
    path: &'a str,
    host: &'a str,
    token: Option<&'a str>,
    body: Option<String>,
}

impl<'a> Call<'a> {
    fn get(path: &'a str) -> Self {
        Self {
            method: "GET",
            path,
            host: HOST,
            token: None,
            body: None,
        }
    }

    fn post(path: &'a str, body: impl Into<String>) -> Self {
        Self {
            method: "POST",
            body: Some(body.into()),
            ..Self::get(path)
        }
    }

    fn token(self, token: &'a str) -> Self {
        Self {
            token: Some(token),
            ..self
        }
    }

    fn host(self, host: &'a str) -> Self {
        Self { host, ..self }
    }

    async fn send(self, state: &AppState) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(self.method)
            .uri(self.path)
            .header("host", self.host)
            .header("content-type", "application/json");
        if let Some(token) = self.token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let body = self.body.map_or_else(Body::empty, Body::from);
        let response = app(state)
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }
}

fn token(state: &AppState) -> String {
    state.session_tokens.browser.clone()
}

/// An app with no database, for the bridge routes, which never touch one.
async fn bridge_api() -> Api {
    Api::without_db().await
}

mod browser_bridge_routes {
    use super::*;

    #[tokio::test]
    async fn rejects_every_route_without_the_scoped_token() {
        let api = bridge_api().await;
        let next = Call::get("/browser/next?profile=p1&name=work");
        assert_eq!(next.send(&api.state).await.0, StatusCode::UNAUTHORIZED);
        let result = Call::post(
            "/browser/result",
            json!({ "id": "x", "ok": true }).to_string(),
        );
        assert_eq!(result.send(&api.state).await.0, StatusCode::UNAUTHORIZED);
        // A device token is not the browser token.
        let wrong = Call::get("/browser/next?profile=p1&name=work").token(&api.token);
        assert_eq!(wrong.send(&api.state).await.0, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn refuses_a_request_addressed_to_another_host_name() {
        let api = bridge_api().await;
        let token = token(&api.state);
        let call = Call::get("/browser/next?profile=p1&name=work")
            .token(&token)
            .host("evil.example:8765");
        assert_eq!(call.send(&api.state).await.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn answers_a_ping_from_the_host_holding_the_token() {
        let api = bridge_api().await;
        let token = token(&api.state);
        let ping = Call::get("/browser/ping").token(&token);
        assert_eq!(ping.send(&api.state).await.0, StatusCode::NO_CONTENT);
        assert_eq!(
            Call::get("/browser/ping").send(&api.state).await.0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn refuses_a_poll_that_doesnt_say_which_profile_it_is() {
        let api = bridge_api().await;
        let token = token(&api.state);
        let call = Call::get("/browser/next").token(&token);
        assert_eq!(call.send(&api.state).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn strips_control_characters_from_the_profile_name() {
        let api = bridge_api().await;
        let token = token(&api.state);
        let state = api.state.clone();
        let poll = tokio::spawn(async move {
            Call::get("/browser/next?profile=p1&name=%1Bwork%0A")
                .token(&token)
                .send(&state)
                .await
        });
        until("the poll", || async {
            api.state.browser.connected().then_some(())
        })
        .await;
        let profiles = api.state.browser.profiles();
        assert_eq!(profiles.len(), 1);
        assert_eq!(
            (profiles[0].id.as_str(), profiles[0].name.as_str()),
            ("p1", "work")
        );
        poll.abort();
    }

    #[tokio::test]
    async fn carries_a_command_out_and_its_result_back() {
        let api = bridge_api().await;
        let token = token(&api.state);
        let state = api.state.clone();
        let polled = tokio::spawn({
            let token = token.clone();
            async move {
                Call::get("/browser/next?profile=p1&name=work")
                    .token(&token)
                    .send(&state)
                    .await
            }
        });
        // The poll reaching the handler is what marks the extension connected.
        until("the poll", || async {
            api.state.browser.connected().then_some(())
        })
        .await;
        let bridge = api.state.browser.clone();
        let answer = tokio::spawn(async move {
            bridge
                .request(BrowserCommand::ListTabs, None, REQUEST_TIMEOUT)
                .await
        });

        let (status, item) = polled.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        assert_eq!(item["command"]["type"], "list_tabs");
        let id = item["id"].as_str().unwrap();

        let posted = Call::post(
            "/browser/result",
            json!({ "id": id, "ok": true, "data": [{ "id": 1 }] }).to_string(),
        )
        .token(&token)
        .send(&api.state)
        .await;
        assert_eq!(posted.1, json!({ "delivered": true }));
        let answer = answer.await.unwrap().unwrap();
        assert!(answer.ok);
        assert_eq!(answer.data, Some(json!([{ "id": 1 }])));
    }

    #[tokio::test]
    async fn rejects_a_malformed_result_and_an_oversized_one() {
        let api = bridge_api().await;
        let token = token(&api.state);
        let bad = Call::post("/browser/result", "{}").token(&token);
        assert_eq!(bad.send(&api.state).await.0, StatusCode::BAD_REQUEST);
        let not_json = Call::post("/browser/result", "nope").token(&token);
        assert_eq!(not_json.send(&api.state).await.0, StatusCode::BAD_REQUEST);

        let big = json!({ "id": "x", "ok": true, "data": "a".repeat(2_100_000) }).to_string();
        let big = Call::post("/browser/result", big).token(&token);
        assert_eq!(big.send(&api.state).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn reports_a_result_for_an_unknown_command_as_undelivered() {
        let api = bridge_api().await;
        let token = token(&api.state);
        let call = Call::post(
            "/browser/result",
            json!({ "id": "gone", "ok": true }).to_string(),
        )
        .token(&token);
        assert_eq!(
            call.send(&api.state).await,
            (StatusCode::OK, json!({ "delivered": false }))
        );
    }
}

mod browser_chat_routes {
    use super::*;

    #[tokio::test]
    async fn sit_behind_the_bridges_scoped_token_and_host_pin() {
        let api = Api::new().await;
        let token = token(&api.state);
        assert_eq!(
            Call::get("/browser/chat/sessions").send(&api.state).await.0,
            StatusCode::UNAUTHORIZED
        );
        let wrong_host = Call::get("/browser/chat/sessions")
            .token(&token)
            .host("evil.example:8765");
        assert_eq!(wrong_host.send(&api.state).await.0, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn says_so_when_there_is_no_database() {
        let api = Api::without_db().await;
        let token = token(&api.state);
        let call = Call::get("/browser/chat/sessions").token(&token);
        assert_eq!(
            call.send(&api.state).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[tokio::test]
    async fn refuses_a_turn_that_isnt_shaped_like_one() {
        let api = Api::new().await;
        let token = token(&api.state);
        let body = json!({ "sessionId": "not-a-uuid", "message": "hi" }).to_string();
        let call = Call::post("/browser/chat", body).token(&token);
        assert_eq!(call.send(&api.state).await.0, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn wont_answer_an_approval_no_panel_turn_asked_for() {
        let api = Api::new().await;
        let token = token(&api.state);
        let call = Call::post(
            "/browser/chat/approvals/toolu_from_the_app",
            json!({ "approved": true }).to_string(),
        )
        .token(&token);
        assert_eq!(call.send(&api.state).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn answers_an_approval_a_panel_turn_asked_for_once() {
        let api = Api::new().await;
        let token = token(&api.state);
        api.state.browser.panel_asked("toolu_panel");
        let approve = || {
            Call::post(
                "/browser/chat/approvals/toolu_panel",
                json!({ "approved": true }).to_string(),
            )
            .token(&token)
        };
        assert_eq!(approve().send(&api.state).await.0, StatusCode::OK);
        assert_eq!(approve().send(&api.state).await.0, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn refuses_a_session_id_that_isnt_a_uuid() {
        let api = Api::new().await;
        let token = token(&api.state);
        let call = Call::get("/browser/chat/sessions/nope/messages").token(&token);
        assert_eq!(call.send(&api.state).await.0, StatusCode::BAD_REQUEST);
    }
}

// The sessions half of `chat.test.ts` (creates a session and lists it, a
// thread's words without compaction summaries, a long thread from its newest
// end) needs `chat::service`, which `browser::chat_runtime` calls once 0D
// lands; the trimming itself is covered by `newest_that_fit`'s unit tests.

mod browser_host {
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

    use super::*;

    /// The extension's end of the host's stdio.
    struct Extension {
        to_host: DuplexStream,
        from_host: DuplexStream,
        decoder: FrameDecoder,
        received: Vec<Value>,
    }

    impl Extension {
        async fn send(&mut self, message: Value) {
            self.to_host
                .write_all(&encode_frame(&message).unwrap())
                .await
                .unwrap();
        }

        /// The first message from the host that `matches`, reading as needed.
        async fn expect(&mut self, what: &str, matches: impl Fn(&Value) -> bool) -> Value {
            let read = async {
                loop {
                    if let Some(at) = self.received.iter().position(&matches) {
                        return self.received.remove(at);
                    }
                    let mut buffer = vec![0u8; 64 * 1024];
                    let n = self.from_host.read(&mut buffer).await.unwrap();
                    assert!(n > 0, "the host closed stdout");
                    self.received
                        .extend(self.decoder.push(&buffer[..n]).unwrap());
                }
            };
            tokio::time::timeout(Duration::from_secs(20), read)
                .await
                .unwrap_or_else(|_| panic!("the host never sent {what}"))
        }
    }

    /// Serves `/browser` for `state` on a loopback port.
    async fn serve(state: &AppState) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = app(state);
        tokio::spawn(async move { axum::serve(listener, app).await });
        port
    }

    #[tokio::test]
    async fn relays_a_command_from_a_server_to_the_extension_and_its_answer_back() {
        yarvis_llm::http::ensure_crypto_provider();
        let api = bridge_api().await;
        let port = serve(&api.state).await;
        let dir = tempfile::tempdir().unwrap();
        let entry = InstanceDiscovery {
            name: "main".into(),
            port,
            token: token(&api.state),
            pid: std::process::id(),
        };
        write_entry(dir.path(), &entry).unwrap();

        let (to_host, host_stdin) = tokio::io::duplex(1 << 20);
        let (host_stdout, from_host) = tokio::io::duplex(1 << 20);
        let host = tokio::spawn(run_with(
            host_stdin,
            host_stdout,
            dir.path().to_path_buf(),
            my_uid(),
        ));
        let mut extension = Extension {
            to_host,
            from_host,
            decoder: FrameDecoder::default(),
            received: Vec::new(),
        };

        extension
            .send(json!({ "type": "hello", "profileId": "p1", "name": "work" }))
            .await;
        extension
            .expect("a connected status", |m| {
                m["type"] == "status" && m["instances"][0]["connected"] == true
            })
            .await;
        until("the profile's poll", || async {
            api.state.browser.connected().then_some(())
        })
        .await;
        assert_eq!(api.state.browser.profiles()[0].name, "work");

        let bridge = api.state.browser.clone();
        let answer = tokio::spawn(async move {
            bridge
                .request(BrowserCommand::ListTabs, Some("work"), REQUEST_TIMEOUT)
                .await
        });
        let command = extension
            .expect("the command", |m| m["type"] == "command")
            .await;
        assert_eq!(command["instance"], "main");
        assert_eq!(command["command"], json!({ "type": "list_tabs" }));
        extension
            .send(json!({ "id": command["id"], "ok": true, "data": [{ "id": 3 }] }))
            .await;
        let answer = answer.await.unwrap().unwrap();
        assert!(answer.ok);
        assert_eq!(answer.data, Some(json!([{ "id": 3 }])));

        // Chrome closing stdin ends the host cleanly.
        drop(extension.to_host);
        assert_eq!(host.await.unwrap(), 0);
    }

    #[tokio::test]
    async fn refuses_a_panel_request_it_doesnt_know_and_one_for_no_instance() {
        yarvis_llm::http::ensure_crypto_provider();
        let dir = tempfile::tempdir().unwrap();
        let (to_host, host_stdin) = tokio::io::duplex(1 << 16);
        let (host_stdout, from_host) = tokio::io::duplex(1 << 16);
        let _host = tokio::spawn(run_with(
            host_stdin,
            host_stdout,
            dir.path().to_path_buf(),
            my_uid(),
        ));
        let mut extension = Extension {
            to_host,
            from_host,
            decoder: FrameDecoder::default(),
            received: Vec::new(),
        };
        extension
            .send(json!({ "type": "chat", "id": "c1", "op": "delete" }))
            .await;
        let reply = extension
            .expect("the reply", |m| m["type"] == "chat_reply")
            .await;
        assert_eq!(
            reply,
            json!({ "type": "chat_reply", "id": "c1", "ok": false, "error": "Not a chat request." })
        );

        extension
            .send(json!({ "type": "chat", "id": "c2", "op": "sessions", "instance": "main" }))
            .await;
        let reply = extension
            .expect("the reply", |m| m["type"] == "chat_reply")
            .await;
        assert_eq!(reply["error"], "Yarvis \"main\" isn't connected.");
    }

    #[tokio::test]
    async fn ends_with_an_error_on_a_corrupt_frame() {
        let dir = tempfile::tempdir().unwrap();
        let (mut to_host, host_stdin) = tokio::io::duplex(1 << 16);
        let (host_stdout, _from_host) = tokio::io::duplex(1 << 16);
        let host = tokio::spawn(run_with(
            host_stdin,
            host_stdout,
            dir.path().to_path_buf(),
            my_uid(),
        ));
        to_host.write_all(&u32::MAX.to_le_bytes()).await.unwrap();
        assert_eq!(host.await.unwrap(), 1);
    }
}
