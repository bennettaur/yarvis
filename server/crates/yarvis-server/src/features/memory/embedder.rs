//! Turns text into a vector for similarity search, and picks which embedder
//! is active.

use std::sync::Mutex;

use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use yarvis_llm::embeddings::{
    GEMINI_EMBEDDING_MODEL, GeminiEmbeddings, GeminiTaskType, OpenAiEmbeddings, l2_normalize,
};
use yarvis_llm::error::LlmError;
use yarvis_llm::http::default_http_client;
use yarvis_llm::url_safety::{OutboundUrlOptions, validate_outbound_url};

use super::debug::{
    DebugScope, memory_debug, memory_debug_enabled, trace_embed_call, vector_summary,
};
use super::embeddings_config::{EmbeddingsConfig, get_embeddings_config};
use super::{EMBED_DIM, utf16_len};
use crate::AppState;
use crate::embeddings_secrets::embeddings_credentials;
use crate::error::ApiError;
use crate::features::llm::secret_or_env;
use crate::settings::SectionError;

/// Which model produced a vector. Stamped onto every memory so a switch of
/// embedder can be detected: vectors from different models (or dimensions)
/// aren't comparable, so recall needs a re-embed before it means anything
/// again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbedderIdentity {
    pub kind: String,
    pub model: String,
    pub dim: i64,
}

pub enum Embedder {
    /// Deterministic and offline: hashes words into buckets, so texts sharing
    /// words land close in cosine space. Crude, but it needs no key and is
    /// reproducible for tests.
    Hash,
    /// Gemini's gemini-embedding-* family, truncated to [`EMBED_DIM`].
    /// Documents and queries use different retrieval task types so the two
    /// embed into a compatible space.
    Gemini(GeminiEmbeddings),
    /// Any OpenAI-compatible `/embeddings` endpoint: the user's proxy or a
    /// local Ollama server.
    OpenAiCompatible(OpenAiEmbeddings),
}

impl Embedder {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Hash => "hash",
            Self::Gemini(_) => "gemini",
            Self::OpenAiCompatible(_) => "openai-compatible",
        }
    }

    pub fn dimensions(&self) -> usize {
        match self {
            Self::Hash => EMBED_DIM,
            Self::Gemini(e) => e.dimensions() as usize,
            Self::OpenAiCompatible(e) => e.dimensions() as usize,
        }
    }

    pub fn identity(&self) -> EmbedderIdentity {
        let model = match self {
            Self::Hash => "hash",
            Self::Gemini(_) => GEMINI_EMBEDDING_MODEL,
            Self::OpenAiCompatible(e) => e.model(),
        };
        EmbedderIdentity {
            kind: self.kind().into(),
            model: model.into(),
            dim: self.dimensions() as i64,
        }
    }

    /// Embeds a document being stored.
    pub async fn embed(&self, text: &str) -> Result<Vec<f32>, LlmError> {
        match self {
            Self::Gemini(_) => {
                self.gemini_one(text, GeminiTaskType::RetrievalDocument)
                    .await
            }
            _ => self.embed_query(text).await,
        }
    }

    /// Embeds a search query. Only Gemini embeds a query differently from a
    /// document.
    pub async fn embed_query(&self, text: &str) -> Result<Vec<f32>, LlmError> {
        match self {
            Self::Hash => Ok(hash_embed(text)),
            Self::Gemini(_) => self.gemini_one(text, GeminiTaskType::RetrievalQuery).await,
            Self::OpenAiCompatible(e) => {
                let texts = [text];
                let mut vectors = trace_embed_call(
                    || {
                        format!(
                            "openai-compatible embed model={} dims={} chars={}",
                            e.model(),
                            e.dimensions(),
                            utf16_len(text)
                        )
                    },
                    e.embed_many(&texts, &CancellationToken::new()),
                    |v| first_summary(v),
                )
                .await?;
                Ok(vectors.pop().unwrap_or_default())
            }
        }
    }

    /// Embeds many documents, in as few provider calls as the backend accepts.
    pub async fn embed_many(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>, LlmError> {
        match self {
            Self::Hash => Ok(texts.iter().map(|t| hash_embed(t)).collect()),
            Self::Gemini(e) => {
                let vectors = trace_embed_call(
                    || {
                        format!(
                            "gemini embedMany model={GEMINI_EMBEDDING_MODEL} task=RETRIEVAL_DOCUMENT count={}",
                            texts.len()
                        )
                    },
                    e.embed_many(
                        texts,
                        GeminiTaskType::RetrievalDocument,
                        &CancellationToken::new(),
                    ),
                    |v| first_summary(v),
                )
                .await?;
                // A vector truncated below the native size isn't unit-length,
                // and cosine search wants it to be.
                Ok(vectors.into_iter().map(l2_normalize).collect())
            }
            Self::OpenAiCompatible(e) => {
                trace_embed_call(
                    || {
                        format!(
                            "openai-compatible embedMany model={} dims={} count={}",
                            e.model(),
                            e.dimensions(),
                            texts.len()
                        )
                    },
                    e.embed_many(texts, &CancellationToken::new()),
                    |v| first_summary(v),
                )
                .await
            }
        }
    }

    async fn gemini_one(&self, text: &str, task: GeminiTaskType) -> Result<Vec<f32>, LlmError> {
        let Self::Gemini(e) = self else {
            unreachable!("only called for Gemini");
        };
        let task_name = match task {
            GeminiTaskType::RetrievalDocument => "RETRIEVAL_DOCUMENT",
            GeminiTaskType::RetrievalQuery => "RETRIEVAL_QUERY",
        };
        trace_embed_call(
            || {
                format!(
                    "gemini embed model={GEMINI_EMBEDDING_MODEL} task={task_name} chars={}",
                    utf16_len(text)
                )
            },
            async {
                Ok(l2_normalize(
                    e.embed(text, task, &CancellationToken::new()).await?,
                ))
            },
            |v| vector_summary(v),
        )
        .await
    }
}

