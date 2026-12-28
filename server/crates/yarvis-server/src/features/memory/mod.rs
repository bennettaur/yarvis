//! Memory: typed memories in Postgres found by pgvector similarity and, for
//! recall, by the words in them, the people and things they name, the embedder
//! that makes their vectors, document ingest, the recap, and the routes under
//! `/api/memory`.
//!
//! The chat and MCP tools over memory are in [`tools`].

pub mod auto;
pub mod debug;
pub mod decisions;
pub mod embedder;
pub mod embeddings_config;
pub mod entities;
pub mod entity_views;
pub mod ingest;
pub mod ranking;
pub mod recap;
mod routes;
pub mod state;
pub mod store;
pub mod tools;
pub mod validity;
mod vector;

use serde::{Deserialize, Serialize};
use yarvis_llm::error::{LlmError, describe_error};

pub use routes::router;
pub use state::State;

use crate::error::ApiError;

/// The `memories.embedding` column's dimension.
pub const EMBED_DIM: usize = 1536;

/// What a memory is. A column rather than a metadata tag, because the jobs,
/// the recap and the memory browser all filter on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MemoryKind {
    #[default]
    Fact,
    Preference,
    Note,
    Doc,
    ActivitySummary,
    DaySummary,
    SessionSummary,
    AgentFeedback,
    Project,
    Decision,
}

/// A bare string enum of every kind, as the tool schemas list it. Written by
/// hand so the type's doc comment doesn't become a schema description.
impl schemars::JsonSchema for MemoryKind {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "MemoryKind".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let names: Vec<&str> = Self::ALL.iter().map(|k| k.as_str()).collect();
        schemars::json_schema!({ "type": "string", "enum": names })
    }
}

impl MemoryKind {
    pub const ALL: [Self; 10] = [
        Self::Fact,
        Self::Preference,
        Self::Note,
        Self::Doc,
        Self::ActivitySummary,
        Self::DaySummary,
        Self::SessionSummary,
        Self::AgentFeedback,
        Self::Project,
        Self::Decision,
    ];

    /// The kinds a route or a chat turn may write. The summary kinds and
    /// `doc` are the jobs' and ingest's output, and hand-written text
    /// arriving as a `day-summary` would be read back as one.
    pub const WRITABLE: [Self; 6] = [
        Self::Fact,
        Self::Preference,
        Self::Note,
        Self::Project,
        Self::Decision,
        Self::AgentFeedback,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fact => "fact",
            Self::Preference => "preference",
            Self::Note => "note",
            Self::Doc => "doc",
            Self::ActivitySummary => "activity-summary",
            Self::DaySummary => "day-summary",
            Self::SessionSummary => "session-summary",
            Self::AgentFeedback => "agent-feedback",
            Self::Project => "project",
            Self::Decision => "decision",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == value)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error("embedding failed: {}", describe_error(.0))]
    Embed(#[from] LlmError),
    /// A row whose kind this build doesn't know, written by hand or by a
    /// newer build.
    #[error("unknown memory kind in the database: {0}")]
    UnknownKind(String),
}

impl From<MemoryError> for ApiError {
    fn from(error: MemoryError) -> Self {
        match error {
            MemoryError::Db(e) => e.into(),
            other => ApiError::internal(other),
        }
    }
}

/// JavaScript's `\s` and `trim()` whitespace: Unicode White_Space without
/// U+0085, plus the byte-order mark.
pub(crate) fn is_js_space(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

/// A string's length as JavaScript's `.length` counts it, in UTF-16 units.
pub(crate) fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The longest prefix of `text` within `units` UTF-16 units. Unlike
/// JavaScript's `slice` it never splits a surrogate pair.
pub(crate) fn utf16_prefix(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (index, c) in text.char_indices() {
        used += c.len_utf16();
        if used > units {
            return &text[..index];
        }
    }
    text
}
