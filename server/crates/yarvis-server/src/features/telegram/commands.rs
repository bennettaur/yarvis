//! Slash commands an allowlisted chat can send.

use yarvis_llm::catalog::ModelCapability;
use yarvis_llm::registry::{ProviderInfo, available_providers, pick_default_model};

use super::BotError;
use super::service::{get_chat_state, set_active_session, set_provider_model};
use crate::AppState;
use crate::features::chat::service::{create_session, list_sessions};
use crate::features::llm::provider_context;

/// A command's bare name (no slash, lowercased) and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCommand {
    pub name: String,
    pub args: String,
}

/// Parses a slash command that opens the message, or `None` for anything else.
/// Telegram appends `@botname` to commands in groups (`/help@yarvis_bot`), so
/// that suffix is dropped.
pub fn parse_command(text: &str) -> Option<ParsedCommand> {
    let mut words = text.split_whitespace();
    let head = words.next()?.strip_prefix('/')?;
    let name = head.split('@').next().unwrap_or_default().to_lowercase();
    if name.is_empty() {
        return None;
    }
    Some(ParsedCommand {
        name,
        args: words.collect::<Vec<_>>().join(" "),
    })
}

pub const HELP_TEXT: &str = "Yarvis remote control. Just send a message to chat. Commands:

/new_chat — start a fresh chat session
/chats — list recent sessions
/switch <n> — switch to session number <n> from /chats
/model — show the current provider/model and the available options
/setmodel <provider> <model> — reply using a specific provider/model
/whoami — show your Telegram chat id
/help — show this message

When OTP is enabled: /unlock <code> — unlock with your authenticator code; /lock — lock now; /tailscale <code> — put Yarvis on your tailnet (needs a new code every time)";

/// How many sessions `/chats` lists.
const CHATS_LISTED: usize = 20;

fn session_label(title: Option<&str>) -> &str {
    title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or("(untitled)")
}

/// The reply to a command from an allowlisted chat. `/whoami` is answered
/// before the allowlist, so it doesn't reach here. An unknown command gets a
/// nudge towards `/help` rather than silence, so a typo is recoverable.
///
/// Telegram clients treat `-` and `_` differently, so `/new_chat`,
/// `/new-chat` and `/newchat` are all accepted.
pub async fn handle_command(
    state: &AppState,
    chat_id: i64,
    command: &ParsedCommand,
) -> Result<String, BotError> {
    match command.name.as_str() {
        "help" | "start" => Ok(HELP_TEXT.to_string()),
        "new_chat" | "new-chat" | "newchat" => {
            let db = state.db.pool()?;
            let session = create_session(db, None, false).await?;
            set_active_session(db, chat_id, session.id).await?;
            Ok("🆕 Started a new chat.".to_string())
        }
        "chats" => {
            let sessions = list_sessions(state.db.pool()?).await?;
            if sessions.is_empty() {
                return Ok("No chats yet. Send a message to start one.".to_string());
            }
            let mut lines = vec!["Recent chats (use /switch <n>):".to_string()];
            lines.extend(
                sessions
                    .iter()
                    .take(CHATS_LISTED)
                    .enumerate()
                    .map(|(i, s)| format!("{}. {}", i + 1, session_label(s.title.as_deref()))),
            );
            Ok(lines.join("\n"))
        }
        "switch" => {
            // As JavaScript's `Number`, so "3.0" is 3 and "" is refused.
            let n = command
                .args
                .parse::<f64>()
                .ok()
                .filter(|n| n.fract() == 0.0 && *n >= 1.0);
            let Some(n) = n else {
                return Ok("Usage: /switch <n>, where <n> is a number from /chats.".to_string());
            };
            let db = state.db.pool()?;
            let sessions = list_sessions(db).await?;
            let Some(target) = sessions.get(n as usize - 1) else {
                return Ok(format!("No chat #{n}. Run /chats to see the list."));
            };
            set_active_session(db, chat_id, target.id).await?;
            Ok(format!(
                "✅ Switched to #{n}: {}",
                session_label(target.title.as_deref())
            ))
        }
        "model" => show_model(state, chat_id).await,
        "setmodel" | "set_model" => set_model(state, chat_id, &command.args).await,
        other => Ok(format!(
            "Unknown command: /{other}. Send /help for the list."
        )),
    }
}

