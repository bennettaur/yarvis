//! A `PrCodeSource` held in memory and a scripted model, for tests of the
//! code that reads a pull request through one: evidence, asks, tours and
//! guided reviews.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use yarvis_llm::error::LlmError;
use yarvis_llm::model::{LanguageModel, ModelStream};
use yarvis_llm::types::{
    AssistantPart, FinishReason, ModelEvent, ModelRequest, ModelResponse, ToolCall, Usage,
};

use yarvis_forge::types::pr::AllPrFiles;

use super::source::{CodeHit, DirEntry, PrCodeSource, PrSourceError, SourceResult, Upstack};
use super::types::{
    CheckAnnotation, CheckItem, CheckRunOutput, PrDetail, PrFile, PrRef, ScanAlert, TicketRef,
};

type Answer<T> = Box<dyn Fn() -> Result<T, PrSourceError> + Send + Sync>;
type ById<T> = Box<dyn Fn(i64) -> Result<T, PrSourceError> + Send + Sync>;

/// Each capability answers from its field. Calls to `file_diff` and
/// `check_run_annotations` are recorded, so a test can say what was read.
pub struct FakeSource {
    pub pr_ref: PrRef,
    pub detail: PrDetail,
    pub files: Vec<PrFile>,
    /// File contents at the head, by path; a missing path reads as "".
    pub contents: HashMap<String, String>,
    /// Patches `file_diff` returns, by path; `None` is a file the provider
    /// sends no patch for. A missing path fails the read.
    pub diffs: HashMap<String, Option<String>>,
    /// The CI checks, when they differ from `detail.checks` (Azure's policies).
    pub ci_checks: Option<Vec<CheckItem>>,
    pub outputs: Answer<Option<Vec<CheckRunOutput>>>,
    pub annotations: ById<Vec<CheckAnnotation>>,
    pub alerts: Answer<Option<Vec<ScanAlert>>>,
    pub diff_reads: Mutex<Vec<String>>,
    pub annotation_reads: Mutex<Vec<i64>>,
}

/// A PR detail with nothing in it but `head_sha` and `title`.
pub fn detail(head_sha: &str, title: &str) -> PrDetail {
    serde_json::from_value(json!({
        "number": 1, "title": title, "body": "", "state": "OPEN", "draft": false,
        "author": "someone", "baseRef": "main", "headRef": "feature", "fromFork": false,
        "headSha": head_sha, "additions": 0, "deletions": 0, "mergeable": "MERGEABLE",
        "hasConflicts": false, "mergeMethods": [], "autoMergeEnabled": false,
        "canEnableAutoMerge": false, "canDisableAutoMerge": false, "checks": [],
        "reviewThreads": [], "reviewers": [],
    }))
    .expect("a PrDetail")
}

impl FakeSource {
    pub fn new(detail: PrDetail) -> Self {
        Self {
            pr_ref: PrRef::Github {
                owner: "o".into(),
                repo: "r".into(),
                number: 1,
            },
            detail,
            files: Vec::new(),
            contents: HashMap::new(),
            diffs: HashMap::new(),
            ci_checks: None,
            outputs: Box::new(|| Ok(Some(Vec::new()))),
            annotations: Box::new(|_| Ok(Vec::new())),
            alerts: Box::new(|| Ok(Some(Vec::new()))),
            diff_reads: Mutex::default(),
            annotation_reads: Mutex::default(),
        }
    }
}

fn ready<'a, T: Send + 'a>(value: Result<T, PrSourceError>) -> SourceResult<'a, T> {
    Box::pin(async move { value })
}

impl PrCodeSource for FakeSource {
    fn pr_ref(&self) -> &PrRef {
        &self.pr_ref
    }

