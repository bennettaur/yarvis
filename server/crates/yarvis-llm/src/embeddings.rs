//! Embedding clients: any OpenAI-compatible `/embeddings` endpoint, and
//! Gemini's `embedContent`. Choosing one, and normalizing or storing what it
//! returns, is the caller's.

use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::LlmError;
use crate::generate::with_retries;
use crate::http::{HttpClient, header_map, join_url, json_body, post, read_json};
use crate::providers::gemini::{self, model_path};
use crate::scrub::SavedValues;

/// Most texts in one request. OpenAI takes 2048, but a gateway can front a
/// model with a much lower cap (Vertex's gemini-embedding-001 takes 250), and
/// Gemini's own batch endpoint takes 100.
pub const BATCH_SIZE: usize = 100;

/// Retries of a call that failed transiently, as for a model call.
const MAX_RETRIES: u32 = 2;

/// An OpenAI-compatible endpoint: the user's proxy, or a local Ollama server
/// (`http://localhost:11434/v1`, no key needed).
pub struct OpenAiEmbeddings {
    http: HttpClient,
    url: String,
    headers: HeaderMap,
    saved: SavedValues,
    model: String,
    /// Asked for with the `dimensions` parameter. Models that support
    /// Matryoshka truncation (Qwen3, OpenAI text-embedding-3) honor it, and
    /// LiteLLM maps it to Gemini's `output_dimensionality`.
    dimensions: u32,
}

#[derive(Serialize)]
struct OpenAiBody<'a> {
    model: &'a str,
    input: &'a [&'a str],
    dimensions: u32,
    encoding_format: &'static str,
}

#[derive(Deserialize)]
struct OpenAiResponse {
    data: Vec<OpenAiEmbedding>,
}

#[derive(Deserialize)]
struct OpenAiEmbedding {
    #[serde(default)]
    index: Option<usize>,
    embedding: Vec<f32>,
}

