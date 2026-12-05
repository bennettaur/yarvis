//! What the bot does with an incoming message, decided from the message and
//! the allowlist alone, with no I/O, so the access boundary is testable on its
//! own. Ported from `sidecar/src/telegram/access.ts`.

use super::client::TelegramMessage;
use super::commands::ParsedCommand;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessDecision {
    /// Dropped without a reply: not a private chat, a bot sender, or a chat
    /// not on an allowlist that exists.
    Ignore,
    /// Reply with the caller's chat id. The one command answered before the
    /// allowlist, so the user can find the id to add.
    Whoami,
    /// No allowlist yet: tell the user how to pair.
    Pairing,
    /// An allowlisted chat sent a slash command.
    Command,
    /// An allowlisted chat sent a plain message for the agent.
    Chat,
}

/// The bot is a single-operator tool, so it only engages in private chats: a
/// group's id on the allowlist would let everyone in that group drive the
/// user's assistant. Bot senders are ignored to avoid loops.
pub fn decide_access(
    allowed_chat_ids: &[i64],
    msg: &TelegramMessage,
    command: Option<&ParsedCommand>,
) -> AccessDecision {
    if msg.chat.kind != "private" {
        return AccessDecision::Ignore;
    }
    if msg.from.as_ref().is_some_and(|f| f.is_bot) {
        return AccessDecision::Ignore;
    }
    // Reveals only the caller's own id, and is how the user discovers it.
    if command.is_some_and(|c| c.name == "whoami") {
        return AccessDecision::Whoami;
    }
    if !allowed_chat_ids.contains(&msg.chat.id) {
        // Not paired yet: guide the user. Paired with someone else: stay
        // silent rather than answer strangers.
        return if allowed_chat_ids.is_empty() {
            AccessDecision::Pairing
        } else {
            AccessDecision::Ignore
        };
    }
    if command.is_some() {
        AccessDecision::Command
    } else {
        AccessDecision::Chat
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::telegram::client::{TelegramChat, TelegramUser};
    use crate::features::telegram::commands::parse_command;

    fn private_msg(chat_id: i64, text: &str, is_bot: bool) -> TelegramMessage {
        TelegramMessage {
            message_id: 1,
            from: Some(TelegramUser {
                id: chat_id,
                is_bot,
                username: None,
                first_name: None,
            }),
            chat: TelegramChat {
                id: chat_id,
                kind: "private".into(),
            },
            date: 0,
            text: Some(text.into()),
        }
    }

    fn decide(allowed: &[i64], msg: &TelegramMessage) -> AccessDecision {
        let command = parse_command(msg.text.as_deref().unwrap_or_default());
        decide_access(allowed, msg, command.as_ref())
    }

    #[test]
    fn ignores_non_private_chats_even_if_the_chat_id_is_allowlisted() {
        let mut group = private_msg(42, "hello", false);
        group.chat.kind = "group".into();
        group.from.as_mut().unwrap().id = 999;
        assert_eq!(decide_access(&[42], &group, None), AccessDecision::Ignore);
    }

    #[test]
    fn ignores_messages_from_bot_senders() {
        assert_eq!(
            decide(&[42], &private_msg(42, "hello", true)),
            AccessDecision::Ignore
        );
    }

    #[test]
    fn answers_whoami_even_when_not_on_the_allowlist() {
        assert_eq!(
            decide(&[], &private_msg(7, "/whoami", false)),
            AccessDecision::Whoami
        );
        assert_eq!(
            decide(&[42], &private_msg(7, "/whoami", false)),
            AccessDecision::Whoami
        );
    }

    #[test]
    fn offers_pairing_when_no_allowlist_is_configured() {
        assert_eq!(
            decide(&[], &private_msg(7, "hello", false)),
            AccessDecision::Pairing
        );
    }

    #[test]
    fn stays_silent_to_non_allowlisted_chats_once_an_allowlist_exists() {
        assert_eq!(
            decide(&[42], &private_msg(7, "hello", false)),
            AccessDecision::Ignore
        );
        assert_eq!(
            decide(&[42], &private_msg(7, "/new_chat", false)),
            AccessDecision::Ignore
        );
    }

    #[test]
    fn routes_allowlisted_commands_and_plain_messages_distinctly() {
        assert_eq!(
            decide(&[42], &private_msg(42, "/new_chat", false)),
            AccessDecision::Command
        );
        assert_eq!(
            decide(&[42], &private_msg(42, "hello there", false)),
            AccessDecision::Chat
        );
    }
}
