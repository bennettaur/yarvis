//! The decision model against fake System One, Ollama and chat servers.

mod common;

use std::collections::BTreeMap;
use std::time::Duration;

use common::{FakeServer, Reply, context, custom_provider, model};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use yarvis_llm::catalog::ModelCapability::{Chat, Decision};
use yarvis_llm::complexity::ModelSelection;
use yarvis_llm::decision::{
    DecisionMode, DecisionModelConfig, DecisionModelConfigPatch, DecisionRequest,
    SystemOneDecision, TrialMode, decide, resolve_decision_model,
};
use yarvis_llm::error::{LlmError, TransportKind};
use yarvis_llm::http::{HttpClient, default_http_client};
use yarvis_llm::ollama::{OllamaChatRequest, OllamaMessage, OllamaOptions, ollama_chat};
use yarvis_llm::registry::{
    BuiltInSecrets, CustomProviderApiKind, CustomProviderSecrets, DirectTarget, Endpoints,
    ProviderContext,
};
use yarvis_llm::system_one::{NoulCriteria, NoulQuestion};

#[derive(Debug, PartialEq, Deserialize)]
struct Verdict {
    ok: bool,
}

fn schema() -> Value {
    json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"]})
}

fn selection(provider: &str, model: &str) -> ModelSelection {
    ModelSelection {
        provider: provider.into(),
        model: model.into(),
        effort: None,
    }
}

fn request<'a>(
    schema: &'a Value,
    system_one: Option<SystemOneDecision<Verdict>>,
) -> DecisionRequest<'a, Verdict> {
    DecisionRequest {
        system: "sys",
        prompt: "question",
        schema,
        system_one,
        ollama_max_tokens: None,
        max_retries: None,
        timeout: None,
        cancel: CancellationToken::new(),
    }
}

fn system_one() -> SystemOneDecision<Verdict> {
    SystemOneDecision {
        questions: BTreeMap::from([(
            "ok".to_string(),
            NoulQuestion {
                instructions: "Is it ok?".into(),
                criteria: None,
            },
        )]),
        to_answer: Box::new(|p| Verdict {
            ok: p.get("ok").copied().unwrap_or(0.0) > 0.5,
        }),
    }
}

fn secrets() -> CustomProviderSecrets {
    CustomProviderSecrets {
        api_key: Some("sk-test".into()),
        headers: [("X-Team".to_string(), "core".to_string())].into(),
    }
}

async fn provider(
    kind: CustomProviderApiKind,
    model_id: &str,
    replies: Vec<Reply>,
    secrets: CustomProviderSecrets,
) -> (FakeServer, yarvis_llm::registry::ProviderContext) {
    let server = FakeServer::start(replies).await;
    let row = custom_provider(
        "p",
        kind,
        &format!("{}/", server.base),
        vec![model(model_id, &[Chat])],
    );
    (server, context(vec![(row, secrets)]))
}

#[test]
fn is_off_with_no_model_before_anything_is_saved() {
    let config: DecisionModelConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(config, DecisionModelConfig::default());
    assert!(config.model.is_none() && config.auto_approve_tools == DecisionMode::Off);
}

#[test]
fn keeps_the_model_when_only_auto_mode_is_toggled() {
    let saved = DecisionModelConfig::default()
        .apply(
            serde_json::from_value(json!({"model": {"provider": "custom:abc", "model": "jev"}}))
                .unwrap(),
        )
        .apply(DecisionModelConfigPatch {
            auto_approve_tools: Some(DecisionMode::On),
            ..Default::default()
        });
    assert_eq!(
        serde_json::to_value(&saved).unwrap(),
        json!({
            "model": {"provider": "custom:abc", "model": "jev"},
            "autoApproveTools": "on",
            "autoApproveHeadsDown": "off",
            "routeComplexity": false,
            "pickSpecialists": false,
            "triageAttention": "off",
            "decideMemory": "off",
            "reviewTriage": "off",
            "checkWebPages": false,
        })
    );
    let cleared = saved.apply(serde_json::from_value(json!({"model": null})).unwrap());
    assert!(cleared.model.is_none());
    assert_eq!(cleared.auto_approve_tools, DecisionMode::On);
}

