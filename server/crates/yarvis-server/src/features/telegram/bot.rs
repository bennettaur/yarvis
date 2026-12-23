//! The remote-control bot: long-polls Telegram, applies the access rules and
//! the OTP gate, and answers commands or runs a chat turn.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use chrono::{Local, TimeZone, Utc};
use futures_util::StreamExt;
use regex::Regex;
use tokio_util::sync::CancellationToken;
use yarvis_llm::error::describe_error;
use yarvis_llm::registry::{default_provider_model, resolve_model};

use super::access::{AccessDecision, decide_access};
use super::client::{BotApi, TelegramApiError, TelegramClient, TelegramMessage};
use super::commands::{ParsedCommand, handle_command, parse_command};
use super::config::{TelegramConfig, read_config};
use super::otp_gate::{CodeRefusal, OtpGate, OtpGateOptions};
use super::security_log::SecurityEventType;
use super::service::{get_chat_state, set_active_session};
use crate::AppState;
use crate::features::chat::agent::{AgentEvent, AgentTurnParams, ModelRef, run_agent_turn};
use crate::features::chat::config::get_chat_budget;
use crate::features::chat::service::create_session;
use crate::features::chat::types::{ChatMessageMetadata, MessageSource};
use crate::features::llm::provider_context;
use crate::http_guard::host_allowed;

/// How long Telegram holds a `getUpdates` request, in seconds.
const POLL_TIMEOUT: u64 = 30;
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// A 409 means another `getUpdates` holds the long-poll slot. A short overlap
/// is normal right after a restart, so retry quickly at first.
const CONFLICT_FAST_RETRY: Duration = Duration::from_secs(5);
/// Past this many fast retries (about a minute, longer than any restart
/// overlap) a second instance is really running. Retry slowly and quietly
/// then, so the bot still recovers on its own if the other one stops.
const CONFLICT_PERSIST_STREAK: u32 = 12;
const CONFLICT_SLOW_RETRY: Duration = Duration::from_secs(5 * 60);
/// Telegram clears the "typing…" indicator after about 5s.
const TYPING_REFRESH: Duration = Duration::from_secs(4);
/// How often the bot looks for a token, or a changed one, while it isn't
/// polling. The secrets cache holds a read for a minute anyway.
const CONFIG_RECHECK: Duration = Duration::from_secs(60);

/// Commands a chat may use while it is OTP-locked.
const COMMANDS_ALLOWED_WHILE_LOCKED: &[&str] = &["help"];

const LOCKED_PROMPT: &str =
    "🔒 Locked. Send /unlock <code> with the current code from your authenticator to resume.";

pub type BotError = Box<dyn std::error::Error + Send + Sync>;

/// What a message handler needs: the app, the current allowlist and the OTP
/// gate, which is `None` when OTP is off.
pub struct Bot {
    pub state: AppState,
    pub allowed_chat_ids: Vec<i64>,
    pub otp_gate: Option<OtpGate>,
    /// Stops the chat turns in flight.
    pub cancel: CancellationToken,
}

impl Bot {
    pub fn new(state: AppState, allowed_chat_ids: Vec<i64>, otp_gate: Option<OtpGate>) -> Self {
        Self {
            state,
            allowed_chat_ids,
            otp_gate,
            cancel: CancellationToken::new(),
        }
    }

    fn log_security(&self, kind: SecurityEventType, chat_id: i64, now: i64) {
        self.state.telegram.log_security(kind, chat_id, now);
    }
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

/// Starts watching for a bot token and runs the bot while one is set. A
/// missing token or database never blocks startup: the watcher waits and
/// checks again. A changed token restarts the bot, and a removed one stops it,
/// within a minute.
pub fn start(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move { supervise(state).await });
}

async fn supervise(state: AppState) {
    // A token getMe refused, so it isn't retried until it changes.
    let mut refused_token: Option<String> = None;
    let mut warned_no_db = false;
    loop {
        match read_config(&state).await {
            Ok(config) => match config.bot_token.clone() {
                Some(token) if refused_token.as_ref() != Some(&token) => {
                    if !state.db.is_ready() {
                        if !warned_no_db {
                            tracing::warn!(
                                "[telegram] bot token set but no database configured; bot disabled"
                            );
                            warned_no_db = true;
                        }
                    } else if !run_bot(&state, config).await {
                        refused_token = Some(token);
                    }
                }
                Some(_) => {}
                None => refused_token = None,
            },
            Err(e) => tracing::warn!("[telegram] couldn't read the bot's secrets: {e}"),
        }
        tokio::time::sleep(CONFIG_RECHECK).await;
    }
}

