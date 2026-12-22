//! Tests for the Telegram bot and routes; the pure modules' tests are unit
//! tests beside them.

use std::sync::Mutex;

use async_trait::async_trait;
use axum::http::StatusCode;
use chrono::Utc;
use serde_json::Value;
use yarvis_server::config::Config;
use yarvis_server::features::telegram::bot::{Bot, handle_message, handle_unlock};
use yarvis_server::features::telegram::client::{
    BotApi, TelegramApiError, TelegramChat, TelegramMessage, TelegramUser,
};
use yarvis_server::features::telegram::commands::ParsedCommand;
use yarvis_server::features::telegram::config::read_config;
use yarvis_server::features::telegram::otp_gate::{OtpGate, OtpGateOptions};
use yarvis_server::features::telegram::security_log::SecurityEventType;
use yarvis_server::features::telegram::totp::totp_now;
use yarvis_server::secret_store::memory::MemoryBackend;

use crate::common::features::Api;

const SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const CHAT: i64 = 555;

/// Records what the bot sends instead of calling Telegram.
#[derive(Default)]
struct FakeClient {
    sent: Mutex<Vec<(i64, String)>>,
    deleted: Mutex<Vec<(i64, i64)>>,
    typing: Mutex<usize>,
}

impl FakeClient {
    fn sent(&self) -> Vec<String> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .map(|(_, t)| t.clone())
            .collect()
    }

    fn last(&self) -> String {
        self.sent().last().cloned().unwrap_or_default()
    }

    fn deleted(&self) -> Vec<(i64, i64)> {
        self.deleted.lock().unwrap().clone()
    }
}

#[async_trait]
impl BotApi for FakeClient {
    async fn send_message(&self, chat_id: i64, text: &str) -> Result<(), TelegramApiError> {
        self.sent.lock().unwrap().push((chat_id, text.to_string()));
        Ok(())
    }

    async fn send_typing(&self, _chat_id: i64) -> Result<(), TelegramApiError> {
        *self.typing.lock().unwrap() += 1;
        Ok(())
    }

    async fn delete_message(&self, chat_id: i64, message_id: i64) -> Result<(), TelegramApiError> {
        self.deleted.lock().unwrap().push((chat_id, message_id));
        Ok(())
    }
}

fn msg_with_id(text: &str, message_id: i64) -> TelegramMessage {
    TelegramMessage {
        message_id,
        from: Some(TelegramUser {
            id: CHAT,
            is_bot: false,
            username: None,
            first_name: None,
        }),
        chat: TelegramChat {
            id: CHAT,
            kind: "private".into(),
        },
        date: 0,
        text: Some(text.into()),
    }
}

fn msg(text: &str) -> TelegramMessage {
    msg_with_id(text, 1)
}

fn gate() -> OtpGate {
    OtpGate::new(OtpGateOptions {
        secret: SECRET.into(),
        window_ms: 60_000,
        max_failures: None,
        lockout_ms: None,
    })
}

/// A bot whose handlers under test never reach the database.
async fn bot(otp_gate: Option<OtpGate>) -> Bot {
    Bot::new(Api::without_db().await.state, vec![CHAT], otp_gate)
}

fn now() -> i64 {
    Utc::now().timestamp_millis()
}

mod handle_message_otp_gating {
    use super::*;

