//! Keeping a provider's saved key and header values out of its errors.
//!
//! [`crate::error::redact_secrets`] only knows common credential shapes and
//! header names. A gateway that echoes back the request it refused can repeat
//! a key of any shape or a header of any name, so those are matched by value,
//! where the values are known: as the error leaves the client that sent them.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use futures_util::{FutureExt, StreamExt};
use tokio_util::sync::CancellationToken;

use crate::error::{ApiError, LlmError};
use crate::model::{LanguageModel, ModelStream};
use crate::types::{ModelRequest, ModelResponse};

const REPLACEMENT: &str = "[redacted]";

/// A shorter value is likely to turn up inside ordinary words, so it is
/// replaced only where it stands alone.
const MIN_CHARS_TO_MATCH_ANYWHERE: usize = 6;

/// The values saved with one provider. No `Debug`, since they are secrets.
#[derive(Clone)]
pub struct SavedValues(Vec<String>);

impl SavedValues {
    pub fn new<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        let mut all = Vec::new();
        for saved in values {
            let saved = saved.trim();
            // A gateway can name the credential without its scheme.
            let credential = match saved.split_once(' ') {
                Some((scheme, rest))
                    if scheme.eq_ignore_ascii_case("bearer")
                        || scheme.eq_ignore_ascii_case("basic") =>
                {
                    Some(rest.trim())
                }
                _ => None,
            };
            for value in std::iter::once(saved).chain(credential) {
                all.push(value.to_string());
                all.extend(json_escaped(value));
            }
        }
        all.retain(|value| !value.is_empty());
        // Longest first, so a value inside another can't leave the rest of it
        // behind.
        all.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        all.dedup();
        Self(all)
    }

    /// Replaces the saved values in `text`.
    pub fn scrub(&self, text: &str) -> String {
        self.0.iter().fold(text.to_string(), |out, value| {
            if value.chars().count() >= MIN_CHARS_TO_MATCH_ANYWHERE {
                out.replace(value.as_str(), REPLACEMENT)
            } else {
                replace_standing_alone(&out, value)
            }
        })
    }

    /// Replaces the saved values in everything the provider may have said.
    pub fn scrub_error(&self, error: LlmError) -> LlmError {
        let scrub = |text: Option<String>| text.map(|text| self.scrub(&text));
        match error {
            LlmError::Api(api) => LlmError::Api(ApiError {
                message: self.scrub(&api.message),
                url: scrub(api.url),
                body: scrub(api.body),
                error_type: scrub(api.error_type),
                status: api.status,
                retry_after: api.retry_after,
            }),
            LlmError::Transport { message, kind, url } => LlmError::Transport {
                message: self.scrub(&message),
                kind,
                url: scrub(url),
            },
            LlmError::InvalidResponse { message, url, body } => LlmError::InvalidResponse {
                message: self.scrub(&message),
                url: scrub(url),
                body: scrub(body),
            },
            LlmError::Config(message) => LlmError::Config(self.scrub(&message)),
            LlmError::RetriesExhausted { attempts, last } => LlmError::RetriesExhausted {
                attempts,
                last: Box::new(self.scrub_error(*last)),
            },
            // Nothing in these comes from the provider.
            LlmError::Cancelled | LlmError::Encode(_) | LlmError::UrlSafety(_) => error,
        }
    }
}