fn otp_gate_for(config: &TelegramConfig) -> Option<OtpGate> {
    let secret = config.otp_secret.clone()?;
    tracing::info!(
        "[telegram] OTP second factor enabled ({}m window)",
        config.otp_window_minutes
    );
    Some(OtpGate::new(OtpGateOptions {
        secret,
        window_ms: i64::from(config.otp_window_minutes) * 60_000,
        max_failures: None,
        lockout_ms: None,
    }))
}

/// Polls until the token changes. Returns false when Telegram refused the
/// token.
async fn run_bot(state: &AppState, mut config: TelegramConfig) -> bool {
    let Some(token) = config.bot_token.clone() else {
        return true;
    };
    let client = TelegramClient::new(&token);
    let me = match client.get_me().await {
        Ok(me) => me,
        Err(e) => {
            tracing::error!("[telegram] invalid bot token; bot disabled: {e}");
            return false;
        }
    };
    tracing::info!(
        "[telegram] bot @{} online",
        me.username.unwrap_or_else(|| me.id.to_string())
    );
    // The gate's state is in memory, so a new bot relocks every chat.
    let mut bot = Bot::new(
        state.clone(),
        config.allowed_chat_ids.clone(),
        otp_gate_for(&config),
    );

    // Skip the backlog, so a restart doesn't replay messages received while
    // the server was down.
    let mut offset = drain_backlog(&client).await;
    let mut backoff = MIN_BACKOFF;
    let mut conflict_streak = 0u32;
    loop {
        match read_config(state).await {
            Ok(next) if next.bot_token.as_deref() != Some(token.as_str()) => {
                tracing::info!("[telegram] the bot token changed; bot stopped");
                bot.cancel.cancel();
                return true;
            }
            Ok(next) => {
                // A revoked chat must lose access without a restart.
                bot.allowed_chat_ids = next.allowed_chat_ids.clone();
                if (&next.otp_secret, next.otp_window_minutes)
                    != (&config.otp_secret, config.otp_window_minutes)
                {
                    bot.otp_gate = otp_gate_for(&next);
                }
                config = next;
            }
            // Keep the last allowlist rather than act on a failed read.
            Err(e) => tracing::warn!("[telegram] couldn't re-read the bot's secrets: {e}"),
        }
        match client.get_updates(offset, POLL_TIMEOUT).await {
            Ok(updates) => {
                backoff = MIN_BACKOFF;
                conflict_streak = 0;
                for update in updates {
                    offset = update.update_id + 1;
                    if let Some(message) = update.message.filter(|m| m.text.is_some()) {
                        handle_message(&bot, &client, &message).await;
                    }
                }
            }
            Err(e) if is_conflict(&e) => {
                conflict_streak += 1;
                if conflict_streak == 1 {
                    tracing::warn!(
                        "[telegram] getUpdates conflict — another poller holds the slot; retrying (clears once it stops)"
                    );
                }
                if conflict_streak < CONFLICT_PERSIST_STREAK {
                    tokio::time::sleep(CONFLICT_FAST_RETRY).await;
                } else {
                    if conflict_streak == CONFLICT_PERSIST_STREAK {
                        tracing::error!(
                            "[telegram] getUpdates still conflicting after ~1m — another Yarvis instance is likely running; backing off (restart the app if this persists)"
                        );
                    }
                    tokio::time::sleep(CONFLICT_SLOW_RETRY).await;
                }
            }
            Err(e) => {
                conflict_streak = 0;
                tracing::error!("[telegram] poll error; backing off: {e}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}

/// Telegram answers 409 when another `getUpdates` holds the long-poll slot.
/// With one bot that is brief: usually a long poll frozen when the laptop
/// slept, which clears once Telegram times it out.
pub fn is_conflict(error: &TelegramApiError) -> bool {
    error.code == Some(409)
}

/// The offset just past the latest pending update, so the backlog is skipped.
async fn drain_backlog(client: &TelegramClient) -> i64 {
    // Offset -1 returns only the newest update without confirming older ones.
    match client.get_updates(-1, 0).await {
        Ok(latest) => latest.last().map_or(0, |u| u.update_id + 1),
        Err(e) => {
            tracing::warn!("[telegram] backlog drain failed; starting from 0: {e}");
            0
        }
    }
}

pub async fn handle_message(bot: &Bot, api: &dyn BotApi, msg: &TelegramMessage) {
    let chat_id = msg.chat.id;
    if let Err(e) = route_message(bot, api, msg).await {
        tracing::error!("[telegram] message handling failed: {e}");
        // Best effort: the chat may be unreachable too.
        let _ = api
            .send_message(chat_id, "⚠️ Something went wrong handling that.")
            .await;
    }
}

async fn route_message(bot: &Bot, api: &dyn BotApi, msg: &TelegramMessage) -> Result<(), BotError> {
    let chat_id = msg.chat.id;
    let command = parse_command(msg.text.as_deref().unwrap_or_default());
    let now = now_ms();
    match decide_access(&bot.allowed_chat_ids, msg, command.as_ref()) {
        AccessDecision::Ignore => {}
        AccessDecision::Whoami => {
            api.send_message(chat_id, &format!("Your Telegram chat id is: {chat_id}"))
                .await?;
        }
        AccessDecision::Pairing => {
            api.send_message(
                chat_id,
                &format!(
                    "👋 Yarvis isn't paired with this chat yet.\nYour chat id is: {chat_id}\nAdd it under Settings → Telegram in the app to start chatting."
                ),
            )
            .await?;
        }
        AccessDecision::Command => {
            let command = command.expect("a command decision has a command");
            // Ahead of the lock check: it takes a code of its own every time.
            if command.name == "tailscale" {
                return handle_tailscale(bot, api, msg, &command).await;
            }
            // The OTP commands work while locked; every other command waits
            // for an unlock.
            if let Some(gate) = &bot.otp_gate {
                match command.name.as_str() {
                    "unlock" => return handle_unlock(bot, api, gate, msg, &command).await,
                    "lock" => {
                        gate.lock(chat_id);
                        bot.log_security(SecurityEventType::Lock, chat_id, now);
                        api.send_message(chat_id, "🔒 Locked. Send /unlock <code> to resume.")
                            .await?;
                        return Ok(());
                    }
                    name if !COMMANDS_ALLOWED_WHILE_LOCKED.contains(&name)
                        && !gate.is_unlocked(chat_id, now) =>
                    {
                        api.send_message(chat_id, LOCKED_PROMPT).await?;
                        return Ok(());
                    }
                    _ => {}
                }
            }
            let reply = handle_command(&bot.state, chat_id, &command).await?;
            api.send_message(chat_id, &reply).await?;
        }
        AccessDecision::Chat => {
            if bot
                .otp_gate
                .as_ref()
                .is_some_and(|gate| !gate.is_unlocked(chat_id, now))
            {
                api.send_message(chat_id, LOCKED_PROMPT).await?;
                return Ok(());
            }
            handle_chat(bot, api, msg).await?;
        }
    }
    Ok(())
}

/// Checks a `/unlock` code, records the outcome in the security log, and
/// deletes the message so the code doesn't stay in the chat's history.
pub async fn handle_unlock(
    bot: &Bot,
    api: &dyn BotApi,
    gate: &OtpGate,
    msg: &TelegramMessage,
    command: &ParsedCommand,
) -> Result<(), BotError> {
    let chat_id = msg.chat.id;
    let code = command.args.trim();
    if code.is_empty() {
        api.send_message(
            chat_id,
            "Usage: /unlock <code> from your authenticator app.",
        )
        .await?;
        return Ok(());
    }
    let now = now_ms();
    let outcome = gate.unlock(chat_id, code, now);
    // Whatever the outcome, the code leaves the history.
    let _ = api.delete_message(chat_id, msg.message_id).await;
    let until = match outcome {
        Ok(until) => until,
        Err(refusal) => return report_refusal(bot, api, chat_id, refusal, now).await,
    };
    bot.log_security(SecurityEventType::Unlock, chat_id, now);
    let until = Local
        .timestamp_millis_opt(until)
        .single()
        .map_or_else(String::new, |t| t.format("%I:%M %p").to_string());
    api.send_message(chat_id, &format!("🔓 Unlocked until {until}."))
        .await?;
    Ok(())
}

async fn report_refusal(
    bot: &Bot,
    api: &dyn BotApi,
    chat_id: i64,
    refusal: CodeRefusal,
    now: i64,
) -> Result<(), BotError> {
    let (kind, reply) = match refusal {
        CodeRefusal::BadCode { remaining_attempts } => (
            SecurityEventType::Failed,
            format!(
                "❌ Invalid or already used code. {remaining_attempts} attempt(s) left before lockout."
            ),
        ),
        CodeRefusal::LockedOut { retry_after_ms } => {
            let minutes = (retry_after_ms + 59_999) / 60_000;
            (
                SecurityEventType::Lockout,
                format!("⛔ Too many attempts. Try again in {minutes} min."),
            )
        }
    };
    bot.log_security(kind, chat_id, now);
    api.send_message(chat_id, &reply).await?;
    Ok(())
}

/// Publishes the server on the user's tailnet. It makes the machine reachable
/// from others, so it needs a code of its own even while the chat is unlocked,
/// and is refused when OTP is off.
async fn handle_tailscale(
    bot: &Bot,
    api: &dyn BotApi,
    msg: &TelegramMessage,
    command: &ParsedCommand,
) -> Result<(), BotError> {
    let chat_id = msg.chat.id;
    let Some(gate) = &bot.otp_gate else {
        api.send_message(
            chat_id,
            "/tailscale needs a code every time. Turn on two-factor unlock under Settings → Telegram first.",
        )
        .await?;
        return Ok(());
    };
    let code = command.args.trim();
    if code.is_empty() {
        api.send_message(
            chat_id,
            "Usage: /tailscale <code> with a new code from your authenticator app.",
        )
        .await?;
        return Ok(());
    }
    let now = now_ms();
    let outcome = gate.authorize(chat_id, code, now);
    // Whatever the outcome, the code leaves the history.
    let _ = api.delete_message(chat_id, msg.message_id).await;
    if let Err(refusal) = outcome {
        return report_refusal(bot, api, chat_id, refusal, now).await;
    }
    bot.log_security(SecurityEventType::Tailscale, chat_id, now);
    // Best effort: the code is spent, so carry on even if this isn't sent.
    let _ = api
        .send_message(chat_id, "🌐 Connecting to Tailscale…")
        .await;

    let bind = bot.state.config.server.bind;
    let reply = match bot.state.telegram.tailscale.publish(bind).await {
        Ok(host) => {
            let mut reply = format!("✅ Yarvis is on your tailnet at https://{host}");
            if !host_allowed(&bot.state, &host) {
                reply.push_str(&format!(
                    "\n\n⚠️ The server refuses that address until you add \"https://{host}\" to origins under [auth] in server.toml and restart it."
                ));
            }
            reply
        }
        Err(e) => {
            tracing::warn!("[telegram] couldn't publish on Tailscale: {e}");
            format!("⚠️ {e}")
        }
    };
    api.send_message(chat_id, &reply).await?;
    Ok(())
}

/// Runs a chat turn for a plain message and sends the reply as one message.
/// The bot can't show an approval prompt, so the turn gets no approval hooks:
/// the destructive built-ins and MCP tools are left out of it.
async fn handle_chat(bot: &Bot, api: &dyn BotApi, msg: &TelegramMessage) -> Result<(), BotError> {
    let state = &bot.state;
    let chat_id = msg.chat.id;
    let db = state.db.pool()?;
    // Who sent it, so the in-app history shows the Telegram origin and sender.
    let user_metadata = ChatMessageMetadata {
        source: Some(MessageSource::Telegram),
        telegram_user_id: msg.from.as_ref().map(|f| f.id),
        telegram_username: msg.from.as_ref().and_then(|f| f.username.clone()),
        telegram_first_name: msg.from.as_ref().and_then(|f| f.first_name.clone()),
        ..ChatMessageMetadata::default()
    };
    let (chat, ctx) = tokio::join!(
        get_chat_state(db, chat_id),
        provider_context(&state.secrets, &state.settings),
    );
    let (chat, ctx) = (chat?, ctx?);

    // The chat's /setmodel choice, else the first available provider.
    let chosen = chat
        .as_ref()
        .and_then(|c| c.provider.clone().zip(c.model.clone()));
    let Some((provider, model_id)) =
        chosen.or_else(|| default_provider_model(&ctx).map(|d| (d.provider, d.model)))
    else {
        api.send_message(
            chat_id,
            "No LLM provider is configured. Add an API key in Settings first.",
        )
        .await?;
        return Ok(());
    };
    let model = match resolve_model(&ctx, &provider, &model_id, None) {
        Ok(model) => model,
        Err(e) => {
            api.send_message(
                chat_id,
                &format!(
                    "⚠️ Model unavailable ({provider} / {model_id}): {}. Try /setmodel.",
                    describe_error(&e)
                ),
            )
            .await?;
            return Ok(());
        }
    };

    // The chat the user was last talking to, or a new one on first contact.
    let session_id = match chat.and_then(|c| c.active_session_id) {
        Some(id) => id,
        None => {
            let session = create_session(db, None, false).await?;
            set_active_session(db, chat_id, session.id).await?;
            session.id
        }
    };

    let mut params = AgentTurnParams::new(
        state.clone(),
        model,
        session_id,
        msg.text.clone().unwrap_or_default(),
    );
    params.budget = get_chat_budget(&state.settings, &ctx, &provider, &model_id).await?;
    params.model_ref = Some(ModelRef {
        provider,
        model: model_id,
    });
    params.user_metadata = Some(user_metadata);
    params.cancel = bot.cancel.child_token();
    params.provider_ctx = Some(Arc::new(ctx));

    let mut full = String::new();
    let mut attention_reason = None;
    let mut error_message = None;
    let mut turn = run_agent_turn(params);
    // The first tick is immediate, so the indicator shows at once and is
    // refreshed for as long as the reply takes.
    let mut typing = tokio::time::interval(TYPING_REFRESH);
    loop {
        tokio::select! {
            event = turn.next() => match event {
                Some(AgentEvent::Done { text, .. }) => full = text,
                Some(AgentEvent::Attention { reason }) => attention_reason = reason,
                Some(AgentEvent::Error { message, .. }) => error_message = Some(message),
                Some(_) => {}
                None => break,
            },
            _ = typing.tick() => {
                let _ = api.send_typing(chat_id).await;
            }
        }
    }

    if let Some(message) = error_message {
        api.send_message(chat_id, &format!("⚠️ {message}")).await?;
        return Ok(());
    }
    let mut out = strip_app_links(&full).trim().to_string();
    if out.is_empty() {
        out = "(no response)".to_string();
    }
    if let Some(reason) = attention_reason {
        out.push_str(&format!("\n\n🔔 {reason}"));
    }
    api.send_message(chat_id, &out).await?;
    Ok(())
}

static APP_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[([^\]]+)\]\(yarvis://[^)\s]*\)").expect("the app link pattern compiles")
});

/// Telegram shows replies as plain text, where a `[label](yarvis://…)` link
/// written for the desktop app leads nowhere. The label names the page
/// ("Settings → Credentials"), so it stays.
pub fn strip_app_links(text: &str) -> String {
    APP_LINK.replace_all(text, "$1").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_a_409_telegram_error_and_nothing_else() {
        assert!(is_conflict(&TelegramApiError::new("Conflict", Some(409))));
        assert!(!is_conflict(&TelegramApiError::new(
            "Too Many Requests",
            Some(429)
        )));
        assert!(!is_conflict(&TelegramApiError::new("Conflict", None)));
    }

    #[test]
    fn keeps_the_label_of_an_in_app_link_which_telegram_cant_open() {
        assert_eq!(
            strip_app_links("Open [Settings → Credentials](yarvis://settings/credentials)."),
            "Open Settings → Credentials."
        );
    }

    #[test]
    fn leaves_web_links_alone() {
        let text = "See [#12](https://github.com/o/r/pull/12)";
        assert_eq!(strip_app_links(text), text);
    }
}