    #[tokio::test]
    async fn refuses_a_plain_message_while_locked_and_never_starts_an_agent_turn() {
        let client = FakeClient::default();
        handle_message(&bot(Some(gate())).await, &client, &msg("hello")).await;
        assert_eq!(client.sent().len(), 1);
        assert!(client.sent()[0].contains("🔒 Locked"));
        // No typing indicator: the agent path was never entered.
        assert_eq!(*client.typing.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn refuses_a_non_exempt_command_while_locked() {
        let client = FakeClient::default();
        handle_message(
            &bot(Some(gate())).await,
            &client,
            &msg("/setmodel gemini x"),
        )
        .await;
        assert_eq!(client.sent().len(), 1);
        assert!(client.sent()[0].contains("🔒 Locked"));
    }

    #[tokio::test]
    async fn allows_help_while_locked() {
        let client = FakeClient::default();
        handle_message(&bot(Some(gate())).await, &client, &msg("/help")).await;
        assert!(client.sent()[0].contains("Yarvis remote control"));
    }

    #[tokio::test]
    async fn processes_unlock_and_then_allows_a_command() {
        let client = FakeClient::default();
        let bot = bot(Some(gate())).await;
        let now = now();
        let code = totp_now(SECRET, now).unwrap();
        handle_message(&bot, &client, &msg(&format!("/unlock {code}"))).await;
        assert!(bot.otp_gate.as_ref().unwrap().is_unlocked(CHAT, now));
        assert!(client.last().contains("🔓 Unlocked"));
    }

    #[tokio::test]
    async fn does_not_gate_when_otp_is_disabled_no_gate() {
        let client = FakeClient::default();
        handle_message(&bot(None).await, &client, &msg("/help")).await;
        assert!(client.sent()[0].contains("Yarvis remote control"));
    }

    #[tokio::test]
    async fn answers_nothing_to_a_chat_not_on_the_allowlist_with_otp_off() {
        let client = FakeClient::default();
        let mut stranger = msg("hello");
        stranger.chat.id = 7;
        stranger.from.as_mut().unwrap().id = 7;
        handle_message(&bot(None).await, &client, &stranger).await;
        stranger.text = Some("/new_chat".into());
        handle_message(&bot(None).await, &client, &stranger).await;
        assert!(client.sent().is_empty());
        assert_eq!(*client.typing.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn locks_again_on_lock_and_logs_it() {
        let client = FakeClient::default();
        let bot = bot(Some(gate())).await;
        let now = now();
        let code = totp_now(SECRET, now).unwrap();
        handle_message(&bot, &client, &msg(&format!("/unlock {code}"))).await;
        handle_message(&bot, &client, &msg("/lock")).await;
        assert!(!bot.otp_gate.as_ref().unwrap().is_unlocked(CHAT, now));
        let kinds: Vec<_> = bot
            .state
            .telegram
            .security_events_since(0.0)
            .into_iter()
            .map(|e| e.kind)
            .collect();
        assert_eq!(kinds, [SecurityEventType::Unlock, SecurityEventType::Lock]);
    }
}

mod handle_unlock {
    use super::*;

    fn unlock(args: &str) -> ParsedCommand {
        ParsedCommand {
            name: "unlock".into(),
            args: args.into(),
        }
    }

    #[tokio::test]
    async fn deletes_the_code_message_and_logs_an_unlock_on_success() {
        let client = FakeClient::default();
        let bot = bot(None).await;
        let g = gate();
        let code = totp_now(SECRET, now()).unwrap();
        handle_unlock(
            &bot,
            &client,
            &g,
            &msg_with_id("/unlock x", 42),
            &unlock(&code),
        )
        .await
        .unwrap();
        assert_eq!(client.deleted(), [(CHAT, 42)]);
        assert!(client.last().contains("🔓 Unlocked"));
        assert_eq!(bot.state.telegram.security_events_since(0.0).len(), 1);
    }

    #[tokio::test]
    async fn deletes_the_code_message_and_reports_remaining_attempts_on_a_bad_code() {
        let client = FakeClient::default();
        let bot = bot(None).await;
        handle_unlock(
            &bot,
            &client,
            &gate(),
            &msg_with_id("/unlock x", 7),
            &unlock("000000"),
        )
        .await
        .unwrap();
        assert_eq!(client.deleted(), [(CHAT, 7)]);
        assert!(client.last().contains("Invalid or already used code"));
    }

    #[tokio::test]
    async fn asks_for_a_code_when_none_is_given() {
        let client = FakeClient::default();
        let bot = bot(None).await;
        handle_unlock(
            &bot,
            &client,
            &gate(),
            &msg_with_id("/unlock", 9),
            &unlock(""),
        )
        .await
        .unwrap();
        assert!(client.last().contains("Usage: /unlock"));
        assert!(client.deleted().is_empty());
    }
}

mod tailscale {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use yarvis_server::features::telegram::tailscale::Tailscale;

    /// A CLI that starts disconnected, connects on `up`, and records its calls.
    /// Files in `dir` change it: `up` starts it connected, `needs_login` signed
    /// out, and `serve_fails` makes publishing fail.
    fn fake_cli(dir: &Path, serve_status: &str) -> Tailscale {
        let dir_path = dir.display();
        let temp = dir.join("tailscale.tmp");
        std::fs::write(
            &temp,
            format!(
                r#"#!/bin/sh
echo "$*" >> '{dir_path}/calls'
case "$*" in
  "status --json")
    state=Stopped
    [ -e '{dir_path}/up' ] && state=Running
    [ -e '{dir_path}/needs_login' ] && state=NeedsLogin
    echo "{{\"BackendState\":\"$state\",\"Self\":{{\"DNSName\":\"mac.tail1.ts.net.\"}}}}" ;;
  up) touch '{dir_path}/up' ;;
  "serve status --json") echo '{serve_status}' ;;
  "serve --bg "*) [ -e '{dir_path}/serve_fails' ] && {{ echo 'no HTTPS here' >&2; exit 1; }} ;;
esac
exit 0
"#
            ),
        )
        .unwrap();
        std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cli = dir.join("tailscale");
        std::fs::rename(&temp, &cli).unwrap();
        Tailscale::with_candidates(vec![cli])
    }

    fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    async fn bot_with_cli(gate: Option<OtpGate>, dir: &Path, serve_status: &str) -> Bot {
        let mut bot = bot(gate).await;
        bot.state.telegram.tailscale = fake_cli(dir, serve_status);
        bot
    }

    fn command(at: i64) -> String {
        format!("/tailscale {}", totp_now(SECRET, at).unwrap())
    }

    #[tokio::test]
    async fn connects_and_serves_the_servers_port_with_a_code_while_locked() {
        let dir = tempfile::tempdir().unwrap();
        let client = FakeClient::default();
        let mut bot = bot_with_cli(Some(gate()), dir.path(), "{}").await;
        let mut config = Config::default();
        config.server.bind.set_port(7421);
        bot.state.config = config.into();
        handle_message(&bot, &client, &msg_with_id(&command(now()), 42)).await;

        assert_eq!(
            calls(dir.path()),
            [
                "serve status --json",
                "status --json",
                "up",
                "status --json",
                "serve --bg 7421"
            ]
        );
        assert!(client.last().contains("https://mac.tail1.ts.net"));
        // The default config doesn't list that address.
        assert!(client.last().contains("server.toml"));
        assert_eq!(client.deleted(), [(CHAT, 42)]);
        assert!(!bot.otp_gate.as_ref().unwrap().is_unlocked(CHAT, now()));
        let events = bot.state.telegram.security_events_since(0.0);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, SecurityEventType::Tailscale);
    }

    #[tokio::test]
    async fn doesnt_reconnect_a_connected_machine() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("up"), "").unwrap();
        let client = FakeClient::default();
        let bot = bot_with_cli(Some(gate()), dir.path(), "{}").await;
        handle_message(&bot, &client, &msg(&command(now()))).await;
        assert_eq!(
            calls(dir.path()),
            ["serve status --json", "status --json", "serve --bg 7878"]
        );
    }

    #[tokio::test]
    async fn asks_the_user_to_sign_in_rather_than_waiting_on_up() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("needs_login"), "").unwrap();
        let client = FakeClient::default();
        let bot = bot_with_cli(Some(gate()), dir.path(), "{}").await;
        handle_message(&bot, &client, &msg(&command(now()))).await;
        assert!(client.last().contains("sign in"));
        assert_eq!(calls(dir.path()), ["serve status --json", "status --json"]);
    }

    #[tokio::test]
    async fn reports_the_clis_error_when_serving_fails() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("serve_fails"), "").unwrap();
        let client = FakeClient::default();
        let bot = bot_with_cli(Some(gate()), dir.path(), "{}").await;
        handle_message(&bot, &client, &msg(&command(now()))).await;
        assert_eq!(
            client.last(),
            "⚠️ `tailscale serve --bg 7878` failed: no HTTPS here"
        );
    }

    #[tokio::test]
    async fn doesnt_connect_while_a_saved_funnel_would_go_public() {
        let dir = tempfile::tempdir().unwrap();
        let client = FakeClient::default();
        let funnel = r#"{"AllowFunnel":{"mac.tail1.ts.net:8443":true}}"#;
        let bot = bot_with_cli(Some(gate()), dir.path(), funnel).await;
        handle_message(&bot, &client, &msg(&command(now()))).await;
        assert!(client.last().contains("Funnel"));
        assert_eq!(calls(dir.path()), ["serve status --json"]);
    }

    #[tokio::test]
    async fn leaves_out_the_origin_warning_when_the_address_is_listed() {
        let dir = tempfile::tempdir().unwrap();
        let client = FakeClient::default();
        let mut bot = bot_with_cli(Some(gate()), dir.path(), "{}").await;
        let mut config = Config::default();
        config.auth.origins = vec!["https://mac.tail1.ts.net".into()];
        bot.state.config = config.into();
        handle_message(&bot, &client, &msg(&command(now()))).await;
        assert_eq!(
            client.last(),
            "✅ Yarvis is on your tailnet at https://mac.tail1.ts.net"
        );
    }

    #[tokio::test]
    async fn asks_for_a_code_even_while_unlocked_and_refuses_the_one_that_unlocked() {
        let dir = tempfile::tempdir().unwrap();
        let client = FakeClient::default();
        let bot = bot_with_cli(Some(gate()), dir.path(), "{}").await;
        let code = totp_now(SECRET, now()).unwrap();
        handle_message(&bot, &client, &msg(&format!("/unlock {code}"))).await;

        handle_message(&bot, &client, &msg("/tailscale")).await;
        assert!(client.last().contains("Usage: /tailscale"));
        handle_message(&bot, &client, &msg(&format!("/tailscale {code}"))).await;
        assert!(client.last().contains("Invalid or already used code"));
        assert!(calls(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn is_refused_when_otp_is_off() {
        let dir = tempfile::tempdir().unwrap();
        let client = FakeClient::default();
        let bot = bot_with_cli(None, dir.path(), "{}").await;
        handle_message(&bot, &client, &msg("/tailscale 123456")).await;
        assert!(client.last().contains("Turn on two-factor unlock"));
        assert!(calls(dir.path()).is_empty());
    }

    #[tokio::test]
    async fn never_replaces_something_else_already_served() {
        let dir = tempfile::tempdir().unwrap();
        let client = FakeClient::default();
        let taken = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"mac.tail1.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:3000"}}}}}"#;
        let bot = bot_with_cli(Some(gate()), dir.path(), taken).await;
        handle_message(&bot, &client, &msg(&command(now()))).await;
        assert!(
            client
                .last()
                .contains("already serves http://127.0.0.1:3000")
        );
        assert!(
            !calls(dir.path())
                .iter()
                .any(|c| c.starts_with("serve --bg"))
        );
    }
}

