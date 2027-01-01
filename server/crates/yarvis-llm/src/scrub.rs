//! Keeping a provider's saved key and header values out of its errors.
//!
//! [`crate::error::redact_secrets`] only knows common credential shapes and
//! header names. A gateway that echoes back the request it refused can repeat
//! a key of any shape or a header of any name, so those are matched by value,
//! where the values are known: as the error leaves the client that sent them.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use futures_util::{FutureExt, StreamExt};
use regex::Regex;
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
            all.extend(std::iter::once(saved).chain(credential).map(str::to_string));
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
            match Regex::new(&pattern(value)) {
                // Puts back the escape before a short value. A long value's
                // pattern has no such group, which adds nothing.
                Ok(pattern) => pattern
                    .replace_all(&out, format!("${{escape}}{REPLACEMENT}"))
                    .into_owned(),
                // A value too long to compile, so nothing can be shown safely.
                Err(_) => REPLACEMENT.to_string(),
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

/// Matches `value` however JSON escapes it. An error body is kept as received,
/// encoders differ in what they escape, and JSON inside a JSON string is
/// escaped again.
fn pattern(value: &str) -> String {
    let mut pattern = String::new();
    for c in value.chars() {
        if c.is_ascii_alphanumeric() {
            pattern.push(c);
            continue;
        }
        // The one control character a header value can hold, and JSON has a
        // short escape for it.
        if c == '\t' {
            pattern.push_str(r"(?:\t|\\+t|\\+u0009)");
            continue;
        }
        let literal = regex::escape(&c.to_string());
        let unicode_escape: String = c
            .encode_utf16(&mut [0; 2])
            .iter()
            .map(|unit| format!(r"\\+u{unit:04x}"))
            .collect();
        pattern += &format!(r"(?:\\*{literal}|(?i:{unicode_escape}))");
    }
    if value.chars().count() >= MIN_CHARS_TO_MATCH_ANYWHERE {
        return pattern;
    }
    // An escape before the value can end in a letter or digit, which isn't
    // part of a word.
    let escape_before = r"\\[bfnrt]|\\u[0-9a-fA-F]{4}";
    format!(r"(?<escape>{escape_before}|\b{{start-half}}){pattern}\b{{end-half}}")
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
    use crate::error::TransportKind;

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
        for saved in ["Bearer plum-otter", "Basic plum-otter", "bearer plum-otter"] {
            assert_eq!(
                scrub(&[saved], "unknown token plum-otter"),
                "unknown token [redacted]"
            );
        }
    }

    #[test]
    fn replaces_a_value_however_its_json_escapes_it() {
        let value = r#"{"k":"plum/a+b&c<d>'ë"}"#;
        for body in [
            // serde
            r#"{\"k\":\"plum/a+b&c<d>'ë\"}"#,
            // PHP
            r#"{\"k\":\"plum\/a+b&c<d>'\u00eb\"}"#,
            // Go
            r#"{\"k\":\"plum/a+b\u0026c\u003cd\u003e'ë\"}"#,
            // .NET
            r#"{\u0022k\u0022:\u0022plum/a\u002Bb\u0026c\u003Cd\u003E\u0027\u00EB\u0022}"#,
            // JSON inside a JSON string
            r#"{\\\"k\\\":\\\"plum/a+b&c<d>'\\u00eb\\\"}"#,
        ] {
            assert_eq!(scrub(&[value], &format!("got {body}.")), "got [redacted].");
        }
    }

    #[test]
    fn replaces_a_value_with_a_tab_in_it() {
        for body in ["plum\totter", r"plum\totter", r"plum\u0009otter"] {
            assert_eq!(scrub(&["plum\totter"], body), "[redacted]");
        }
    }

    #[test]
    fn hides_the_whole_text_when_a_value_is_too_long_to_match() {
        let value = "-".repeat(50_000);
        assert_eq!(scrub(&[&value], "bad key"), "[redacted]");
    }

    #[test]
    fn replaces_a_short_value_after_an_escape() {
        for escape in [r"\n", r"\r", r"\t", r"\u0022", r"\u0027", r"\u003c"] {
            assert_eq!(
                scrub(&["x7q"], &format!("pin:{escape}x7q{escape}")),
                format!("pin:{escape}[redacted]{escape}")
            );
        }
    }

    #[test]
    fn replaces_every_short_value_in_a_row() {
        assert_eq!(scrub(&["x7q"], "x7q x7q"), "[redacted] [redacted]");
    }

    #[test]
    fn matches_inside_a_word_from_six_characters() {
        assert_eq!(
            scrub(&["abcde", "uvwxyz"], "1abcde1 1uvwxyz1"),
            "1abcde1 1[redacted]1"
        );
    }

    #[test]
    fn scrubs_the_address_of_every_kind_of_error() {
        let url = || Some("http://gateway.test/plum-otter".to_string());
        for error in [
            LlmError::Api(ApiError {
                url: url(),
                ..ApiError::default()
            }),
            LlmError::Transport {
                message: String::new(),
                kind: TransportKind::Timeout,
                url: url(),
            },
            LlmError::InvalidResponse {
                message: String::new(),
                url: url(),
                body: None,
            },
        ] {
            let text = format!("{:?}", SavedValues::new(["plum-otter"]).scrub_error(error));
            assert!(text.contains("http://gateway.test/[redacted]"), "{text}");
        }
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
