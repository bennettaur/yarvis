//! The `callReason` argument every approved tool call carries: the model's
//! own account of why it is making the call. It is shown on the approval bar
//! and weighed by the reviewer, and never counts as the user asking.

use serde_json::Value;
use yarvis_llm::types::ToolSpec;

pub const CALL_REASON_FIELD: &str = "callReason";
pub const MAX_CALL_REASON_CHARS: usize = 300;

/// The spec with a required `callReason` string property added.
pub fn with_call_reason(_spec: &ToolSpec) -> ToolSpec {
    unimplemented!("mcp: with_call_reason")
}

/// Takes `callReason` out of the arguments. A reason over the cap is cut.
pub fn split_call_reason(_args: Value) -> (Option<String>, Value) {
    unimplemented!("mcp: split_call_reason")
}