fn first_summary(vectors: &[Vec<f32>]) -> String {
    format!(
        "count={} {}",
        vectors.len(),
        vectors
            .first()
            .map_or_else(|| "empty".to_string(), |v| vector_summary(v))
    )
}

/// The hash embedder's vector: FNV-1a over each lowercase ASCII word, counted
/// into [`EMBED_DIM`] buckets and L2-normalized. It reproduces 32-bit
/// JavaScript arithmetic exactly, so vectors stored by an earlier release stay
/// comparable.
pub fn hash_embed(text: &str) -> Vec<f32> {
    let mut counts = vec![0f64; EMBED_DIM];
    let lower = text.to_lowercase();
    for token in lower
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|t| !t.is_empty())
    {
        let mut hash: i32 = 2_166_136_261_u32 as i32;
        for byte in token.bytes() {
            hash ^= i32::from(byte);
            hash = hash.wrapping_mul(16_777_619);
        }
        counts[(i64::from(hash).unsigned_abs() % EMBED_DIM as u64) as usize] += 1.0;
    }
    let norm = counts.iter().map(|v| v * v).sum::<f64>().sqrt();
    let norm = if norm == 0.0 { 1.0 } else { norm };
    counts.into_iter().map(|v| (v / norm) as f32).collect()
}

/// The last selection line logged, so the debug output shows one line per
/// actual change rather than one per request.
static LAST_SELECTION_LOG: Mutex<Option<String>> = Mutex::new(None);

