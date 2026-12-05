//! The bot's configuration. The token, the chat-id allowlist and the OTP
//! secret come from the secrets store, never `settings.json`: the allowlist
//! isn't a credential, but with OTP off it is the bot's only access check.
//! The OTP window is a plain setting.

use crate::AppState;
use crate::secret_blob::secret_from_root;

const DEFAULT_OTP_WINDOW_MINUTES: u32 = 120;
/// A week, so a fat-fingered value can't switch re-authentication off.
const MAX_OTP_WINDOW_MINUTES: u32 = 7 * 24 * 60;

#[derive(Clone, PartialEq, Eq)]
pub struct TelegramConfig {
    pub bot_token: Option<String>,
    /// Empty means not paired yet: the bot answers only `/whoami` and the
    /// pairing hint.
    pub allowed_chat_ids: Vec<i64>,
    /// OTP is on when this is set.
    pub otp_secret: Option<String>,
    pub otp_window_minutes: u32,
}

/// Holds the token and the OTP secret, so neither is printed.
impl std::fmt::Debug for TelegramConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TelegramConfig")
            .field("bot_token", &self.bot_token.as_ref().map(|_| "<set>"))
            .field("allowed_chat_ids", &self.allowed_chat_ids)
            .field("otp_secret", &self.otp_secret.as_ref().map(|_| "<set>"))
            .field("otp_window_minutes", &self.otp_window_minutes)
            .finish()
    }
}

/// Reads the secrets through the store's short-lived cache, so the bot can
/// call this between polls and still see a change within a minute.
pub async fn read_config(state: &AppState) -> Result<TelegramConfig, String> {
    let settings = state.settings.clone();
    let (root, window) = tokio::join!(
        state.secrets.read_root_async(),
        tokio::task::spawn_blocking(move || settings.snapshot().telegram_otp_window_minutes),
    );
    let root = root?;
    let non_empty = |key: &str| secret_from_root(&root, key).filter(|v| !v.trim().is_empty());
    Ok(TelegramConfig {
        bot_token: non_empty("telegram_bot_token"),
        allowed_chat_ids: parse_allowed_chat_ids(non_empty("telegram_allowed_chat_ids").as_deref()),
        otp_secret: non_empty("telegram_otp_secret"),
        otp_window_minutes: otp_window_minutes(window.ok().flatten()),
    })
}

/// Parses the comma-separated allowlist. An entry that isn't a whole number
/// is dropped rather than failing the list, so one typo can't take the bot's
/// access control down with it.
pub fn parse_allowed_chat_ids(raw: Option<&str>) -> Vec<i64> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| {
            s.parse::<i64>().ok().or_else(|| {
                // JavaScript's `Number` also read "1e3" and "12.0" as whole numbers.
                let n = s.parse::<f64>().ok()?;
                (n.is_finite() && n.fract() == 0.0 && n.abs() < 9.007_199_254_740_992e15)
                    .then_some(n as i64)
            })
        })
        .collect()
}

/// The window in minutes: a missing or zero value is the default, and a huge
/// one is capped.
pub fn otp_window_minutes(raw: Option<u32>) -> u32 {
    match raw {
        Some(n) if n >= 1 => n.min(MAX_OTP_WINDOW_MINUTES),
        _ => DEFAULT_OTP_WINDOW_MINUTES,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_allowlist_and_drops_entries_that_arent_whole_numbers() {
        assert_eq!(
            parse_allowed_chat_ids(Some(" 123, abc,, -45 ,1.5,1e3")),
            [123, -45, 1000]
        );
        assert!(parse_allowed_chat_ids(None).is_empty());
        assert!(parse_allowed_chat_ids(Some("")).is_empty());
    }

    #[test]
    fn defaults_and_caps_the_otp_window() {
        assert_eq!(otp_window_minutes(None), 120);
        assert_eq!(otp_window_minutes(Some(0)), 120);
        assert_eq!(otp_window_minutes(Some(45)), 45);
        assert_eq!(otp_window_minutes(Some(1_000_000)), 7 * 24 * 60);
    }

    #[test]
    fn never_prints_the_token_or_the_otp_secret() {
        let config = TelegramConfig {
            bot_token: Some("123:SECRET-TOKEN".into()),
            allowed_chat_ids: vec![1],
            otp_secret: Some("OTPSECRET".into()),
            otp_window_minutes: 120,
        };
        let shown = format!("{config:?}");
        assert!(!shown.contains("SECRET-TOKEN"));
        assert!(!shown.contains("OTPSECRET"));
    }
}
