//! What a headless run reports while it works, as streamed to the UI and kept
//! for replay. Mirrored by `src/lib/agentRuns.ts` in the frontend.
//!
//! `subagent_id` on `Text` and `Tool` is the id of the delegation that
//! produced it (the `Subagent` event with the same `id`), or `None` for the
//! main agent, so a view can nest a subagent's work under it.
//!
//! A run ends with exactly one of `Result` (it succeeded) or `Error` (it
//! failed), unless it was cancelled, and then `Done`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AgentRunEvent {
    Status {
        message: String,
    },
    Text {
        text: String,
        subagent_id: Option<String>,
    },
    Tool {
        id: String,
        name: String,
        summary: String,
        subagent_id: Option<String>,
    },
    Subagent {
        phase: SubagentPhase,
        id: String,
        /// The subagent type, e.g. "general-purpose" or a plugin agent's name.
        name: String,
        description: String,
        /// Set on `Stop`: whether the delegation ended in an error or never ended.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failed: Option<bool>,
    },
    Result {
        /// The structured output, validated against the run's schema; null without one.
        output: Value,
        /// The final answer as text.
        text: String,
        cost_usd: Option<f64>,
        duration_ms: Option<i64>,
        session_id: Option<String>,
    },
    Error {
        message: String,
    },
    /// Always the last event of a run. Why a failed run failed is the `Error` before it.
    Done {
        status: AgentRunFinalStatus,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentPhase {
    Start,
    Stop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunFinalStatus {
    Succeeded,
    Failed,
    Cancelled,
}

impl AgentRunFinalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl AgentRunEvent {
    pub fn status(message: impl Into<String>) -> Self {
        Self::Status {
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn serializes_in_the_shape_the_frontend_reads() {
        let tool = AgentRunEvent::Tool {
            id: "t".into(),
            name: "Read".into(),
            summary: "a.txt".into(),
            subagent_id: None,
        };
        assert_eq!(
            serde_json::to_value(&tool).unwrap(),
            json!({ "type": "tool", "id": "t", "name": "Read", "summary": "a.txt", "subagentId": null })
        );
        let start = AgentRunEvent::Subagent {
            phase: SubagentPhase::Start,
            id: "x".into(),
            name: "n".into(),
            description: "d".into(),
            failed: None,
        };
        assert_eq!(
            serde_json::to_value(&start).unwrap(),
            json!({ "type": "subagent", "phase": "start", "id": "x", "name": "n", "description": "d" })
        );
        let done = AgentRunEvent::Done {
            status: AgentRunFinalStatus::Succeeded,
        };
        assert_eq!(
            serde_json::to_string(&done).unwrap(),
            r#"{"type":"done","status":"succeeded"}"#
        );
        let result = AgentRunEvent::Result {
            output: Value::Null,
            text: String::new(),
            cost_usd: Some(0.5),
            duration_ms: Some(10),
            session_id: None,
        };
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!({ "type": "result", "output": null, "text": "", "costUsd": 0.5, "durationMs": 10, "sessionId": null })
        );
    }
}
