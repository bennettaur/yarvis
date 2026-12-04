//! A fake provider on 127.0.0.1 that records every request and answers with
//! scripted replies, in order. The last reply repeats once the script runs out.

#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use futures_util::StreamExt;
use serde_json::Value;
use yarvis_llm::catalog::{ModelCapability, ModelInfo};
use yarvis_llm::registry::{
    CustomProvider, CustomProviderApiKind, CustomProviderSecrets, ProviderContext,
};

#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    /// The path and query, such as `/v1/responses`.
    pub path: String,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn json(value: Value) -> Self {
        Self::with_status(200, value)
    }

    pub fn with_status(status: u16, value: Value) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: serde_json::to_vec(&value).unwrap(),
        }
    }

    pub fn text(status: u16, text: &str) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), "text/plain".into())],
            body: text.as_bytes().to_vec(),
        }
    }

    /// An SSE stream of `data:` events, each with an `event:` line when named.
    pub fn sse(events: &[(Option<&str>, Value)]) -> Self {
        let mut body = String::new();
        for (name, data) in events {
            if let Some(name) = name {
                body.push_str(&format!("event: {name}\n"));
            }
            body.push_str(&format!("data: {data}\n\n"));
        }
        Self::raw_sse(body)
    }

    pub fn raw_sse(body: String) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".into(), "text/event-stream".into())],
            body: body.into_bytes(),
        }
    }

    /// Splits a stream like [`Reply::sse`]'s across several writes, so a
    /// client that parses only whole reads fails.
    pub fn sse_in_pieces(events: &[(Option<&str>, Value)]) -> Self {
        Self::sse(events).header(CHUNK_HEADER, "7")
    }

    pub fn bytes(content_type: &str, body: Vec<u8>) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".into(), content_type.into())],
            body,
        }
    }

    /// Sends the body in pieces of `size` bytes.
    pub fn in_pieces(self, size: usize) -> Self {
        self.header(CHUNK_HEADER, &size.to_string())
    }

    pub fn redirect(status: u16, location: &str) -> Self {
        Self {
            status,
            headers: vec![("location".into(), location.into())],
            body: Vec::new(),
        }
    }

    /// Holds the answer back this long before sending anything.
    pub fn after(self, delay: std::time::Duration) -> Self {
        let millis = delay.as_millis().to_string();
        self.header(DELAY_HEADER, &millis)
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

#[derive(Default)]
struct Script {
    replies: Vec<Reply>,
    requests: Vec<Recorded>,
}

#[derive(Clone)]
pub struct FakeServer {
    /// `http://127.0.0.1:<port>`, with no trailing slash.
    pub base: String,
    pub port: u16,
    script: Arc<Mutex<Script>>,
}

impl FakeServer {
    pub async fn start(replies: Vec<Reply>) -> Self {
        let script = Arc::new(Mutex::new(Script {
            replies,
            requests: Vec::new(),
        }));
        let app = Router::new().fallback(handle).with_state(script.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base: format!("http://127.0.0.1:{port}"),
            port,
            script,
        }
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.script.lock().unwrap().requests.clone()
    }

    pub fn request(&self, index: usize) -> Recorded {
        self.requests()
            .get(index)
            .cloned()
            .unwrap_or_else(|| panic!("no request {index}"))
    }
}

async fn handle(State(script): State<Arc<Mutex<Script>>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, usize::MAX).await.unwrap().to_vec();
    let reply = {
        let mut script = script.lock().unwrap();
        script.requests.push(Recorded {
            method: parts.method.to_string(),
            path: parts
                .uri
                .path_and_query()
                .map(|p| p.to_string())
                .unwrap_or_default(),
            headers: parts.headers,
            body,
        });
        let index = (script.requests.len() - 1).min(script.replies.len().saturating_sub(1));
        script.replies.get(index).cloned()
    };
    let Some(reply) = reply else {
        return Response::builder()
            .status(StatusCode::INTERNAL_SERVER_ERROR)
            .body(Body::from("no reply scripted"))
            .unwrap();
    };
    let mut builder = Response::builder().status(reply.status);
    let mut chunk_size = None;
    for (name, value) in &reply.headers {
        if name == DELAY_HEADER {
            let millis = value.parse::<u64>().unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(millis)).await;
            continue;
        }
        if name == CHUNK_HEADER {
            chunk_size = value.parse::<usize>().ok();
        } else {
            builder = builder.header(name, value);
        }
    }
    let Some(size) = chunk_size else {
        return builder.body(Body::from(reply.body)).unwrap();
    };
    let chunks: Vec<Vec<u8>> = reply.body.chunks(size).map(<[u8]>::to_vec).collect();
    let stream = futures_util::stream::iter(chunks).then(|chunk| async move {
        // Paced, so the client sees separate reads rather than one coalesced write.
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        Ok::<_, std::convert::Infallible>(chunk)
    });
    builder.body(Body::from_stream(stream)).unwrap()
}

/// Asks [`handle`] to send the body in pieces of this many bytes.
const CHUNK_HEADER: &str = "x-test-chunk-size";

/// Asks [`handle`] to wait this many milliseconds before answering.
const DELAY_HEADER: &str = "x-test-delay-ms";

pub fn model(id: &str, capabilities: &[ModelCapability]) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        capabilities: capabilities.to_vec(),
        compact_at_tokens: None,
    }
}

pub fn custom_provider(
    id: &str,
    kind: CustomProviderApiKind,
    base_url: &str,
    models: Vec<ModelInfo>,
) -> CustomProvider {
    CustomProvider {
        id: id.into(),
        name: id.into(),
        base_url: base_url.into(),
        api_kind: kind,
        models,
        header_names: Vec::new(),
    }
}

/// A context with no built-in keys, no AWS credentials, and these custom
/// providers, each with its secrets.
pub fn context(providers: Vec<(CustomProvider, CustomProviderSecrets)>) -> ProviderContext {
    let mut custom_secrets = HashMap::new();
    let mut custom_providers = Vec::new();
    for (provider, secrets) in providers {
        custom_secrets.insert(provider.id.clone(), secrets);
        custom_providers.push(provider);
    }
    ProviderContext {
        custom_providers,
        custom_secrets,
        ..ProviderContext::new()
    }
}

pub fn api_key(key: &str) -> CustomProviderSecrets {
    CustomProviderSecrets {
        api_key: Some(key.into()),
        headers: Default::default(),
    }
}
