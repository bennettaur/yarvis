//! Which built-ins ask before they run, derived from each tool's `Confirm`
//! and `scheduled_task_ok` rather than kept as name lists.

use std::collections::BTreeSet;

use super::tool_family::ToolFamily;

/// Built-ins that ask on every turn, typed or spoken.
pub fn always_confirm(_families: &[ToolFamily]) -> BTreeSet<String> {
    unimplemented!("chat: always_confirm")
}

/// Built-ins that ask on a spoken, scheduled-task or browser turn, or once
/// the turn has read untrusted content.
pub fn destructive(_families: &[ToolFamily]) -> BTreeSet<String> {
    unimplemented!("chat: destructive")
}

/// The read-only built-ins a scheduled task's turn is offered.
pub fn scheduled_task_tools(_families: &[ToolFamily]) -> BTreeSet<String> {
    unimplemented!("chat: scheduled_task_tools")
}