fn log_selection(embedder: &Embedder, reason: &str) {
    if !memory_debug_enabled() {
        return;
    }
    let id = embedder.identity();
    let line = format!(
        "embedder: {} / {} / {}d ({reason})",
        id.kind, id.model, id.dim
    );
    let mut last = LAST_SELECTION_LOG
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if last.as_deref() != Some(line.as_str()) {
        memory_debug(DebugScope::Memory, || line.clone());
        *last = Some(line);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EmbedderError {
    #[error(
        "embedding dimension mismatch: {kind} produces {dimensions}-dim vectors but the \
         memories column expects {EMBED_DIM}. Configure a model whose dimension is \
         {EMBED_DIM} (or change EMBED_DIM and re-embed)."
    )]
    Dimensions { kind: &'static str, dimensions: i64 },
    #[error("couldn't read the secrets store: {0}")]
    Secrets(String),
    #[error("the embeddings base URL is refused: {0}")]
    BaseUrl(String),
    #[error(transparent)]
    Settings(#[from] SectionError),
    #[error(transparent)]
    Client(#[from] LlmError),
}

impl From<EmbedderError> for ApiError {
    fn from(error: EmbedderError) -> Self {
        match error {
            // A setting the user can fix, and the message names no secret.
            EmbedderError::Dimensions { .. } | EmbedderError::BaseUrl(_) => {
                ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
            }
            EmbedderError::Settings(e) => e.into(),
            other => ApiError::internal(other),
        }
    }
}

/// Picks the active embedder, in order of preference:
///   1. the configured embeddings provider (an OpenAI-compatible proxy or
///      Ollama),
///   2. Gemini directly, when its key is set,
///   3. the offline hash embedder.
///
/// The chosen embedder's dimension must equal [`EMBED_DIM`], the column's. A
/// mismatch is a configuration error reported here rather than left to fail
/// deep in an insert.
///
/// Reads the secrets blob through the server's short-lived cache. A blob that
/// can't be read is an error rather than a fall back to the hash embedder,
/// which would store vectors no search could compare.
pub async fn choose_embedder(state: &AppState) -> Result<Embedder, EmbedderError> {
    Ok(choose_embedder_and_config(state).await?.0)
}

/// [`choose_embedder`], also handing back the embeddings config it read, for
/// a caller that shows it.
pub async fn choose_embedder_and_config(
    state: &AppState,
) -> Result<(Embedder, Option<EmbeddingsConfig>), EmbedderError> {
    if state.memory.offline_embeddings {
        return Ok((Embedder::Hash, None));
    }
    let (config, root) = tokio::join!(
        get_embeddings_config(&state.settings),
        state.secrets.read_root_async(),
    );
    let config = config?;
    let root = root.map_err(EmbedderError::Secrets)?;
    let (embedder, reason) =
        select_embedder(config.as_ref(), &root, |var| std::env::var(var).ok())?;
    log_selection(&embedder, &reason);
    Ok((embedder, config))
}

/// What an embeddings base URL may point at: a public host, or loopback for a
/// local server such as Ollama.
pub const EMBEDDINGS_URL_OPTIONS: OutboundUrlOptions = OutboundUrlOptions {
    allow_loopback: true,
};

/// [`choose_embedder`]'s choice, from the config and an already-read secrets
/// blob. The Gemini key falls back to `GEMINI_API_KEY` read through `env`, so a
/// test needn't depend on its shell.
pub fn select_embedder(
    config: Option<&EmbeddingsConfig>,
    secrets: &Value,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(Embedder, String), EmbedderError> {
    if let Some(config) = config {
        if config.dimensions != EMBED_DIM as i64 {
            return Err(EmbedderError::Dimensions {
                kind: "openai-compatible",
                dimensions: config.dimensions,
            });
        }
        // The PUT route checks this too, but a config saved by an older build
        // or edited by hand reaches here unchecked. Loopback stays allowed for
        // a local Ollama server.
        validate_outbound_url(&config.base_url, EMBEDDINGS_URL_OPTIONS)
            .map_err(|e| EmbedderError::BaseUrl(e.to_string()))?;
        let credentials = embeddings_credentials(secrets);
        let headers: Vec<(String, String)> = credentials.headers.into_iter().collect();
        let embedder = OpenAiEmbeddings::new(
            default_http_client(),
            &config.base_url,
            &config.model,
            EMBED_DIM as u32,
            credentials.api_key.as_deref(),
            &headers,
        )?;
        return Ok((
            Embedder::OpenAiCompatible(embedder),
            format!("embeddings_config → {}", config.base_url),
        ));
    }
    if let Some(key) = secret_or_env(secrets, "gemini_api_key", "GEMINI_API_KEY", env) {
        let embedder = GeminiEmbeddings::new(default_http_client(), None, &key, EMBED_DIM as u32)?;
        return Ok((
            Embedder::Gemini(embedder),
            "GEMINI_API_KEY set, no embeddings_config row".into(),
        ));
    }
    Ok((
        Embedder::Hash,
        "offline fallback — no embeddings_config row, no GEMINI_API_KEY".into(),
    ))
}