mod commands {
    use super::*;

    #[tokio::test]
    async fn starts_a_new_chat_and_switches_back_to_an_earlier_one() {
        let api = Api::new().await;
        let bot = Bot::new(api.state.clone(), vec![CHAT], None);
        let client = FakeClient::default();

        handle_message(&bot, &client, &msg("/new_chat")).await;
        assert_eq!(client.last(), "🆕 Started a new chat.");
        let (first,): (uuid::Uuid,) =
            sqlx::query_as("SELECT active_session_id FROM telegram_chats WHERE chat_id = $1")
                .bind(CHAT)
                .fetch_one(api.db())
                .await
                .unwrap();

        handle_message(&bot, &client, &msg("/new-chat")).await;
        handle_message(&bot, &client, &msg("/chats")).await;
        assert!(
            client
                .last()
                .starts_with("Recent chats (use /switch <n>):\n1. (untitled)\n2. (untitled)")
        );

        handle_message(&bot, &client, &msg("/switch 9")).await;
        assert_eq!(client.last(), "No chat #9. Run /chats to see the list.");
        handle_message(&bot, &client, &msg("/switch x")).await;
        assert!(client.last().starts_with("Usage: /switch"));
        handle_message(&bot, &client, &msg("/switch 2")).await;
        assert!(client.last().starts_with("✅ Switched to #2"));
        let (active,): (uuid::Uuid,) =
            sqlx::query_as("SELECT active_session_id FROM telegram_chats WHERE chat_id = $1")
                .bind(CHAT)
                .fetch_one(api.db())
                .await
                .unwrap();
        // Newest first, so #2 is the first chat started.
        assert_eq!(active, first);
    }

