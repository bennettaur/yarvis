//! The embedding clients against a fake server.

mod common;

use common::{FakeServer, Reply};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use yarvis_llm::embeddings::{GeminiEmbeddings, GeminiTaskType, OpenAiEmbeddings};
use yarvis_llm::http::default_http_client;

fn texts(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("text {i}")).collect()
}

fn refs(texts: &[String]) -> Vec<&str> {
    texts.iter().map(String::as_str).collect()
}

/// An OpenAI-style reply for `count` inputs, listed in reverse to check the
/// client orders by `index`. Each vector is `[first index, 0.5]`.
fn openai_reply(first: usize, count: usize) -> Value {
    let data: Vec<Value> = (0..count)
        .rev()
        .map(|i| json!({"object": "embedding", "index": i, "embedding": [(first + i) as f32, 0.5]}))
        .collect();
    json!({"object": "list", "data": data, "model": "qwen3-embedding", "usage": {"prompt_tokens": 1, "total_tokens": 1}})
}

fn openai(server: &FakeServer) -> OpenAiEmbeddings {
    OpenAiEmbeddings::new(
        default_http_client(),
        &format!("{}/v1", server.base),
        "qwen3-embedding",
        768,
        Some("sk-embed"),
        &[("X-Team".into(), "core".into())],
    )
    .unwrap()
}

#[tokio::test]
async fn openai_sends_the_model_inputs_and_dimension_and_orders_by_index() {
    let server = FakeServer::start(vec![Reply::json(openai_reply(0, 2))]).await;
    let vectors = openai(&server)
        .embed_many(&refs(&texts(2)), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(vectors, vec![vec![0.0, 0.5], vec![1.0, 0.5]]);
    let sent = server.request(0);
    assert_eq!(sent.path, "/v1/embeddings");
    assert_eq!(sent.header("authorization"), Some("Bearer sk-embed"));
    assert_eq!(sent.header("x-team"), Some("core"));
    assert_eq!(
        sent.json(),
        json!({
            "model": "qwen3-embedding",
            "input": ["text 0", "text 1"],
            "dimensions": 768,
            "encoding_format": "float"
        })
    );
}

#[tokio::test]
async fn openai_batches_a_hundred_texts_at_a_time() {
    let server = FakeServer::start(vec![
        Reply::json(openai_reply(0, 100)),
        Reply::json(openai_reply(100, 100)),
        Reply::json(openai_reply(200, 50)),
    ])
    .await;
    let vectors = openai(&server)
        .embed_many(&refs(&texts(250)), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(vectors.len(), 250);
    assert_eq!(vectors[249][0], 249.0);
    let sizes: Vec<usize> = server
        .requests()
        .iter()
        .map(|r| r.json()["input"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [100, 100, 50]);
}

#[tokio::test]
async fn openai_splits_a_batch_the_backend_refuses_as_too_large() {
    let server = FakeServer::start(vec![
        Reply::with_status(413, json!({"error": {"message": "too many inputs"}})),
        Reply::json(openai_reply(0, 2)),
        Reply::json(openai_reply(2, 1)),
    ])
    .await;
    let vectors = openai(&server)
        .embed_many(&refs(&texts(3)), &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        vectors.iter().map(|v| v[0]).collect::<Vec<_>>(),
        [0.0, 1.0, 2.0]
    );
    let inputs: Vec<Value> = server
        .requests()
        .iter()
        .map(|r| r.json()["input"].clone())
        .collect();
    assert_eq!(
        inputs,
        [
            json!(["text 0", "text 1", "text 2"]),
            json!(["text 0", "text 1"]),
            json!(["text 2"])
        ]
    );
}

#[tokio::test]
async fn openai_fails_a_single_text_the_backend_refuses() {
    let server = FakeServer::start(vec![Reply::with_status(
        400,
        json!({"error": {"message": "input too long"}}),
    )])
    .await;
    let error = openai(&server)
        .embed_many(&refs(&texts(1)), &CancellationToken::new())
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(400));
    assert!(error.to_string().contains("input too long"), "{error}");
}

#[tokio::test]
async fn openai_refuses_a_reply_missing_a_vector() {
    let server = FakeServer::start(vec![Reply::json(openai_reply(0, 1))]).await;
    let error = openai(&server)
        .embed_many(&refs(&texts(2)), &CancellationToken::new())
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("1 vectors for 2 texts"),
        "{error}"
    );
}

#[tokio::test]
async fn gemini_embeds_a_batch_with_the_task_type_and_dimension() {
    let server = FakeServer::start(vec![Reply::json(json!({
        "embeddings": [{"values": [0.1, 0.2]}, {"values": [0.3, 0.4]}]
    }))])
    .await;
    let gemini = GeminiEmbeddings::new(
        default_http_client(),
        Some(&format!("{}/v1beta", server.base)),
        "g-key",
        768,
    )
    .unwrap();
    let vectors = gemini
        .embed_many(
            &refs(&texts(2)),
            GeminiTaskType::RetrievalDocument,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(vectors, vec![vec![0.1, 0.2], vec![0.3, 0.4]]);
    let sent = server.request(0);
    assert_eq!(
        sent.path,
        "/v1beta/models/gemini-embedding-001:batchEmbedContents"
    );
    assert_eq!(sent.header("x-goog-api-key"), Some("g-key"));
    let request = |text: &str| {
        json!({
            "model": "models/gemini-embedding-001",
            "content": {"role": "user", "parts": [{"text": text}]},
            "outputDimensionality": 768,
            "taskType": "RETRIEVAL_DOCUMENT"
        })
    };
    assert_eq!(
        sent.json(),
        json!({"requests": [request("text 0"), request("text 1")]})
    );
}

#[tokio::test]
async fn gemini_embeds_a_query_with_the_query_task_type() {
    let server = FakeServer::start(vec![Reply::json(
        json!({"embeddings": [{"values": [1.0]}]}),
    )])
    .await;
    let gemini = GeminiEmbeddings::new(
        default_http_client(),
        Some(&format!("{}/v1beta", server.base)),
        "g-key",
        768,
    )
    .unwrap();
    let vector = gemini
        .embed(
            "where is it",
            GeminiTaskType::RetrievalQuery,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(vector, vec![1.0]);
    assert_eq!(
        server.request(0).json()["requests"][0]["taskType"],
        "RETRIEVAL_QUERY"
    );
}
