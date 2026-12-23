//! Relays the side panel's chat to a server's `/browser/chat` routes.
//!
//! The extension asks for one operation at a time and the host turns it into
//! a fixed request, so the panel can reach these routes and no others. A
//! turn's server-sent events are passed back one native message each, as
//! they arrive.

use serde::Serialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::instances::Instance;

#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    pub method: reqwest::Method,
    pub path: String,
    pub body: Option<Value>,
    pub stream: bool,
}

fn is_uuid(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.len() == 5
        && groups
            .iter()
            .zip([8, 4, 4, 4, 12])
            .all(|(group, len)| group.len() == len && group.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Tool call ids are provider-made (`toolu_…`, `call_…`); nothing that could
/// change the path.
fn is_tool_call_id(id: &str) -> bool {
    (1..=200).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// `None` for anything the panel isn't allowed to ask for.
pub fn chat_request(message: &Value) -> Option<ChatRequest> {
    let uuid_field = |name: &str| {
        message
            .get(name)
            .and_then(Value::as_str)
            .filter(|id| is_uuid(id))
    };
    let session_id = || uuid_field("sessionId");
    let listen_id = || uuid_field("listenId");
    match message.get("op")?.as_str()? {
        "sessions" => Some(ChatRequest {
            method: reqwest::Method::GET,
            path: "/browser/chat/sessions".into(),
            body: None,
            stream: false,
        }),
        "create_session" => Some(ChatRequest {
            method: reqwest::Method::POST,
            path: "/browser/chat/sessions".into(),
            body: Some(json!({ "title": message.get("title").filter(|t| t.is_string()) })),
            stream: false,
        }),
        "messages" => Some(ChatRequest {
            method: reqwest::Method::GET,
            path: format!("/browser/chat/sessions/{}/messages", session_id()?),
            body: None,
            stream: false,
        }),
        "send" => {
            let session_id = session_id()?;
            let text = message.get("message").filter(|m| m.is_string())?;
            let mut body = json!({ "sessionId": session_id, "message": text });
            if let Some(tab) = message.get("tab") {
                body["tab"] = tab.clone();
            }
            if message.get("meeting") == Some(&Value::Bool(true)) {
                body["meeting"] = json!(true);
            }
            Some(ChatRequest {
                method: reqwest::Method::POST,
                path: "/browser/chat".into(),
                body: Some(body),
                stream: true,
            })
        }
        "approve" => {
            let id = message
                .get("toolCallId")
                .and_then(Value::as_str)
                .filter(|id| is_tool_call_id(id))?;
            let approved = message.get("approved")?.as_bool()?;
            Some(ChatRequest {
                method: reqwest::Method::POST,
                path: format!("/browser/chat/approvals/{id}"),
                body: Some(json!({ "approved": approved })),
                stream: false,
            })
        }
        "listen" => Some(ChatRequest {
            method: reqwest::Method::POST,
            path: "/browser/chat/listen".into(),
            body: None,
            stream: true,
        }),
        "audio" => Some(ChatRequest {
            method: reqwest::Method::POST,
            path: format!("/browser/chat/listen/{}/audio", listen_id()?),
            body: Some(json!({ "pcm": message.get("pcm").filter(|p| p.is_string())? })),
            stream: false,
        }),
        "finish_listening" => Some(ChatRequest {
            method: reqwest::Method::POST,
            path: format!("/browser/chat/listen/{}/finish", listen_id()?),
            body: None,
            stream: false,
        }),
        _ => None,
    }
}

/// Splits a text/event-stream into the JSON payloads of its `data:` lines.
#[derive(Default)]
pub struct SseDecoder {
    buffered: String,
}

impl SseDecoder {
    pub fn push(&mut self, text: &str) -> Vec<Value> {
        self.buffered.push_str(&text.replace("\r\n", "\n"));
        let mut events = Vec::new();
        while let Some(end) = self.buffered.find("\n\n") {
            let block: String = self.buffered.drain(..end + 2).collect();
            let data = block[..end]
                .split('\n')
                .filter_map(|line| line.strip_prefix("data:"))
                .map(str::trim_start)
                .collect::<Vec<_>>()
                .join("\n");
            // A malformed event is dropped; the turn's own done or error still follows.
            if !data.is_empty()
                && let Ok(event) = serde_json::from_str(&data)
            {
                events.push(event);
            }
        }
        events
    }
}

/// Decodes UTF-8 that may arrive split mid-character across chunks.
#[derive(Default)]
struct Utf8Stream {
    pending: Vec<u8>,
}

impl Utf8Stream {
    fn push(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let valid = match std::str::from_utf8(&self.pending) {
            Ok(_) => self.pending.len(),
            // An incomplete character at the end waits for the next chunk.
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => self.pending.len(),
        };
        let text = String::from_utf8_lossy(&self.pending[..valid]).into_owned();
        self.pending.drain(..valid);
        text
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatReply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ChatReply {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(error.into()),
        }
    }
}

/// Runs one operation against `instance`. A streamed turn calls `on_event`
/// for each event and returns once the stream ends. `Err` when the server
/// couldn't be reached or `cancel` fired.
pub async fn relay_chat(
    http: &reqwest::Client,
    instance: &Instance,
    request: &ChatRequest,
    mut on_event: impl FnMut(Value),
    cancel: &CancellationToken,
) -> Result<ChatReply, String> {
    let relay = async {
        let mut builder = http
            .request(
                request.method.clone(),
                format!("http://127.0.0.1:{}{}", instance.port, request.path),
            )
            .bearer_auth(&instance.token);
        if let Some(body) = &request.body {
            builder = builder.json(body);
        }
        let mut response = builder.send().await.map_err(|e| e.to_string())?;
        let status = response.status();
        if !status.is_success() {
            let body: Option<Value> = response.json().await.ok();
            let error = body
                .as_ref()
                .and_then(|b| b.get("error"))
                .and_then(Value::as_str)
                .map_or_else(
                    || format!("Yarvis answered {}.", status.as_u16()),
                    str::to_string,
                );
            return Ok(ChatReply::failed(error));
        }
        if !request.stream {
            let data = response.json::<Value>().await.map_err(|e| e.to_string())?;
            return Ok(ChatReply {
                ok: true,
                data: Some(data),
                error: None,
            });
        }
        // A turn that fails inside the stream closes it without a word, which
        // must not look like a reply that was just empty.
        let mut ended = false;
        let mut text = Utf8Stream::default();
        let mut events = SseDecoder::default();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
            for event in events.push(&text.push(&chunk)) {
                if matches!(
                    event.get("type").and_then(Value::as_str),
                    Some("done" | "error")
                ) {
                    ended = true;
                }
                on_event(event);
            }
        }
        Ok(if ended {
            ChatReply {
                ok: true,
                data: None,
                error: None,
            }
        } else {
            ChatReply::failed("The turn ended without an answer.")
        })
    };
    tokio::select! {
        reply = relay => reply,
        _ = cancel.cancelled() => Err("cancelled".into()),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::Router;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::any;

    use super::*;

    const SESSION: &str = "6f1c2a8e-4b1d-4c3a-9e2f-0a1b2c3d4e5f";

    mod chat_request {
        use super::*;

        #[test]
        fn maps_each_panel_operation_onto_a_fixed_route() {
            let sessions = chat_request(&json!({ "op": "sessions" })).unwrap();
            assert_eq!(sessions.method, reqwest::Method::GET);
            assert_eq!(sessions.path, "/browser/chat/sessions");
            assert_eq!(
                chat_request(&json!({ "op": "messages", "sessionId": SESSION }))
                    .unwrap()
                    .path,
                format!("/browser/chat/sessions/{SESSION}/messages")
            );
            assert_eq!(
                chat_request(
                    &json!({ "op": "send", "sessionId": SESSION, "message": "hi", "tab": { "tabId": 1 } })
                ),
                Some(ChatRequest {
                    method: reqwest::Method::POST,
                    path: "/browser/chat".into(),
                    body: Some(
                        json!({ "sessionId": SESSION, "message": "hi", "tab": { "tabId": 1 } })
                    ),
                    stream: true,
                })
            );
        }

        #[test]
        fn passes_captured_audio_to_the_capture_it_names() {
            let audio = chat_request(&json!({ "op": "audio", "listenId": SESSION, "pcm": "AAA=" }));
            assert_eq!(
                audio,
                Some(ChatRequest {
                    method: reqwest::Method::POST,
                    path: format!("/browser/chat/listen/{SESSION}/audio"),
                    body: Some(json!({ "pcm": "AAA=" })),
                    stream: false,
                })
            );
            assert_eq!(
                chat_request(&json!({ "op": "finish_listening", "listenId": SESSION }))
                    .unwrap()
                    .path,
                format!("/browser/chat/listen/{SESSION}/finish")
            );
            assert!(chat_request(&json!({ "op": "listen" })).unwrap().stream);
            assert_eq!(
                chat_request(&json!({ "op": "audio", "listenId": "../x", "pcm": "AAA=" })),
                None
            );
            assert_eq!(
                chat_request(&json!({ "op": "audio", "listenId": SESSION })),
                None
            );
        }

        #[test]
        fn marks_a_captured_message_as_meeting_speech() {
            let said =
                json!({ "op": "send", "sessionId": SESSION, "message": "hi", "meeting": true });
            assert_eq!(
                chat_request(&said).unwrap().body,
                Some(json!({ "sessionId": SESSION, "message": "hi", "meeting": true }))
            );
        }

        #[test]
        fn sends_an_approval_to_the_call_it_names() {
            assert_eq!(
                chat_request(
                    &json!({ "op": "approve", "toolCallId": "toolu_01AB", "approved": false })
                ),
                Some(ChatRequest {
                    method: reqwest::Method::POST,
                    path: "/browser/chat/approvals/toolu_01AB".into(),
                    body: Some(json!({ "approved": false })),
                    stream: false,
                })
            );
        }

        #[test]
        fn refuses_an_unknown_operation_or_a_session_id_that_could_change_the_path() {
            assert_eq!(chat_request(&json!({ "op": "delete" })), None);
            assert_eq!(
                chat_request(&json!({ "op": "messages", "sessionId": "../../api/tasks" })),
                None
            );
            assert_eq!(
                chat_request(&json!({ "op": "send", "sessionId": "nope", "message": "hi" })),
                None
            );
            assert_eq!(
                chat_request(&json!({ "op": "approve", "toolCallId": "../x", "approved": true })),
                None
            );
            assert_eq!(
                chat_request(
                    &json!({ "op": "approve", "toolCallId": "toolu_1", "approved": "yes" })
                ),
                None
            );
            assert_eq!(chat_request(&Value::Null), None);
        }
    }

    mod sse_decoder {
        use super::*;

        #[test]
        fn reassembles_events_split_across_chunks() {
            let mut decoder = SseDecoder::default();
            assert!(decoder.push("data: {\"type\":\"del").is_empty());
            assert_eq!(
                decoder.push("ta\",\"text\":\"hi\"}\n\ndata: {\"type\":\"done\"}\n\n"),
                [
                    json!({ "type": "delta", "text": "hi" }),
                    json!({ "type": "done" })
                ]
            );
        }

        #[test]
        fn drops_an_event_that_isnt_json() {
            assert!(SseDecoder::default().push("data: nope\n\n").is_empty());
        }
    }

    #[test]
    fn keeps_a_character_split_across_chunks_whole() {
        let mut stream = Utf8Stream::default();
        let bytes = "é".as_bytes();
        assert_eq!(stream.push(&bytes[..1]), "");
        assert_eq!(stream.push(&bytes[1..]), "é");
    }

    /// A server that answers every request with `status` and `body`, and
    /// records the authorization header and path it saw.
    async fn serve(
        status: StatusCode,
        content_type: &'static str,
        body: &'static str,
    ) -> (Instance, Arc<Mutex<Vec<(String, String)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        let app = Router::new().route(
            "/{*path}",
            any(move |uri: axum::http::Uri, headers: HeaderMap| {
                let record = record.clone();
                async move {
                    let auth = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    record.lock().unwrap().push((uri.path().to_string(), auth));
                    (status, [("content-type", content_type)], body).into_response()
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let instance = Instance {
            name: "main".into(),
            port,
            token: "browser-token".into(),
            pid: 1,
        };
        (instance, seen)
    }

    async fn relay(
        instance: &Instance,
        request: &ChatRequest,
        events: &mut Vec<Value>,
    ) -> ChatReply {
        relay_chat(
            &reqwest::Client::new(),
            instance,
            request,
            |event| events.push(event),
            &CancellationToken::new(),
        )
        .await
        .unwrap()
    }

    mod relay_chat {
        use super::*;

        fn send() -> ChatRequest {
            chat_request(&json!({ "op": "send", "sessionId": SESSION, "message": "hi" })).unwrap()
        }

        #[tokio::test]
        async fn sends_the_scoped_token_and_streams_each_event_back() {
            yarvis_llm::http::ensure_crypto_provider();
            let (instance, seen) = serve(
                StatusCode::OK,
                "text/event-stream",
                "data: {\"type\":\"delta\",\"text\":\"a\"}\n\ndata: {\"type\":\"done\"}\n\n",
            )
            .await;
            let mut events = Vec::new();
            let reply = relay(&instance, &send(), &mut events).await;
            assert_eq!(
                reply,
                ChatReply {
                    ok: true,
                    data: None,
                    error: None
                }
            );
            assert_eq!(
                events,
                [
                    json!({ "type": "delta", "text": "a" }),
                    json!({ "type": "done" })
                ]
            );
            assert_eq!(
                seen.lock().unwrap().as_slice(),
                [(
                    "/browser/chat".to_string(),
                    "Bearer browser-token".to_string()
                )]
            );
        }

        #[tokio::test]
        async fn fails_a_turn_whose_stream_ends_without_done_or_error() {
            yarvis_llm::http::ensure_crypto_provider();
            let (instance, _) = serve(
                StatusCode::OK,
                "text/event-stream",
                "data: {\"type\":\"delta\",\"text\":\"a\"}\n\n",
            )
            .await;
            let reply = relay(&instance, &send(), &mut Vec::new()).await;
            assert_eq!(
                reply,
                ChatReply::failed("The turn ended without an answer.")
            );
        }

        #[tokio::test]
        async fn returns_the_body_of_a_request_that_isnt_streamed() {
            yarvis_llm::http::ensure_crypto_provider();
            let body = "[{\"id\":\"6f1c2a8e-4b1d-4c3a-9e2f-0a1b2c3d4e5f\"}]";
            let (instance, _) = serve(StatusCode::OK, "application/json", body).await;
            let request = chat_request(&json!({ "op": "sessions" })).unwrap();
            let reply = relay(&instance, &request, &mut Vec::new()).await;
            assert_eq!(
                reply,
                ChatReply {
                    ok: true,
                    data: Some(json!([{ "id": SESSION }])),
                    error: None
                }
            );
        }

        #[tokio::test]
        async fn names_the_status_when_the_error_isnt_json() {
            yarvis_llm::http::ensure_crypto_provider();
            let (instance, _) =
                serve(StatusCode::INTERNAL_SERVER_ERROR, "text/plain", "boom").await;
            let request = chat_request(&json!({ "op": "sessions" })).unwrap();
            let reply = relay(&instance, &request, &mut Vec::new()).await;
            assert_eq!(reply, ChatReply::failed("Yarvis answered 500."));
        }

        #[tokio::test]
        async fn passes_the_servers_error_back() {
            yarvis_llm::http::ensure_crypto_provider();
            let (instance, _) = serve(
                StatusCode::BAD_REQUEST,
                "application/json",
                "{\"error\":\"No LLM provider is configured.\"}",
            )
            .await;
            let request = chat_request(&json!({ "op": "sessions" })).unwrap();
            let reply = relay(&instance, &request, &mut Vec::new()).await;
            assert_eq!(reply, ChatReply::failed("No LLM provider is configured."));
        }
    }
}
