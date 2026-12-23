//! The JSON columns of `chat_messages` that other modules read and write.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::tool_family::ScheduledTaskOrigin;

/// Where a chat message came from (`chat_messages.metadata`). The in-app chat
/// leaves it null. `source` decides approvals: a spoken turn was never
/// proof-read, so the destructive tools ask first on it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessageMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<MessageSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_user_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telegram_first_name: Option<String>,
    /// Set on the `system` row that stands in for the start of a long chat.
    /// The row's content is the summary; replay resumes after
    /// `through_message_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<Compaction>,
    /// Set on a scheduled task's turn: the assistant wrote this message, not
    /// the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_task: Option<ScheduledTaskMarker>,
    /// Keys this build doesn't model, kept so a rewrite doesn't drop them.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MessageSource {
    Telegram,
    Voice,
    /// The Chrome side panel: typed, but it carries the page's own text.
    Browser,
    /// Speech the Chrome side panel captured from a tab, such as a meeting:
    /// transcribed, and mostly said by people other than the user.
    Meeting,
    /// A pass of the heads-down loop, which runs with nobody watching.
    HeadsDown,
    /// A scheduled task's turn, which the assistant wrote for itself.
    ScheduledTask,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Compaction {
    pub through_message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskMarker {
    pub id: String,
    pub attempt: u32,
    pub origin: ScheduledTaskOrigin,
}

/// One tool call the assistant made during a turn (`chat_messages.tool_calls`),
/// kept so a reloaded thread shows what it did. Written by chat, heads-down
/// and the specialists.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolActivity {
    /// The tool call id, unique within the turn.
    pub id: String,
    pub name: String,
    /// The MCP server that owns the tool, when it came from one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    pub status: ToolActivityStatus,
    /// A short rendering of the result or the error, capped before storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// `Pending` until the call comes back; a turn that ended first leaves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolActivityStatus {
    Pending,
    Ok,
    Error,
    Denied,
}

/// The result recorded for a call still running when its turn ended. Whether
/// it took effect is unknown: the tool may have finished after the stream died.
pub const CUT_SHORT_RESULT: &str = "The turn ended before this finished.";
