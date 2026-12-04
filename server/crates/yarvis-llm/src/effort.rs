//! How hard a model thinks before it answers.

use serde::{Deserialize, Serialize};

/// A provider-neutral effort level. It is chosen wherever the model is chosen
/// rather than fixed on the model, since the right level depends on the job:
/// a tool-call judgement wants it low, a planning turn may want it high.
///
/// Each provider client maps the level onto its own field, clamping one it
/// doesn't have. The OpenAI-shaped clients send it as-is, so a proxy's model
/// has to accept it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

impl ReasoningEffort {
    pub const ALL: [ReasoningEffort; 5] = [
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.as_str() == value)
    }
}
