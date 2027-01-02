//! A gateway that echoes back the request it refused must not put the saved
//! key or a header value in an error, whichever client made the call.

mod common;

use std::collections::BTreeMap;

use common::{FakeServer, Reply, context, custom_provider, model};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use yarvis_llm::catalog::ModelCapability::Chat;
use yarvis_llm::complexity::ModelSelection;
use yarvis_llm::decision::{DecisionRequest, SystemOneDecision, decide};
use yarvis_llm::embeddings::OpenAiEmbeddings;
use yarvis_llm::error::{LlmError, client_error, describe_error, error_detail};
use yarvis_llm::generate::{GenerateOptions, generate_text};
use yarvis_llm::http::default_http_client;
use yarvis_llm::registry::{
    CustomProviderApiKind, CustomProviderSecrets, ProviderContext, resolve_model,
};
use yarvis_llm::system_one::NoulQuestion;
use yarvis_llm::types::{Message, ModelRequest};

/// Neither looks like a credential `redact_secrets` knows.
const KEY: &str = "plum/otter.4471";
const TENANT: &str = r#"{"tenant":"acme-9931"}"#;
/// Too short to replace inside a longer word.
const PIN: &str = "x7q";

fn secrets() -> CustomProviderSecrets {
    CustomProviderSecrets {
        api_key: Some(KEY.into()),
        headers: [
            ("X-Gateway".to_string(), TENANT.to_string()),
            ("X-Pin".to_string(), PIN.to_string()),
        ]
        .into(),
    }
}

fn refusal() -> String {
    format!("refused {KEY} for {TENANT} with pin {PIN}")
}

fn echo() -> Value {
    json!({ "error": { "message": refusal(), "type": format!("no-{KEY}") } })
}

async fn provider(kind: CustomProviderApiKind, reply: Reply) -> (FakeServer, ProviderContext) {
    let server = FakeServer::start(vec![reply]).await;
    let row = custom_provider("p", kind, &server.base, vec![model("m", &[Chat])]);
    (server, context(vec![(row, secrets())]))
}

/// Checks everything an error can be shown or logged as.
fn assert_scrubbed(error: &LlmError) {
    for text in [
        client_error(error),
        error_detail(error),
        describe_error(error),
        error.to_string(),
        format!("{error:?}"),
    ] {
        assert!(text.contains("refused [redacted] for"), "{text}");
        for secret in [KEY, "acme-9931", PIN] {
            assert!(!text.contains(secret), "{text}");
        }
    }
}

const CHAT_KINDS: [CustomProviderApiKind; 4] = [
    CustomProviderApiKind::Openai,
    CustomProviderApiKind::OpenaiChat,
    CustomProviderApiKind::Anthropic,
    CustomProviderApiKind::Ollama,
];

#[tokio::test]
async fn a_refused_chat_call_hides_the_saved_values() {
    for kind in CHAT_KINDS {
        let (_server, ctx) = provider(kind, Reply::with_status(401, echo())).await;
        let mut options = GenerateOptions::new(resolve_model(&ctx, "custom:p", "m", None).unwrap());
        options.messages = vec![Message::user("hi")];
        let error = generate_text(options).await.unwrap_err();
        assert_eq!(error.status(), Some(401));
        assert_scrubbed(&error);
    }
}

#[tokio::test]
async fn a_refused_stream_hides_the_saved_values() {
    for kind in CHAT_KINDS {
        let (_server, ctx) = provider(kind, Reply::with_status(401, echo())).await;
        let model = resolve_model(&ctx, "custom:p", "m", None).unwrap();
        let error = model
            .stream(&ModelRequest::default(), &CancellationToken::new())
            .await
            .err()
            .unwrap();
        assert_scrubbed(&error);
    }
}

#[tokio::test]
async fn an_error_inside_an_open_stream_hides_the_saved_values() {
    let (_server, ctx) = provider(
        CustomProviderApiKind::OpenaiChat,
        Reply::sse(&[(None, echo())]),
    )
    .await;
    let model = resolve_model(&ctx, "custom:p", "m", None).unwrap();
    let mut stream = model
        .stream(&ModelRequest::default(), &CancellationToken::new())
        .await
        .unwrap();
    let error = loop {
        match stream.next().await.expect("the stream fails") {
            Ok(_) => {}
            Err(error) => break error,
        }
    };
    assert_scrubbed(&error);
}