/// How `value` can look inside a JSON error body, which is kept as received.
/// Encoders differ in what they escape by default.
fn json_escaped(value: &str) -> [String; 4] {
    let quoted = serde_json::Value::from(value).to_string();
    // Without the quotes around the string.
    let plain = &quoted[1..quoted.len() - 1];
    [
        plain.to_string(),
        // PHP
        plain.replace('/', r"\/"),
        // Go
        plain
            .replace('&', r"\u0026")
            .replace('<', r"\u003c")
            .replace('>', r"\u003e"),
        // .NET
        plain
            .replace(r#"\""#, r"\u0022")
            .replace('&', r"\u0026")
            .replace('\'', r"\u0027")
            .replace('+', r"\u002B")
            .replace('<', r"\u003C")
            .replace('>', r"\u003E"),
    ]
}

/// Replaces `value` where no letter, digit or underscore touches it.
fn replace_standing_alone(text: &str, value: &str) -> String {
    let in_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (start, _) in text.match_indices(value) {
        let end = start + value.len();
        let before = &text[..start];
        // In a JSON body, the letter before the value can be a line break's.
        let after_escape = [r"\n", r"\r", r"\t"]
            .iter()
            .any(|escape| before.ends_with(escape));
        if (before.ends_with(in_word) && !after_escape) || text[end..].starts_with(in_word) {
            continue;
        }
        out.push_str(&text[copied..start]);
        out.push_str(REPLACEMENT);
        copied = end;
    }
    out.push_str(&text[copied..]);
    out
}

/// A custom provider's model, with its saved values kept out of its errors.
pub(crate) struct ScrubbedModel {
    pub model: Arc<dyn LanguageModel>,
    pub saved: SavedValues,
}

impl LanguageModel for ScrubbedModel {
    fn provider(&self) -> &str {
        self.model.provider()
    }

    fn model_id(&self) -> &str {
        self.model.model_id()
    }

    fn generate<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelResponse, LlmError>> {
        self.model
            .generate(request, cancel)
            .map(|result| result.map_err(|e| self.saved.scrub_error(e)))
            .boxed()
    }

    fn stream<'a>(
        &'a self,
        request: &'a ModelRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ModelStream, LlmError>> {
        async move {
            let stream = self
                .model
                .stream(request, cancel)
                .await
                .map_err(|e| self.saved.scrub_error(e))?;
            let saved = self.saved.clone();
            Ok(stream
                .map(move |event| event.map_err(|e| saved.scrub_error(e)))
                .boxed())
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scrub(values: &[&str], text: &str) -> String {
        SavedValues::new(values.iter().copied()).scrub(text)
    }

    #[test]
    fn replaces_a_long_value_wherever_it_is() {
        assert_eq!(
            scrub(&["plum/otter"], "key=plum/otter, idplum/otter9"),
            "key=[redacted], id[redacted]9"
        );
    }

    #[test]
    fn replaces_a_short_value_only_where_it_stands_alone() {
        assert_eq!(
            scrub(&["core"], r#"{"x-team":"core"} core, score cores core_id"#),
            r#"{"x-team":"[redacted]"} [redacted], score cores core_id"#
        );
        assert_eq!(scrub(&["é1"], "aé1 é1"), "aé1 [redacted]");
    }

    #[test]
    fn ignores_an_empty_value() {
        assert_eq!(scrub(&["", "  "], "a  b"), "a  b");
    }

    #[test]
    fn leaves_nothing_of_a_value_that_contains_another() {
        assert_eq!(
            scrub(&["plum-otter", "plum-otter-4471"], "bad plum-otter-4471"),
            "bad [redacted]"
        );
    }

    #[test]
    fn replaces_a_credential_named_without_its_scheme() {
        assert_eq!(
            scrub(&["Bearer plum-otter"], "unknown token plum-otter"),
            "unknown token [redacted]"
        );
    }

    #[test]
    fn replaces_a_value_however_its_json_escapes_it() {
        let value = r#"{"k":"plum/a+b&c<d>'e"}"#;
        for body in [
            // serde
            r#"{\"k\":\"plum/a+b&c<d>'e\"}"#,
            // PHP
            r#"{\"k\":\"plum\/a+b&c<d>'e\"}"#,
            // Go
            r#"{\"k\":\"plum/a+b\u0026c\u003cd\u003e'e\"}"#,
            // .NET
            r#"{\u0022k\u0022:\u0022plum/a\u002Bb\u0026c\u003Cd\u003E\u0027e\u0022}"#,
        ] {
            assert_eq!(scrub(&[value], &format!("got {body}.")), "got [redacted].");
        }
    }

    #[test]
    fn replaces_a_short_value_after_an_escaped_line_break() {
        for escape in [r"\n", r"\r", r"\t"] {
            assert_eq!(
                scrub(&["x7q"], &format!("pin:{escape}x7q")),
                format!("pin:{escape}[redacted]")
            );
        }
    }

    #[test]
    fn matches_inside_a_word_from_six_characters() {
        assert_eq!(
            scrub(&["abcde", "uvwxyz"], "1abcde1 1uvwxyz1"),
            "1abcde1 1[redacted]1"
        );
    }

    #[test]
    fn scrubs_the_last_attempt_inside_exhausted_retries() {
        let error = LlmError::RetriesExhausted {
            attempts: 3,
            last: Box::new(LlmError::Api(ApiError {
                message: "bad plum-otter".into(),
                status: Some(503),
                ..ApiError::default()
            })),
        };
        let scrubbed = SavedValues::new(["plum-otter"]).scrub_error(error);
        assert_eq!(scrubbed.message(), "bad [redacted]");
        assert_eq!(scrubbed.status(), Some(503));
    }
}