fn available_models_text(providers: &[ProviderInfo]) -> String {
    let usable: Vec<_> = providers
        .iter()
        .filter(|p| p.available && !p.models.is_empty())
        .collect();
    if usable.is_empty() {
        return "No providers are configured.".to_string();
    }
    let mut lines = vec!["Available:".to_string()];
    lines.extend(usable.iter().map(|p| {
        let models: Vec<&str> = p.models.iter().map(|m| m.id.as_str()).collect();
        format!("• {}: {}", p.id, models.join(", "))
    }));
    lines.join("\n")
}

/// Chat-capable only: the bot has nowhere to play audio, so a speech model is
/// never an answer to `/setmodel`.
async fn chat_providers(state: &AppState) -> Result<Vec<ProviderInfo>, BotError> {
    let ctx = provider_context(&state.secrets, &state.settings).await?;
    Ok(available_providers(&ctx, Some(ModelCapability::Chat)))
}

async fn show_model(state: &AppState, chat_id: i64) -> Result<String, BotError> {
    let (chat, providers) = tokio::join!(
        async { Ok::<_, BotError>(get_chat_state(state.db.pool()?, chat_id).await?) },
        chat_providers(state),
    );
    let (chat, providers) = (chat?, providers?);
    let list = available_models_text(&providers);
    if let Some((provider, model)) = chat.and_then(|c| c.provider.zip(c.model)) {
        return Ok(format!(
            "Current: {provider} / {model} (set via /setmodel)\n\n{list}"
        ));
    }
    Ok(match pick_default_model(&providers) {
        Some(default) => format!(
            "Current: {} / {} (default)\n\n{list}",
            default.provider, default.model
        ),
        None => format!("No provider is configured. Add an API key in Settings first.\n\n{list}"),
    })
}

async fn set_model(state: &AppState, chat_id: i64, args: &str) -> Result<String, BotError> {
    let providers = chat_providers(state).await?;
    let mut words = args.split_whitespace();
    let (Some(provider), Some(model)) = (words.next(), words.next()) else {
        return Ok(format!(
            "Usage: /setmodel <provider> <model>\n\n{}",
            available_models_text(&providers)
        ));
    };
    let Some(found) = providers.iter().find(|p| p.id == provider && p.available) else {
        return Ok(format!(
            "Unknown or unavailable provider: {provider}\n\n{}",
            available_models_text(&providers)
        ));
    };
    if !found.models.is_empty() && !found.models.iter().any(|m| m.id == model) {
        return Ok(format!(
            "{provider} has no chat model called {model}.\n\n{}",
            available_models_text(&providers)
        ));
    }
    set_provider_model(state.db.pool()?, chat_id, provider, model).await?;
    Ok(format!("✅ Replies will use {provider} / {model}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(name: &str, args: &str) -> Option<ParsedCommand> {
        Some(ParsedCommand {
            name: name.into(),
            args: args.into(),
        })
    }

    mod parse_command {
        use super::*;

        #[test]
        fn returns_null_for_non_commands() {
            assert_eq!(parse_command("hello there"), None);
            assert_eq!(parse_command("  no slash here"), None);
            assert_eq!(parse_command(""), None);
        }

        #[test]
        fn parses_a_bare_command() {
            assert_eq!(parse_command("/help"), parsed("help", ""));
        }

        #[test]
        fn lowercases_the_command_name() {
            assert_eq!(parse_command("/HELP"), parsed("help", ""));
        }

        #[test]
        fn captures_arguments_after_the_command() {
            assert_eq!(parse_command("/switch 3"), parsed("switch", "3"));
            assert_eq!(parse_command("/switch   3  "), parsed("switch", "3"));
        }

        #[test]
        fn strips_the_botname_suffix_used_in_groups() {
            assert_eq!(parse_command("/help@yarvis_bot"), parsed("help", ""));
            assert_eq!(parse_command("/switch@yarvis_bot 2"), parsed("switch", "2"));
        }

        #[test]
        fn returns_null_for_a_lone_slash() {
            assert_eq!(parse_command("/"), None);
        }

        #[test]
        fn trims_surrounding_whitespace_before_parsing() {
            assert_eq!(parse_command("  /new_chat  "), parsed("new_chat", ""));
        }
    }
}
