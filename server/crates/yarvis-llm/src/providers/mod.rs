//! One client per wire protocol. Each builds its request body by borrowing
//! from the [`ModelRequest`], so a long conversation is serialized without
//! being copied first.

pub mod anthropic;
pub mod bedrock;
pub mod gemini;
pub mod openai_chat;
pub mod openai_responses;

use reqwest::header::HeaderMap;

use crate::effort::ReasoningEffort;
use crate::error::LlmError;
use crate::http::{HttpClient, header_map, join_url};
use crate::types::{Message, ModelRequest};

/// What every HTTP provider client is built from.
#[derive(Clone)]
pub struct ClientConfig {
    pub http: HttpClient,
    /// The API root, such as `https://api.anthropic.com/v1`. The client
    /// appends its own path.
    pub base_url: String,
    pub api_key: Option<String>,
    /// Extra headers the user configured for a custom provider.
    pub headers: Vec<(String, String)>,
    pub model_id: String,
    /// Asked for on every call unless the request sets its own.
    pub effort: Option<ReasoningEffort>,
}

/// Leaves out the key and the custom headers' values, which can be
/// credentials too.
impl std::fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientConfig")
            .field("base_url", &crate::error::without_query(&self.base_url))
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field(
                "headers",
                &self.headers.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            )
            .field("model_id", &self.model_id)
            .field("effort", &self.effort)
            .finish()
    }
}

impl ClientConfig {
    pub(crate) fn url(&self, path: &str) -> String {
        join_url(&self.base_url, path)
    }

    /// The custom headers plus `auth`, built once per client.
    pub(crate) fn header_map<'a>(
        &'a self,
        auth: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<HeaderMap, LlmError> {
        header_map(
            auth.into_iter()
                .chain(self.headers.iter().map(|(k, v)| (k.as_str(), v.as_str()))),
        )
    }

    pub(crate) fn effort_for(&self, request: &ModelRequest) -> Option<ReasoningEffort> {
        request.effort.or(self.effort)
    }
}

/// The system prompt and any system messages in the conversation, in order.
pub(crate) fn system_texts(request: &ModelRequest) -> impl Iterator<Item = &str> {
    request
        .system
        .as_deref()
        .into_iter()
        .chain(request.messages.iter().filter_map(|m| match m {
            Message::System { content } => Some(content.as_str()),
            _ => None,
        }))
        .filter(|text| !text.is_empty())
}

/// A Claude model's family and version, read from its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ClaudeVersion<'a> {
    /// `opus`, `sonnet`, `haiku`, ...
    pub family: &'a str,
    pub major: u32,
    pub minor: u32,
}

impl<'a> ClaudeVersion<'a> {
    /// Model ids are `claude-<family>-<major>` with an optional `-<minor>`
    /// (`claude-opus-5`, `claude-sonnet-4-6`), possibly behind a Bedrock or
    /// gateway prefix. Claude 3 ids put the version first
    /// (`claude-3-5-sonnet`) and don't parse.
    pub fn parse(model_id: &'a str) -> Option<Self> {
        let start = model_id.find("claude-")?;
        let rest = &model_id[start + "claude-".len()..];
        let (family, rest) = rest.split_once('-')?;
        if family.is_empty() || !family.bytes().all(|b| b.is_ascii_lowercase()) {
            return None;
        }
        let digits = |s: &str| -> (Option<u32>, usize) {
            let end = s.bytes().take_while(u8::is_ascii_digit).count();
            (s[..end].parse().ok(), end)
        };
        let (Some(major), end) = digits(rest) else {
            return None;
        };
        // A dated snapshot (`claude-sonnet-4-20250514`) is not a minor version.
        let minor = rest[end..]
            .strip_prefix('-')
            .map(digits)
            .and_then(|(minor, len)| minor.filter(|_| len <= 2))
            .unwrap_or(0);
        Some(Self {
            family,
            major,
            minor,
        })
    }

    fn at_least(&self, major: u32, minor: u32) -> bool {
        (self.major, self.minor) >= (major, minor)
    }
}

/// Adaptive thinking is a Claude 4.6-and-later parameter; an older model
/// rejects it with a 400 and the whole turn fails. An id that can't be read
/// is treated as unsupported: not asking for reasoning costs a feature,
/// asking wrongly costs the turn.
pub fn supports_adaptive_thinking(model_id: &str) -> bool {
    ClaudeVersion::parse(model_id).is_some_and(|v| v.at_least(4, 6))
}

/// The `effort` parameter: every model with adaptive thinking, and Opus 4.5.
pub(crate) fn supports_effort(model_id: &str) -> bool {
    ClaudeVersion::parse(model_id)
        .is_some_and(|v| v.at_least(4, 6) || (v.family == "opus" && v.major == 4 && v.minor == 5))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_claude_version_out_of_the_model_id() {
        assert!(supports_adaptive_thinking("claude-opus-4-7"));
        assert!(supports_adaptive_thinking("claude-sonnet-5"));
        assert!(supports_adaptive_thinking(
            "anthropic.claude-sonnet-4-6-v1:0"
        ));
        assert!(supports_adaptive_thinking("us.anthropic.claude-opus-5-5"));
        assert!(!supports_adaptive_thinking("claude-haiku-4-5"));
        assert!(!supports_adaptive_thinking("claude-sonnet-4-20250514"));
        assert!(!supports_adaptive_thinking("something-else"));
        assert!(!supports_adaptive_thinking("amazon.nova-pro-v1:0"));
    }
}
