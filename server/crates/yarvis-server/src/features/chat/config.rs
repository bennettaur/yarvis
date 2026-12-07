//! How much room one chat turn gets. Lives at the `chatConfig` key in
//! `~/.yarvis/settings.json`, beside the other structural settings: it decides
//! how the server behaves rather than recording anything the user produced,
//! and a turn reads it on a path that must work whether or not Postgres is up.

use serde::{Deserialize, Serialize};
use yarvis_llm::registry::{ProviderContext, model_compact_at_tokens};

use crate::settings::{SectionError, SectionUpdate, SettingsStore};

const SETTINGS_KEY: &str = "chatConfig";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatConfig {
    /// Tool-calling steps one turn may take before it is stopped.
    pub max_steps: u32,
    /// Output tokens one reply may use. `None` leaves the provider's own limit.
    pub max_output_tokens: Option<u32>,
    /// Characters of each tool result kept for the activity list and stored
    /// with the message. The model always sees the whole result.
    pub tool_result_chars: u32,
    /// Estimated history size, in tokens, past which the older messages are
    /// summarized.
    pub compact_at_tokens: u64,
}

/// Enough steps to finish multi-step work, and no output cap. A turn that
/// runs out of steps ends with no reply, having already paid for its tool
/// calls, so the budget errs high: the step limit is a runaway guard, not a
/// throttle. A second, lower output cap would only truncate a long answer.
pub const DEFAULT_CHAT_CONFIG: ChatConfig = ChatConfig {
    max_steps: 100,
    max_output_tokens: None,
    tool_result_chars: 400,
    compact_at_tokens: 200_000,
};

/// Bounds the route validates against, so a typo can't cost a fortune.
pub const MAX_STEPS_CEILING: u32 = 500;
pub const MAX_OUTPUT_TOKENS_CEILING: u32 = 200_000;
/// `read_browser_page` returns at most 60,000 characters, so this keeps a
/// whole one plus its wrapping.
pub const MAX_TOOL_RESULT_CHARS_CEILING: u32 = 100_000;
pub const MIN_COMPACT_AT_TOKENS: u64 = 10_000;
pub const MAX_COMPACT_AT_TOKENS: u64 = 2_000_000;

/// The section as stored. Any field may be missing from a file written before
/// it existed, and `maxOutputTokens: null` is an explicit "no cap".
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredChatConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    max_steps: Option<u32>,
    #[serde(default)]
    max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_result_chars: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compact_at_tokens: Option<u64>,
}

/// The stored budget merged over the defaults.
pub async fn get_chat_config(settings: &SettingsStore) -> Result<ChatConfig, SectionError> {
    let Some(stored) = settings
        .read_section_async::<StoredChatConfig>(SETTINGS_KEY)
        .await?
    else {
        return Ok(DEFAULT_CHAT_CONFIG);
    };
    Ok(ChatConfig {
        max_steps: stored.max_steps.unwrap_or(DEFAULT_CHAT_CONFIG.max_steps),
        max_output_tokens: stored.max_output_tokens,
        tool_result_chars: stored
            .tool_result_chars
            .unwrap_or(DEFAULT_CHAT_CONFIG.tool_result_chars),
        compact_at_tokens: stored
            .compact_at_tokens
            .unwrap_or(DEFAULT_CHAT_CONFIG.compact_at_tokens),
    })
}

/// The budget for a turn on one model: the stored settings, with the model's
/// own compaction threshold over the global one when it has one. `ctx` is
/// the one the turn resolved its model from, so the catalogue isn't read
/// twice.
pub async fn get_chat_budget(
    settings: &SettingsStore,
    ctx: &ProviderContext,
    provider: &str,
    model: &str,
) -> Result<ChatConfig, SectionError> {
    let budget = get_chat_config(settings).await?;
    Ok(match model_compact_at_tokens(ctx, provider, model) {
        Some(per_model) => ChatConfig {
            compact_at_tokens: per_model,
            ..budget
        },
        None => budget,
    })
}

/// Stores the budget as the whole section, replacing whatever was there.
pub async fn save_chat_config(
    settings: &SettingsStore,
    input: ChatConfig,
) -> Result<ChatConfig, SectionError> {
    settings
        .with_section_async::<StoredChatConfig, _, _>(SETTINGS_KEY, move |_| {
            let next = StoredChatConfig {
                max_steps: Some(input.max_steps),
                max_output_tokens: input.max_output_tokens,
                tool_result_chars: Some(input.tool_result_chars),
                compact_at_tokens: Some(input.compact_at_tokens),
            };
            (SectionUpdate::Save(next), input)
        })
        .await
}