/// The error of a decision call.
async fn decision_error(kind: CustomProviderApiKind, reply: Reply) -> LlmError {
    let (_server, ctx) = provider(kind, reply).await;
    decide_error(&ctx).await
}

async fn decide_error(ctx: &ProviderContext) -> LlmError {
    decide::<bool>(
        ctx,
        &ModelSelection {
            provider: "custom:p".into(),
            model: "m".into(),
            effort: None,
        },
        DecisionRequest {
            system: "sys",
            prompt: "question",
            schema: &json!({ "type": "object" }),
            system_one: Some(SystemOneDecision {
                questions: BTreeMap::from([(
                    "ok".to_string(),
                    NoulQuestion {
                        instructions: "Is it ok?".into(),
                        criteria: None,
                    },
                )]),
                to_answer: Box::new(|_| true),
            }),
            ollama_max_tokens: None,
            max_retries: Some(0),
            timeout: None,
            cancel: CancellationToken::new(),
        },
    )
    .await
    .unwrap_err()
}

async fn embedding_error(reply: Reply) -> LlmError {
    let server = FakeServer::start(vec![reply]).await;
    let headers: Vec<(String, String)> = secrets().headers.into_iter().collect();
    OpenAiEmbeddings::new(
        default_http_client(),
        &server.base,
        "m",
        768,
        Some(KEY),
        &headers,
    )
    .unwrap()
    .embed_many(&["text"], &CancellationToken::new())
    .await
    .unwrap_err()
}

#[tokio::test]
async fn a_refused_decision_or_embedding_hides_the_saved_values() {
    let refusal = Reply::with_status(401, echo());
    for error in [
        decision_error(CustomProviderApiKind::Ollama, refusal.clone()).await,
        decision_error(CustomProviderApiKind::Systemone, refusal.clone()).await,
        embedding_error(refusal).await,
    ] {
        assert_scrubbed(&error);
    }
}

#[tokio::test]
async fn an_answer_of_the_wrong_shape_hides_the_saved_values() {
    // A gateway can answer 200 with its refusal, which is then kept whole.
    let answer = Reply::json(echo());
    for error in [
        decision_error(CustomProviderApiKind::Ollama, answer.clone()).await,
        decision_error(CustomProviderApiKind::Systemone, answer.clone()).await,
        embedding_error(answer).await,
    ] {
        assert!(matches!(error, LlmError::InvalidResponse { .. }), "{error}");
        for text in [error_detail(&error), describe_error(&error)] {
            assert!(text.contains("refused [redacted] for"), "{text}");
            for secret in [KEY, "acme-9931", PIN] {
                assert!(!text.contains(secret), "{text}");
            }
        }
    }
}

#[tokio::test]
async fn a_decision_that_doesnt_fit_hides_the_saved_values() {
    // The parse error quotes the string the model answered with.
    let message = json!({ "role": "assistant", "content": json!(refusal()).to_string() });
    for (kind, reply) in [
        (
            CustomProviderApiKind::Ollama,
            json!({ "message": message, "done": true }),
        ),
        (
            CustomProviderApiKind::OpenaiChat,
            json!({ "choices": [{ "index": 0, "message": message, "finish_reason": "stop" }] }),
        ),
    ] {
        let error = decision_error(kind, Reply::json(reply)).await;
        assert!(error.to_string().contains("didn't fit"), "{error}");
        assert_scrubbed(&error);
    }
}

#[tokio::test]
async fn a_decision_error_hides_a_saved_content_type() {
    let server = FakeServer::start(vec![Reply::text(415, "refused application/plum-otter")]).await;
    let kind = CustomProviderApiKind::Systemone;
    let row = custom_provider("p", kind, &server.base, vec![model("m", &[Chat])]);
    let secrets = CustomProviderSecrets {
        api_key: None,
        headers: [("Content-Type".into(), "application/plum-otter".into())].into(),
    };
    let error = decide_error(&context(vec![(row, secrets)])).await;
    assert_eq!(error.message(), "refused [redacted]");
}

#[tokio::test]
async fn a_decision_error_keeps_the_content_type_it_names() {
    let reply = Reply::text(415, "expected application/json");
    let error = decision_error(CustomProviderApiKind::Systemone, reply).await;
    assert_eq!(error.message(), "expected application/json");
}