    fn detail(&self) -> SourceResult<'_, PrDetail> {
        ready(Ok(self.detail.clone()))
    }

    fn files(&self) -> SourceResult<'_, AllPrFiles> {
        ready(Ok(AllPrFiles {
            files: self.files.clone(),
            incomplete: false,
        }))
    }

    fn file_diff<'a>(&'a self, path: &'a str) -> SourceResult<'a, PrFile> {
        self.diff_reads.lock().unwrap().push(path.to_string());
        let found = self.diffs.get(path).map(|patch| PrFile {
            filename: path.to_string(),
            previous_filename: None,
            status: "modified".into(),
            additions: 0,
            deletions: 0,
            patch: patch.clone(),
        });
        ready(found.ok_or_else(|| PrSourceError::Failed(format!("no diff for {path}"))))
    }

    fn read_file<'a>(&'a self, path: &'a str) -> SourceResult<'a, String> {
        ready(Ok(self.contents.get(path).cloned().unwrap_or_default()))
    }

    fn list_dir<'a>(&'a self, _path: &'a str) -> SourceResult<'a, Vec<DirEntry>> {
        ready(Ok(Vec::new()))
    }

    fn search_code<'a>(
        &'a self,
        _query: &'a str,
        _limit: Option<u32>,
    ) -> SourceResult<'a, Option<Vec<CodeHit>>> {
        ready(Ok(Some(Vec::new())))
    }

    fn search_scope(&self) -> &'static str {
        ""
    }

    fn ci_checks(&self) -> SourceResult<'_, Vec<CheckItem>> {
        let checks = self
            .ci_checks
            .clone()
            .unwrap_or_else(|| self.detail.checks.clone());
        ready(Ok(checks))
    }

    fn check_run_outputs<'a>(
        &'a self,
        _head_sha: &'a str,
    ) -> SourceResult<'a, Option<Vec<CheckRunOutput>>> {
        ready((self.outputs)())
    }

    fn check_run_annotations(&self, check_run_id: i64) -> SourceResult<'_, Vec<CheckAnnotation>> {
        self.annotation_reads.lock().unwrap().push(check_run_id);
        ready((self.annotations)(check_run_id))
    }

    fn code_scanning_alerts(&self) -> SourceResult<'_, Option<Vec<ScanAlert>>> {
        ready((self.alerts)())
    }

    fn linked_tickets(&self) -> SourceResult<'_, Vec<TicketRef>> {
        ready(Ok(Vec::new()))
    }

    fn upstack_layers(&self) -> SourceResult<'_, Option<Upstack>> {
        ready(Ok(None))
    }
}

/// One answer a [`ScriptedModel`] gives.
#[derive(Clone)]
pub enum Reply {
    Parts(Vec<AssistantPart>, FinishReason),
    Fail(LlmError),
}

/// A reply that only says `text`.
pub fn says(text: &str) -> Reply {
    Reply::Parts(
        vec![AssistantPart::Text { text: text.into() }],
        FinishReason::Stop,
    )
}

/// A reply that makes these tool calls.
pub fn calls(calls: &[(&str, &str, Value)]) -> Reply {
    Reply::Parts(
        calls
            .iter()
            .map(|(id, name, input)| tool_call(id, name, input.clone()))
            .collect(),
        FinishReason::ToolCalls,
    )
}

pub fn tool_call(id: &str, name: &str, input: Value) -> AssistantPart {
    AssistantPart::ToolCall(ToolCall {
        id: id.into(),
        name: name.into(),
        input,
        signature: None,
        item_id: None,
    })
}

type Script = Box<dyn Fn(usize, &ModelRequest) -> Reply + Send + Sync>;

/// A model that answers from a script and keeps every request it was sent.
pub struct ScriptedModel {
    script: Script,
    pub requests: Mutex<Vec<ModelRequest>>,
}