impl OpenAiEmbeddings {
    pub fn new(
        http: HttpClient,
        base_url: &str,
        model: &str,
        dimensions: u32,
        api_key: Option<&str>,
        headers: &[(String, String)],
    ) -> Result<Self, LlmError> {
        let saved = SavedValues::new(
            api_key
                .into_iter()
                .chain(headers.iter().map(|(_, value)| value.as_str())),
        );
        let bearer = api_key
            .filter(|k| !k.is_empty())
            .map(|k| format!("Bearer {k}"));
        let headers = header_map(
            bearer
                .as_deref()
                .map(|b| ("authorization", b))
                .into_iter()
                .chain(headers.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
        )?;
        Ok(Self {
            http,
            url: join_url(base_url, "embeddings"),
            headers,
            saved,
            model: model.to_string(),
            dimensions,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn dimensions(&self) -> u32 {
        self.dimensions
    }

    /// Embeds `texts` in order, [`BATCH_SIZE`] at a time.
    pub async fn embed_many(
        &self,
        texts: &[&str],
        cancel: &CancellationToken,
    ) -> Result<Vec<Vec<f32>>, LlmError> {
        let mut vectors = Vec::with_capacity(texts.len());
        for batch in texts.chunks(BATCH_SIZE) {
            vectors.extend(self.embed_batch(batch, cancel).await?);
        }
        Ok(vectors)
    }

    /// Embeds texts in one request. When the backend refuses the batch, splits
    /// it in half and embeds each half the same way. Gateways word a
    /// too-many-inputs refusal differently, so any 400 or 413 counts; a 400
    /// unrelated to size still fails once the batch is down to one text.
    async fn embed_batch(
        &self,
        texts: &[&str],
        cancel: &CancellationToken,
    ) -> Result<Vec<Vec<f32>>, LlmError> {
        let mut pending = vec![texts];
        let mut vectors = Vec::with_capacity(texts.len());
        while let Some(batch) = pending.pop() {
            match self.request(batch, cancel).await {
                Ok(batch_vectors) => vectors.extend(batch_vectors),
                Err(error) if batch.len() > 1 && matches!(error.status(), Some(400 | 413)) => {
                    let (head, tail) = batch.split_at(batch.len().div_ceil(2));
                    // A stack: the head is popped, and so embedded, first.
                    pending.push(tail);
                    pending.push(head);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(vectors)
    }

    async fn request(
        &self,
        texts: &[&str],
        cancel: &CancellationToken,
    ) -> Result<Vec<Vec<f32>>, LlmError> {
        let body = json_body(&OpenAiBody {
            model: &self.model,
            input: texts,
            dimensions: self.dimensions,
            encoding_format: "float",
        })
        .map_err(|e| LlmError::Config(e.to_string()))?;
        let mut parsed: OpenAiResponse = with_retries(MAX_RETRIES, cancel, || async {
            let response = post(
                &self.http,
                &self.url,
                self.headers.clone(),
                body.clone(),
                cancel,
            )
            .await?;
            read_json(response, &self.url, cancel).await
        })
        .await
        .map_err(|e| self.saved.scrub_error(e))?;
        // Batches are joined by position, so one missing vector would shift
        // every later one onto the wrong text.
        if parsed.data.len() != texts.len() {
            return Err(LlmError::invalid_response(format!(
                "embeddings endpoint returned {} vectors for {} texts",
                parsed.data.len(),
                texts.len()
            )));
        }
        parsed.data.sort_by_key(|e| e.index);
        Ok(parsed.data.into_iter().map(|e| e.embedding).collect())
    }
}

/// Gemini's retrieval roles. Documents and queries embed differently so the
/// two compare well in cosine space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GeminiTaskType {
    RetrievalDocument,
    RetrievalQuery,
}

pub const GEMINI_EMBEDDING_MODEL: &str = "gemini-embedding-001";

/// Gemini's gemini-embedding-* models, whose Matryoshka vectors are truncated
/// to `dimensions` by the API. A truncated vector is not unit-length.
pub struct GeminiEmbeddings {
    http: HttpClient,
    base_url: String,
    headers: HeaderMap,
    model: String,
    dimensions: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GeminiRequest<'a> {
    model: &'a str,
    content: GeminiContent<'a>,
    output_dimensionality: u32,
    task_type: GeminiTaskType,
}

#[derive(Serialize)]
struct GeminiContent<'a> {
    role: &'static str,
    parts: [GeminiPart<'a>; 1],
}

#[derive(Serialize)]
struct GeminiPart<'a> {
    text: &'a str,
}

#[derive(Serialize)]
struct GeminiBatch<'a> {
    requests: Vec<GeminiRequest<'a>>,
}

#[derive(Deserialize)]
struct GeminiBatchResponse {
    embeddings: Vec<GeminiValues>,
}

#[derive(Deserialize)]
struct GeminiValues {
    values: Vec<f32>,
}

impl GeminiEmbeddings {
    pub fn new(
        http: HttpClient,
        base_url: Option<&str>,
        api_key: &str,
        dimensions: u32,
    ) -> Result<Self, LlmError> {
        Ok(Self {
            http,
            base_url: base_url
                .unwrap_or(gemini::DEFAULT_BASE_URL)
                .trim_end_matches('/')
                .to_string(),
            headers: header_map([("x-goog-api-key", api_key)])?,
            model: model_path(GEMINI_EMBEDDING_MODEL).into_owned(),
            dimensions,
        })
    }

    pub fn dimensions(&self) -> u32 {
        self.dimensions
    }

    /// Embeds `texts` in order, [`BATCH_SIZE`] at a time.
    pub async fn embed_many(
        &self,
        texts: &[&str],
        task_type: GeminiTaskType,
        cancel: &CancellationToken,
    ) -> Result<Vec<Vec<f32>>, LlmError> {
        let url = format!("{}/{}:batchEmbedContents", self.base_url, self.model);
        let mut vectors = Vec::with_capacity(texts.len());
        for batch in texts.chunks(BATCH_SIZE) {
            let body = json_body(&GeminiBatch {
                requests: batch
                    .iter()
                    .map(|text| GeminiRequest {
                        model: &self.model,
                        content: GeminiContent {
                            role: "user",
                            parts: [GeminiPart { text }],
                        },
                        output_dimensionality: self.dimensions,
                        task_type,
                    })
                    .collect(),
            })?;
            let parsed: GeminiBatchResponse = with_retries(MAX_RETRIES, cancel, || async {
                let response =
                    post(&self.http, &url, self.headers.clone(), body.clone(), cancel).await?;
                read_json(response, &url, cancel).await
            })
            .await?;
            if parsed.embeddings.len() != batch.len() {
                return Err(LlmError::invalid_response(format!(
                    "Gemini returned {} vectors for {} texts",
                    parsed.embeddings.len(),
                    batch.len()
                )));
            }
            vectors.extend(parsed.embeddings.into_iter().map(|e| e.values));
        }
        Ok(vectors)
    }

    pub async fn embed(
        &self,
        text: &str,
        task_type: GeminiTaskType,
        cancel: &CancellationToken,
    ) -> Result<Vec<f32>, LlmError> {
        let mut vectors = self.embed_many(&[text], task_type, cancel).await?;
        Ok(vectors.pop().unwrap_or_default())
    }
}

/// Scales a vector to unit length so cosine similarity is a dot product. A
/// zero vector is returned unchanged.
pub fn l2_normalize(mut vector: Vec<f32>) -> Vec<f32> {
    let norm = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        vector.iter_mut().for_each(|v| *v /= norm);
    }
    vector
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_to_unit_length_and_leaves_zero_alone() {
        assert_eq!(l2_normalize(vec![3.0, 4.0]), vec![0.6, 0.8]);
        assert_eq!(l2_normalize(vec![0.0, 0.0]), vec![0.0, 0.0]);
    }
}
