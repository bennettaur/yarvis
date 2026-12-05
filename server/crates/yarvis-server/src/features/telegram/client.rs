//! The few Telegram Bot API methods the bot needs: long-polling for updates,
//! sending text, the "typing" indicator and deleting a message.
//!
//! The bot token is part of every request's URL, so no error here carries the
//! URL or the response body: only the method name and the API's own
//! description. Ported from `sidecar/src/telegram/client.ts`.

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const API_BASE: &str = "https://api.telegram.org";

/// Largest message body one `sendMessage` call takes, in UTF-16 code units.
pub const TELEGRAM_MAX_MESSAGE: usize = 4096;

/// Most calls answer at once; this only stops a dead connection hanging the bot.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TelegramChat {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TelegramUser {
    pub id: i64,
    pub is_bot: bool,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub first_name: Option<String>,
}

/// An incoming message. Messages that aren't text have no `text`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TelegramMessage {
    pub message_id: i64,
    #[serde(default)]
    pub from: Option<TelegramUser>,
    pub chat: TelegramChat,
    pub date: i64,
    #[serde(default)]
    pub text: Option<String>,
}

/// One update from `getUpdates`. Only `message` updates are asked for.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TelegramUpdate {
    pub update_id: i64,
    #[serde(default)]
    pub message: Option<TelegramMessage>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BotIdentity {
    pub id: i64,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Deserialize)]
struct ApiResponse {
    ok: bool,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    error_code: Option<i64>,
}

/// A failed Bot API call, with Telegram's `error_code` so the bot can react to
/// a 409 from an overlapping `getUpdates`. The message never holds the URL.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct TelegramApiError {
    pub message: String,
    pub code: Option<i64>,
}

impl TelegramApiError {
    pub fn new(message: impl Into<String>, code: Option<i64>) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
}

/// What the message handlers send, so tests can record it instead.
#[async_trait]
pub trait BotApi: Send + Sync {
    /// Splits a body longer than Telegram takes into several messages.
    async fn send_message(&self, chat_id: i64, text: &str) -> Result<(), TelegramApiError>;
    /// Telegram clears the indicator after about 5s or on the next send.
    async fn send_typing(&self, chat_id: i64) -> Result<(), TelegramApiError>;
    /// Telegram allows this only within about 48h, and it can fail for benign
    /// reasons, so callers treat a failure as harmless.
    async fn delete_message(&self, chat_id: i64, message_id: i64) -> Result<(), TelegramApiError>;
}

pub struct TelegramClient {
    http: reqwest::Client,
    base: String,
    token: String,
}

impl TelegramClient {
    pub fn new(token: impl Into<String>) -> Self {
        Self::with_base(token, API_BASE)
    }

    /// For tests: a client that talks to `base` instead of Telegram.
    pub fn with_base(token: impl Into<String>, base: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("the Telegram HTTP client builds"),
            base: base.into(),
            token: token.into(),
        }
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: &str,
        body: Value,
        timeout: Duration,
    ) -> Result<T, TelegramApiError> {
        let failed = |detail: String| {
            TelegramApiError::new(format!("telegram {method} failed: {detail}"), None)
        };
        let response = self
            .http
            .post(format!("{}/bot{}/{method}", self.base, self.token))
            .json(&body)
            .timeout(timeout)
            .send()
            .await
            // The URL carries the token.
            .map_err(|e| failed(e.without_url().to_string()))?;
        let status = response.status();
        let data: ApiResponse = response
            .json()
            .await
            .map_err(|e| failed(e.without_url().to_string()))?;
        if !data.ok {
            return Err(TelegramApiError::new(
                format!(
                    "telegram {method} failed: {}",
                    data.description
                        .unwrap_or_else(|| status.as_u16().to_string())
                ),
                data.error_code,
            ));
        }
        serde_json::from_value(data.result.unwrap_or(Value::Null))
            .map_err(|e| failed(format!("unexpected result: {e}")))
    }

    /// Checks the token and returns the bot's identity.
    pub async fn get_me(&self) -> Result<BotIdentity, TelegramApiError> {
        self.call("getMe", json!({}), CALL_TIMEOUT).await
    }

    /// Long-polls for updates. `timeout_seconds` is how long Telegram holds the
    /// request; the HTTP call is given 10s more, so a dead connection becomes a
    /// retryable error rather than hanging the loop. `offset` confirms every
    /// update below it.
    pub async fn get_updates(
        &self,
        offset: i64,
        timeout_seconds: u64,
    ) -> Result<Vec<TelegramUpdate>, TelegramApiError> {
        self.call(
            "getUpdates",
            json!({ "offset": offset, "timeout": timeout_seconds, "allowed_updates": ["message"] }),
            Duration::from_secs(timeout_seconds + 10),
        )
        .await
    }
}