#[test]
fn review_triage_can_be_tried_but_not_switched_on() {
    let patch = |mode: &str| {
        serde_json::from_value::<DecisionModelConfigPatch>(json!({ "reviewTriage": mode }))
    };
    let trial = DecisionModelConfig::default().apply(patch("trial").unwrap());
    assert_eq!(trial.review_triage, TrialMode::Trial);
    let kept = trial.apply(DecisionModelConfigPatch::default());
    assert_eq!(kept.review_triage, TrialMode::Trial);
    assert!(patch("on").is_err());
}

#[test]
fn reads_auto_mode_as_saved_and_sent_while_it_was_a_checkbox() {
    let saved: DecisionModelConfig =
        serde_json::from_value(json!({"autoApproveTools": true, "autoApproveHeadsDown": false}))
            .unwrap();
    assert_eq!(saved.auto_approve_tools, DecisionMode::On);
    assert_eq!(saved.auto_approve_heads_down, DecisionMode::Off);
    let patched = saved.apply(
        serde_json::from_value(json!({"autoApproveTools": false, "autoApproveHeadsDown": "trial"}))
            .unwrap(),
    );
    assert_eq!(patched.auto_approve_tools, DecisionMode::Off);
    assert_eq!(patched.auto_approve_heads_down, DecisionMode::Trial);
}

#[test]
fn resolves_only_a_saved_model_tagged_decision_on_an_available_provider() {
    let row = custom_provider(
        "s",
        CustomProviderApiKind::Openai,
        "https://gateway.example.com",
        vec![model("judge", &[Decision]), model("chatty", &[Chat])],
    );
    let ctx = context(vec![(row, CustomProviderSecrets::default())]);
    let judge = selection("custom:s", "judge");
    assert_eq!(resolve_decision_model(&ctx, Some(&judge)), Some(judge));
    assert_eq!(
        resolve_decision_model(&ctx, Some(&selection("custom:s", "chatty"))),
        None
    );
    assert_eq!(resolve_decision_model(&ctx, None), None);
}