impl ScriptedModel {
    /// Answers call `n` (from 1) with `script(n, request)`.
    pub fn new(
        script: impl Fn(usize, &ModelRequest) -> Reply + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            script: Box::new(script),
            requests: Mutex::default(),
        })
    }

    /// Answers each call with the next reply, the last one repeating. Tool
    /// call ids get the call's number appended, so a repeated reply doesn't
    /// reuse one.
    pub fn replies(replies: Vec<Reply>) -> Arc<Self> {
        Self::new(
            move |n, _| match replies[n.min(replies.len()) - 1].clone() {
                Reply::Parts(parts, finish) => Reply::Parts(
                    parts
                        .into_iter()
                        .map(|part| match part {
                            AssistantPart::ToolCall(mut call) => {
                                call.id = format!("{}-{n}", call.id);
                                AssistantPart::ToolCall(call)
                            }
                            other => other,
                        })
                        .collect(),
                    finish,
                ),
                fail => fail,
            },
        )
    }

    pub fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// Every request's messages, as JSON text, for checking what was sent.
    pub fn sent(&self, call: usize) -> String {
        let requests = self.requests.lock().unwrap();
        serde_json::to_string(requests[call].messages.as_ref()).unwrap()
    }

    fn answer(&self, request: &ModelRequest) -> Result<ModelResponse, LlmError> {
        let n = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request.clone());
            requests.len()
        };
        match (self.script)(n, request) {
            Reply::Parts(content, finish_reason) => Ok(ModelResponse {
                content,
                finish_reason,
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    ..Usage::default()
                },
            }),
            Reply::Fail(error) => Err(error),
        }
    }
}

impl LanguageModel for ScriptedModel {
    fn provider(&self) -> &str {
        "scripted"
    }

    fn model_id(&self) -> &str {
        "scripted"
    }

    fn generate<'a>(
        &'a self,
        request: &'a ModelRequest,
        _cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelResponse, LlmError>> {
        let answer = self.answer(request);
        Box::pin(async move { answer })
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        _cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelStream, LlmError>> {
        let answer = self.answer(request);
        Box::pin(async move {
            let response = answer?;
            let mut events: Vec<Result<ModelEvent, LlmError>> = response
                .content
                .into_iter()
                .filter_map(|part| match part {
                    AssistantPart::Text { text } => Some(Ok(ModelEvent::TextDelta(text))),
                    AssistantPart::ToolCall(call) => Some(Ok(ModelEvent::ToolCall(call))),
                    AssistantPart::Reasoning(_) => None,
                })
                .collect();
            events.push(Ok(ModelEvent::Finish {
                finish_reason: response.finish_reason,
                usage: response.usage,
            }));
            Ok(futures_util::stream::iter(events).boxed())
        })
    }
}

/// One answer a [`FakeOllama`] gives.
#[derive(Clone)]
pub enum OllamaReply {
    /// A chat reply with this content and `done_reason`.
    Says(String, &'static str),
    /// Any other response, as a status and body.
    Raw(u16, String),
}

/// Ollama's `/api/chat` on loopback, answering each call with the next reply
/// (the last one repeating) and keeping every request body.
pub struct FakeOllama {
    /// The chat endpoint's full URL.
    pub url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

type OllamaScript = (Vec<OllamaReply>, Arc<Mutex<Vec<Value>>>);

impl FakeOllama {
    pub async fn start(replies: Vec<OllamaReply>) -> Self {
        use axum::extract::State;
        use axum::response::IntoResponse;

        async fn chat(
            State(script): State<Arc<OllamaScript>>,
            body: axum::body::Bytes,
        ) -> axum::response::Response {
            let (replies, bodies) = &*script;
            let n = {
                let mut bodies = bodies.lock().unwrap();
                bodies.push(serde_json::from_slice(&body).unwrap_or(Value::Null));
                bodies.len()
            };
            match replies[n.min(replies.len()) - 1].clone() {
                OllamaReply::Says(content, done_reason) => axum::Json(json!({
                    "message": { "role": "assistant", "content": content },
                    "done_reason": done_reason,
                }))
                .into_response(),
                OllamaReply::Raw(status, body) => (
                    axum::http::StatusCode::from_u16(status).unwrap(),
                    [("content-type", "application/json")],
                    body,
                )
                    .into_response(),
            }
        }

        let bodies = Arc::new(Mutex::new(Vec::new()));
        let app = axum::Router::new()
            .route("/api/chat", axum::routing::post(chat))
            .with_state(Arc::new((replies, bodies.clone())));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            url: format!("http://127.0.0.1:{port}/api/chat"),
            bodies,
        }
    }

    pub fn calls(&self) -> usize {
        self.bodies.lock().unwrap().len()
    }

    pub fn body(&self, call: usize) -> Value {
        self.bodies.lock().unwrap()[call].clone()
    }

    pub fn messages(&self, call: usize) -> Vec<Value> {
        self.body(call)["messages"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }
}