#[async_trait]
impl BotApi for TelegramClient {
    async fn send_message(&self, chat_id: i64, text: &str) -> Result<(), TelegramApiError> {
        for chunk in split_message(text, TELEGRAM_MAX_MESSAGE) {
            self.call::<Value>(
                "sendMessage",
                json!({ "chat_id": chat_id, "text": chunk }),
                CALL_TIMEOUT,
            )
            .await?;
        }
        Ok(())
    }

    async fn send_typing(&self, chat_id: i64) -> Result<(), TelegramApiError> {
        self.call::<Value>(
            "sendChatAction",
            json!({ "chat_id": chat_id, "action": "typing" }),
            CALL_TIMEOUT,
        )
        .await
        .map(drop)
    }

    async fn delete_message(&self, chat_id: i64, message_id: i64) -> Result<(), TelegramApiError> {
        self.call::<Value>(
            "deleteMessage",
            json!({ "chat_id": chat_id, "message_id": message_id }),
            CALL_TIMEOUT,
        )
        .await
        .map(drop)
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Splits a reply into Telegram-sized chunks, breaking on a newline where one
/// is in reach so a paragraph isn't cut mid-line. A line longer than the limit
/// is cut hard. Empty text is one empty chunk, so a caller always sends
/// something. `limit` counts UTF-16 code units, as Telegram does.
pub fn split_message(text: &str, limit: usize) -> Vec<String> {
    if utf16_len(text) <= limit {
        return vec![text.to_string()];
    }
    let mut chunks = Vec::new();
    let mut rest = text;
    while utf16_len(rest) > limit {
        // The last newline starting at or before `limit`, and the furthest
        // character boundary a chunk can end at.
        let mut newline = None;
        let mut hard = 0;
        let mut units = 0;
        for (i, c) in rest.char_indices() {
            if units > limit {
                break;
            }
            hard = i;
            if c == '\n' {
                newline = Some(i);
            }
            units += c.len_utf16();
        }
        let mut cut = newline.filter(|&n| n > 0).unwrap_or(hard);
        if cut == 0 {
            // One character wider than the limit; never loop on it.
            cut = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        chunks.push(rest[..cut].to_string());
        rest = &rest[cut..];
        rest = rest.strip_prefix('\n').unwrap_or(rest);
    }
    if !rest.is_empty() {
        chunks.push(rest.to_string());
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    mod split_message {
        use super::*;

        #[test]
        fn returns_a_single_chunk_when_within_the_limit() {
            assert_eq!(split_message("hello", TELEGRAM_MAX_MESSAGE), ["hello"]);
        }

        #[test]
        fn returns_one_empty_chunk_for_empty_input() {
            assert_eq!(split_message("", TELEGRAM_MAX_MESSAGE), [""]);
        }

        #[test]
        fn splits_oversized_text_into_limit_sized_chunks() {
            let text = "a".repeat(TELEGRAM_MAX_MESSAGE + 100);
            let chunks = split_message(&text, TELEGRAM_MAX_MESSAGE);
            assert_eq!(chunks.len(), 2);
            assert!(chunks.iter().all(|c| c.len() <= TELEGRAM_MAX_MESSAGE));
            assert_eq!(chunks.concat(), text);
        }

        #[test]
        fn prefers_breaking_on_a_newline_rather_than_mid_line() {
            let head = "x".repeat(10);
            let text = format!("{head}\n{}", "z".repeat(20));
            let chunks = split_message(&text, 15);
            // The break lands on the newline, which is consumed.
            assert_eq!(chunks[0], head);
            assert!(chunks.iter().all(|c| c.len() <= 15));
        }

        #[test]
        fn hard_slices_a_single_line_longer_than_the_limit() {
            let text = "q".repeat(40);
            assert_eq!(
                split_message(&text, 15),
                ["q".repeat(15), "q".repeat(15), "q".repeat(10)]
            );
        }

        #[test]
        fn counts_utf16_units_and_never_cuts_inside_a_character() {
            // Each emoji is two UTF-16 units.
            let text = "😀".repeat(10);
            let chunks = split_message(&text, 5);
            assert_eq!(chunks.concat(), text);
            assert!(chunks.iter().all(|c| utf16_len(c) <= 5));
        }
    }
}