#[tokio::test]
async fn system_one_posts_the_prompt_as_state_with_the_questions_and_maps_the_answers() {
    let (server, ctx) = provider(
        CustomProviderApiKind::Systemone,
        "nimble",
        vec![Reply::json(json!({
            "model": "nimble",
            "answers": {"ok": {"noul": 0.9}},
            "usage": {"input_tokens": 10, "output_tokens": 1}
        }))],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let answer = decide(
        &ctx,
        &selection("custom:p", "nimble"),
        request(&schema, Some(system_one())),
    )
    .await
    .unwrap();
    assert_eq!(answer, Verdict { ok: true });
    let sent = server.request(0);
    assert_eq!(sent.path, "/v1/systemone");
    assert_eq!(
        sent.json(),
        json!({
            "model": "nimble",
            "state": "question",
            "questions": {"ok": {"type": "noul", "instructions": "Is it ok?"}}
        })
    );
}

#[tokio::test]
async fn system_one_sends_the_providers_api_key_and_custom_headers() {
    let (server, ctx) = provider(
        CustomProviderApiKind::Systemone,
        "nimble",
        vec![Reply::json(json!({"answers": {"ok": {"noul": 0.9}}}))],
        secrets(),
    )
    .await;
    let schema = schema();
    decide(
        &ctx,
        &selection("custom:p", "nimble"),
        request(&schema, Some(system_one())),
    )
    .await
    .unwrap();
    let sent = server.request(0);
    assert_eq!(sent.header("authorization"), Some("Bearer sk-test"));
    assert_eq!(sent.header("x-team"), Some("core"));
}

#[tokio::test]
async fn system_one_errors_when_an_answer_is_missing() {
    let (_server, ctx) = provider(
        CustomProviderApiKind::Systemone,
        "nimble",
        vec![Reply::json(json!({"answers": {}}))],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let error = decide(
        &ctx,
        &selection("custom:p", "nimble"),
        request(&schema, Some(system_one())),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("no answer for ok"), "{error}");
}

#[tokio::test]
async fn system_one_refuses_a_decision_with_no_questions() {
    let (server, ctx) = provider(
        CustomProviderApiKind::Systemone,
        "nimble",
        vec![Reply::json(json!({}))],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let error = decide(
        &ctx,
        &selection("custom:p", "nimble"),
        request(&schema, None),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("System One"), "{error}");
    assert!(server.requests().is_empty());
}

/// A context whose built-in Gemini provider is the fake server.
async fn gemini(replies: Vec<Reply>) -> (FakeServer, ProviderContext) {
    let server = FakeServer::start(replies).await;
    let ctx = ProviderContext {
        secrets: BuiltInSecrets {
            gemini_api_key: Some("AIza-test".into()),
            ..Default::default()
        },
        endpoints: Endpoints {
            gemini: format!("{}/v1beta", server.base),
            ..Default::default()
        },
        ..ProviderContext::new()
    };
    (server, ctx)
}

#[test]
fn offers_the_gemini_decision_models_only_once_a_gemini_key_is_saved() {
    let pick = selection("gemini", "gemini-decision-2");
    let mut ctx = ProviderContext::new();
    assert_eq!(resolve_decision_model(&ctx, Some(&pick)), None);
    ctx.secrets.gemini_api_key = Some("AIza-test".into());
    assert_eq!(resolve_decision_model(&ctx, Some(&pick)), Some(pick));
}

// Option names can hold a `.`, which Gemini refuses in a question key.
#[tokio::test]
async fn gemini_posts_the_questions_to_the_decisions_api_and_maps_the_answers_back() {
    let (server, ctx) = gemini(vec![Reply::json(json!({
        "answers": {
            "q0": {"type": "noul", "noul": 0.004, "confidence": 0.996},
            "q1": {"type": "noul", "noul": 0.97, "confidence": 0.97}
        },
        "usage": {"total_input_tokens": 100, "total_output_tokens": 0, "total_tokens": 100}
    }))])
    .await;
    let question = |instructions: &str, criteria| NoulQuestion {
        instructions: instructions.into(),
        criteria,
    };
    let questions = BTreeMap::from([
        ("v1.0".to_string(), question("Is it v1.0?", None)),
        (
            "v2.0".to_string(),
            question(
                "Is it v2.0?",
                Some(NoulCriteria {
                    yes: "It is.".into(),
                    no: "It isn't.".into(),
                }),
            ),
        ),
    ]);
    let schema = schema();
    let answer = decide(
        &ctx,
        &selection("gemini", "gemini-decision-2"),
        request(
            &schema,
            Some(SystemOneDecision {
                questions,
                to_answer: Box::new(|p| Verdict {
                    ok: p["v1.0"] == 0.004 && p["v2.0"] == 0.97,
                }),
            }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(answer, Verdict { ok: true });
    let sent = server.request(0);
    assert_eq!(sent.path, "/v1beta/decisions");
    assert_eq!(sent.header("x-goog-api-key"), Some("AIza-test"));
    assert_eq!(
        sent.json(),
        json!({
            "model": "gemini-decision-2",
            "input": "question",
            "questions": {
                "q0": {"type": "noul", "instructions": "Is it v1.0?"},
                "q1": {
                    "type": "noul",
                    "instructions": "Is it v2.0?",
                    "criteria": {
                        "true_description": "It is.",
                        "false_description": "It isn't."
                    }
                }
            }
        })
    );
}

#[tokio::test]
async fn gemini_errors_on_a_missing_or_impossible_answer() {
    for (answers, problem) in [
        (json!({}), "no answer for ok"),
        (json!({"q0": {"noul": 1.2}}), "outside 0..1 for ok"),
    ] {
        let (_server, ctx) = gemini(vec![Reply::json(json!({ "answers": answers }))]).await;
        let schema = schema();
        let error = decide(
            &ctx,
            &selection("gemini", "gemini-decision-2"),
            request(&schema, Some(system_one())),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains(problem), "{error}");
    }
}

#[tokio::test]
async fn gemini_reports_a_safety_block_with_its_message() {
    let (_server, ctx) = gemini(vec![Reply::text(
        400,
        r#"{"error":{"code":"safety","message":"Request blocked due to safety violations."}}"#,
    )])
    .await;
    let schema = schema();
    let error = decide(
        &ctx,
        &selection("gemini", "gemini-decision-2"),
        request(&schema, Some(system_one())),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status(), Some(400));
    assert!(error.to_string().contains("safety violations"), "{error}");
}

#[tokio::test]
async fn gemini_refuses_a_decision_with_no_questions() {
    let (server, ctx) = gemini(vec![Reply::json(json!({}))]).await;
    let schema = schema();
    let error = decide(
        &ctx,
        &selection("gemini", "gemini-decision-2"),
        request(&schema, None),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("Gemini Decision"), "{error}");
    assert!(server.requests().is_empty());
}

// A Gemini chat model tagged `decision` still answers to a schema.
#[tokio::test]
async fn a_gemini_chat_model_judges_through_generate_content() {
    let (server, ctx) = gemini(vec![Reply::json(json!({
        "candidates": [{
            "content": {"role": "model", "parts": [{"text": "{\"ok\":true}"}]},
            "finishReason": "STOP"
        }]
    }))])
    .await;
    let schema = schema();
    let answer = decide(
        &ctx,
        &selection("gemini", "gemini-3.5-flash"),
        request(&schema, Some(system_one())),
    )
    .await
    .unwrap();
    assert_eq!(answer, Verdict { ok: true });
    assert_eq!(
        server.request(0).path,
        "/v1beta/models/gemini-3.5-flash:generateContent"
    );
}

#[tokio::test]
async fn ollama_posts_to_api_chat_with_the_schema_as_format_and_parses_the_answer() {
    let (server, ctx) = provider(
        CustomProviderApiKind::Ollama,
        "jev",
        vec![Reply::json(
            json!({"message": {"role": "assistant", "content": "{\"ok\":true}"}}),
        )],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let answer = decide(&ctx, &selection("custom:p", "jev"), request(&schema, None))
        .await
        .unwrap();
    assert_eq!(answer, Verdict { ok: true });
    let sent = server.request(0);
    assert_eq!(sent.path, "/api/chat");
    assert_eq!(
        sent.json(),
        json!({
            "model": "jev",
            "messages": [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "question"}
            ],
            "format": schema,
            "stream": false,
            "options": {"num_ctx": 8192, "num_predict": 256, "temperature": 0.0}
        })
    );
}

#[tokio::test]
async fn ollama_caps_the_reply_at_a_verdicts_length_unless_the_caller_allows_more() {
    let (server, ctx) = provider(
        CustomProviderApiKind::Ollama,
        "jev",
        vec![Reply::json(
            json!({"message": {"content": "{\"ok\":true}"}}),
        )],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let pick = selection("custom:p", "jev");
    decide(&ctx, &pick, request(&schema, None)).await.unwrap();
    decide(
        &ctx,
        &pick,
        DecisionRequest {
            ollama_max_tokens: Some(1024),
            ..request(&schema, None)
        },
    )
    .await
    .unwrap();
    let caps: Vec<Value> = server
        .requests()
        .iter()
        .map(|r| r.json()["options"]["num_predict"].clone())
        .collect();
    assert_eq!(caps, [json!(256), json!(1024)]);
}

#[tokio::test]
async fn ollama_errors_when_the_answer_does_not_fit_the_type() {
    let (_server, ctx) = provider(
        CustomProviderApiKind::Ollama,
        "jev",
        vec![Reply::json(
            json!({"message": {"content": "{\"ok\":\"yes\"}"}}),
        )],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    assert!(
        decide(&ctx, &selection("custom:p", "jev"), request(&schema, None))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn ollama_sends_the_providers_api_key_and_custom_headers() {
    let (server, ctx) = provider(
        CustomProviderApiKind::Ollama,
        "jev",
        vec![Reply::json(
            json!({"message": {"content": "{\"ok\":true}"}}),
        )],
        secrets(),
    )
    .await;
    let schema = schema();
    decide(&ctx, &selection("custom:p", "jev"), request(&schema, None))
        .await
        .unwrap();
    let sent = server.request(0);
    assert_eq!(sent.header("authorization"), Some("Bearer sk-test"));
    assert_eq!(sent.header("x-team"), Some("core"));
}

// The body is the user's conversation, so it never follows a redirect elsewhere.
#[tokio::test]
async fn ollama_refuses_a_redirect_to_another_origin() {
    let (server, ctx) = provider(
        CustomProviderApiKind::Ollama,
        "jev",
        vec![Reply::redirect(307, "http://localhost:9999/x")],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let error = decide(&ctx, &selection("custom:p", "jev"), request(&schema, None))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("another origin"), "{error}");
    assert_eq!(server.requests().len(), 1);
}

#[tokio::test]
async fn ollama_follows_a_same_origin_redirect_and_keeps_the_body_on_307() {
    let (server, ctx) = provider(
        CustomProviderApiKind::Ollama,
        "jev",
        vec![
            Reply::redirect(307, "/moved/api/chat"),
            Reply::json(json!({"message": {"content": "{\"ok\":false}"}})),
        ],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let answer = decide(&ctx, &selection("custom:p", "jev"), request(&schema, None))
        .await
        .unwrap();
    assert_eq!(answer, Verdict { ok: false });
    let second = server.request(1);
    assert_eq!(second.path, "/moved/api/chat");
    assert_eq!(second.method, "POST");
    assert_eq!(second.json()["model"], "jev");
}

#[tokio::test]
async fn ollama_errors_on_an_error_status_with_the_code_and_body() {
    let (_server, ctx) = provider(
        CustomProviderApiKind::Ollama,
        "jev",
        vec![Reply::text(404, "model not found")],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let error = decide(&ctx, &selection("custom:p", "jev"), request(&schema, None))
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(404));
    assert!(error.to_string().contains("model not found"), "{error}");
}

#[tokio::test]
async fn a_chat_model_answers_to_the_schema_through_its_native_structured_output() {
    let (server, ctx) = provider(
        CustomProviderApiKind::OpenaiChat,
        "judge",
        vec![Reply::json(json!({
            "id": "c", "object": "chat.completion", "created": 0, "model": "judge",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "{\"ok\":true}"}, "finish_reason": "stop"}]
        }))],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let answer = decide(
        &ctx,
        &selection("custom:p", "judge"),
        request(&schema, None),
    )
    .await
    .unwrap();
    assert_eq!(answer, Verdict { ok: true });
    let body = server.request(0).json();
    assert_eq!(body["response_format"]["type"], "json_schema");
    assert_eq!(body["response_format"]["json_schema"]["schema"], schema);
    assert_eq!(
        body["messages"][0],
        json!({"role": "system", "content": "sys"})
    );
}

fn target(url: String) -> DirectTarget {
    DirectTarget {
        url,
        headers: Vec::new(),
        model: "jev".into(),
    }
}

async fn chat_once(
    http: &HttpClient,
    url: String,
) -> Result<yarvis_llm::ollama::OllamaChatReply, yarvis_llm::error::LlmError> {
    let target = target(url);
    let cancel = CancellationToken::new();
    ollama_chat(
        http,
        OllamaChatRequest {
            target: &target,
            messages: &[OllamaMessage::new("user", "hi")],
            format: &json!({"type": "object"}),
            options: OllamaOptions {
                num_ctx: 1024,
                num_predict: 64,
                temperature: None,
            },
            timeout: Duration::from_secs(1),
            cancel: &cancel,
        },
    )
    .await
}

// A provider's base URL gets the static check when it is saved and when a
// chat turn reaches it, so a LAN hostname that works for chat works here too.
#[tokio::test]
async fn ollama_chat_reaches_a_host_by_name_without_resolving_it_first() {
    let server = FakeServer::start(vec![Reply::json(
        json!({"message": {"content": "{\"ok\":true}"}, "done_reason": "stop"}),
    )])
    .await;
    let http = HttpClient::from_builder(
        reqwest::Client::builder()
            // An HTTP proxy in the environment would get the name instead of
            // the pinned address.
            .no_proxy()
            .resolve(
                "gpu-box.invalid",
                std::net::SocketAddr::from(([127, 0, 0, 1], server.port)),
            ),
    )
    .unwrap();
    let reply = chat_once(
        &http,
        format!("http://gpu-box.invalid:{}/api/chat", server.port),
    )
    .await
    .unwrap();
    assert_eq!(reply.content, "{\"ok\":true}");
    assert!(!reply.truncated);
}

#[tokio::test]
async fn ollama_chat_still_refuses_a_private_address_written_as_a_literal() {
    let error = chat_once(
        &default_http_client(),
        "http://192.168.1.5:11434/api/chat".into(),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("private address"), "{error}");
}

#[tokio::test]
async fn ollama_chat_says_when_the_reply_stopped_at_the_output_limit() {
    let server = FakeServer::start(vec![Reply::json(
        json!({"message": {"content": "{"}, "done_reason": "length"}),
    )])
    .await;
    let reply = chat_once(&default_http_client(), format!("{}/api/chat", server.base))
        .await
        .unwrap();
    assert!(reply.truncated);
}

// The redirect check is only worth anything if reqwest never follows one on
// its own, whatever the caller's builder said.
#[tokio::test]
async fn ollama_chat_refuses_a_cross_origin_redirect_even_from_a_following_client() {
    let elsewhere =
        FakeServer::start(vec![Reply::json(json!({"message": {"content": "{}"}}))]).await;
    let server = FakeServer::start(vec![Reply::redirect(
        307,
        &format!(
            "{}/api/chat",
            elsewhere.base.replace("127.0.0.1", "localhost")
        ),
    )])
    .await;
    let http = HttpClient::from_builder(
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::limited(5)),
    )
    .unwrap();
    let error = chat_once(&http, format!("{}/api/chat", server.base))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("another origin"), "{error}");
    assert!(elsewhere.requests().is_empty());
}

fn chat_answer(content: &str) -> Reply {
    Reply::json(json!({
        "id": "c", "object": "chat.completion", "created": 0, "model": "judge",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": content}, "finish_reason": "stop"}]
    }))
}

#[tokio::test]
async fn takes_an_answer_wrapped_in_one_json_fence() {
    let (_server, ctx) = provider(
        CustomProviderApiKind::OpenaiChat,
        "judge",
        vec![chat_answer("```json\n{\"ok\":true}\n```")],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let answer = decide(
        &ctx,
        &selection("custom:p", "judge"),
        request(&schema, None),
    )
    .await
    .unwrap();
    assert_eq!(answer, Verdict { ok: true });
}

#[tokio::test]
async fn still_refuses_a_fenced_answer_of_the_wrong_shape() {
    let (_server, ctx) = provider(
        CustomProviderApiKind::OpenaiChat,
        "judge",
        vec![chat_answer("```json\n{\"ok\":\"yes\"}\n```")],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let error = decide(
        &ctx,
        &selection("custom:p", "judge"),
        request(&schema, None),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, LlmError::InvalidResponse { .. }),
        "{error:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_decision_past_its_deadline_is_a_timeout_not_a_cancellation() {
    let (_server, ctx) = provider(
        CustomProviderApiKind::OpenaiChat,
        "judge",
        vec![chat_answer("{\"ok\":true}").after(Duration::from_secs(3600))],
        CustomProviderSecrets::default(),
    )
    .await;
    let schema = schema();
    let request = request(&schema, None);
    let caller = request.cancel.clone();
    let error = decide(&ctx, &selection("custom:p", "judge"), request)
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            LlmError::Transport {
                kind: TransportKind::Timeout,
                ..
            }
        ),
        "{error:?}"
    );
    // What a caller that sets no timeout gets.
    let message = "the decision model gave no answer within 20s";
    assert!(error.to_string().contains(message), "{error}");
    assert!(!caller.is_cancelled());
}