    #[tokio::test]
    async fn refuses_an_unknown_provider_and_names_an_unknown_command() {
        let api = Api::new().await;
        let bot = Bot::new(api.state.clone(), vec![CHAT], None);
        let client = FakeClient::default();
        handle_message(&bot, &client, &msg("/setmodel nope x")).await;
        assert!(
            client
                .last()
                .starts_with("Unknown or unavailable provider: nope")
        );
        handle_message(&bot, &client, &msg("/setmodel")).await;
        assert!(
            client
                .last()
                .starts_with("Usage: /setmodel <provider> <model>")
        );
        handle_message(&bot, &client, &msg("/frobnicate")).await;
        assert_eq!(
            client.last(),
            "Unknown command: /frobnicate. Send /help for the list."
        );
    }
}

mod config {
    use super::*;

    #[tokio::test]
    async fn reads_the_token_allowlist_and_otp_secret_from_the_secret_store() {
        let secrets = MemoryBackend::holding(
            r#"{"telegram_bot_token":"123:abc","telegram_allowed_chat_ids":"42, 43","telegram_otp_secret":"GEZDGNBV"}"#,
        );
        let state = yarvis_server::testing::state_with_secrets(
            Config::default(),
            crate::common::test_store().await,
            secrets,
        );
        let config = read_config(&state).await.unwrap();
        assert_eq!(config.bot_token.as_deref(), Some("123:abc"));
        assert_eq!(config.allowed_chat_ids, [42, 43]);
        assert_eq!(config.otp_secret.as_deref(), Some("GEZDGNBV"));
        assert_eq!(config.otp_window_minutes, 120);
    }

    #[tokio::test]
    async fn has_no_allowlist_or_token_when_the_store_has_none() {
        let api = Api::without_db().await;
        let config = read_config(&api.state).await.unwrap();
        assert_eq!(config.bot_token, None);
        assert!(config.allowed_chat_ids.is_empty());
        assert_eq!(config.otp_secret, None);
    }
}

mod security_events_route {
    use super::*;

    #[tokio::test]
    async fn requires_the_bearer_token() {
        let api = Api::without_db().await;
        let (status, _) = api
            .call_as(None, "GET", "/api/telegram/security-events", None)
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn returns_events_newer_than_the_since_sequence() {
        let api = Api::without_db().await;
        let chat = 7_000;
        api.state
            .telegram
            .log_security(SecurityEventType::Unlock, chat, 1000);
        let (status, all) = api.get("/api/telegram/security-events").await;
        assert_eq!(status, StatusCode::OK);
        let mine: Vec<&Value> = all["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["chatId"] == chat)
            .collect();
        assert_eq!(mine.len(), 1);
        let cursor = mine[0]["seq"].as_u64().unwrap();

        api.state
            .telegram
            .log_security(SecurityEventType::Failed, chat, 1001);
        let (_, since) = api
            .get(&format!("/api/telegram/security-events?since={cursor}"))
            .await;
        let newer: Vec<&Value> = since["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["chatId"] == chat)
            .map(|e| &e["type"])
            .collect();
        assert_eq!(newer, [&Value::from("failed")]);
    }

    #[tokio::test]
    async fn treats_a_missing_or_non_numeric_since_as_0_returns_all() {
        let api = Api::without_db().await;
        api.state
            .telegram
            .log_security(SecurityEventType::Lockout, 1, 1);
        let (status, body) = api.get("/api/telegram/security-events?since=abc").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["events"].as_array().unwrap().len(), 1);
    }
}
