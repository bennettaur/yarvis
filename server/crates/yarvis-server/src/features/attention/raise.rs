//! How background work (heads-down passes, routines, specialists) and the
//! assistant leave the user an action or a note in the attention stream.
//! Ported from `sidecar/src/attention/raise.ts`.
//!
//! Nothing is published here: the `attention_items` trigger reaches every
//! open stream through [`super::hub`].

use sqlx::PgPool;

use super::nav_target::AttentionNavTarget;
use super::service::{
    AttentionCategory, AttentionItem, AttentionKind, AttentionScope, AttentionSource,
    AttentionStatus, NewAttention, clear_attention_scope, create_attention,
};

/// What background work and the assistant may raise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RaisableKind {
    /// Something only the user can do.
    Action,
    /// A note, which reading clears.
    Message,
}

impl From<RaisableKind> for AttentionKind {
    fn from(kind: RaisableKind) -> Self {
        match kind {
            RaisableKind::Action => Self::Action,
            RaisableKind::Message => Self::Message,
        }
    }
}

/// A prepared PR's verification risk level, which the stream colours the
/// item by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

impl RiskLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

#[derive(Debug, Clone)]
pub struct RaiseAttention {
    pub category: AttentionCategory,
    pub kind: RaisableKind,
    /// The row's heading and the notification's title. Written by the app,
    /// never a model; third-party text (PR titles, messages) goes in `body`.
    pub title: String,
    pub body: Option<String>,
    pub nav_target: Option<AttentionNavTarget>,
    /// Names the thing the item is about, e.g. `review:gh:owner/repo/7`.
    /// Raising again with the same key and kind while the first is pending
    /// updates it instead of adding a second.
    pub dedupe_key: Option<String>,
    pub risk: Option<RiskLevel>,
    /// `System` unless the assistant's tool raises it (`ChatAgent`).
    pub source: AttentionSource,
}

impl RaiseAttention {
    pub fn new(category: AttentionCategory, kind: RaisableKind, title: impl Into<String>) -> Self {
        Self {
            category,
            kind,
            title: title.into(),
            body: None,
            nav_target: None,
            dedupe_key: None,
            risk: None,
            source: AttentionSource::System,
        }
    }
}

fn source_name(source: AttentionSource) -> &'static str {
    match source {
        AttentionSource::ClaudeHook => "claude-hook",
        AttentionSource::ChatAgent => "chat-agent",
        AttentionSource::System => "system",
    }
}

/// What every session key raised by `source` starts with, for matching them
/// in SQL.
pub fn raised_session_key_prefix(source: AttentionSource) -> String {
    format!("raise:{}:", source_name(source))
}

/// Stored as the item's session key, which pending items coalesce on. Keyed
/// by source too, so an agent re-raising a key can't rewrite an item the app
/// itself raised.
pub fn raised_session_key(source: AttentionSource, dedupe_key: &str) -> String {
    format!("{}{dedupe_key}", raised_session_key_prefix(source))
}

/// The dedupe key an item raised by `source` was raised under, or `None` for
/// any other item.
pub fn raised_dedupe_key(session_key: &str, source: AttentionSource) -> Option<&str> {
    session_key.strip_prefix(&raised_session_key_prefix(source))
}

/// Raises (or refreshes) an item.
pub async fn raise_attention(db: &PgPool, input: RaiseAttention) -> sqlx::Result<AttentionItem> {
    let session_key = input
        .dedupe_key
        .as_deref()
        .filter(|k| !k.is_empty())
        .map(|key| raised_session_key(input.source, key));
    create_attention(
        db,
        NewAttention {
            session_key,
            body: input.body,
            nav_target: input.nav_target.map(|t| t.to_value()),
            risk: input.risk.map(|r| r.as_str().to_string()),
            ..NewAttention::new(input.source, input.kind.into(), input.category, input.title)
        },
    )
    .await
}

/// Resolves the pending items raised under a dedupe key, for when the thing
/// they asked about no longer needs the user (the PR merged, the review
/// landed).
pub async fn resolve_raised_attention(
    db: &PgPool,
    dedupe_key: &str,
    source: AttentionSource,
) -> sqlx::Result<Vec<AttentionItem>> {
    let session_key = raised_session_key(source, dedupe_key);
    clear_attention_scope(
        db,
        AttentionScope {
            session_key: Some(&session_key),
            workspace_id: None,
        },
        AttentionStatus::Resolved,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raised_key_round_trips_only_for_its_own_source() {
        let key = raised_session_key(AttentionSource::System, "pr:o/r#1");
        assert_eq!(key, "raise:system:pr:o/r#1");
        assert_eq!(
            raised_dedupe_key(&key, AttentionSource::System),
            Some("pr:o/r#1")
        );
        assert_eq!(raised_dedupe_key(&key, AttentionSource::ChatAgent), None);
        assert_eq!(
            raised_dedupe_key("ws-claude:x", AttentionSource::System),
            None
        );
    }
}
