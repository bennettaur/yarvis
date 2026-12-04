//! Which built-ins ask before they run, derived from each tool's `Confirm`
//! and `scheduled_task_ok` rather than kept as name lists. `tests/app/chat.rs`
//! pins the derived sets to the sidecar's lists, so adding a tool to one is a
//! reviewed change there too.
//!
//! A typed turn is read before it is sent; a spoken one is not, and neither
//! is a scheduled task's or a side-panel turn carrying a page's text. The
//! tools that ask on such a turn either can't be undone, are visible to
//! people outside this machine, or hand control to an agent session that can
//! do both. The always-confirmed ones reach people outside this machine, so
//! they ask on every turn.

use std::collections::BTreeSet;

use serde_json::Value;

use super::tool_family::{Confirm, ToolFamily};

fn names_where(families: &[ToolFamily], keep: impl Fn(&Confirm) -> bool) -> BTreeSet<String> {
    families
        .iter()
        .flat_map(|f| &f.tools)
        .filter(|t| keep(&t.confirm))
        .map(|t| t.tool.spec().name.clone())
        .collect()
}

/// Built-ins that ask on every turn, typed or spoken.
pub fn always_confirm(families: &[ToolFamily]) -> BTreeSet<String> {
    names_where(families, |c| matches!(c, Confirm::Always))
}

/// Built-ins that ask on a spoken, scheduled-task or browser turn, or once
/// the turn has read untrusted content.
pub fn destructive(families: &[ToolFamily]) -> BTreeSet<String> {
    names_where(families, |c| {
        matches!(c, Confirm::Destructive | Confirm::DestructiveOr(_))
    })
}

/// The read-only built-ins a scheduled task's turn is offered. A scheduled
/// task runs a prompt the model wrote for itself and nobody watches it, so
/// it gets what it needs to look and report and nothing that writes.
pub fn scheduled_task_tools(families: &[ToolFamily]) -> BTreeSet<String> {
    families
        .iter()
        .flat_map(|f| &f.tools)
        .filter(|t| t.scheduled_task_ok)
        .map(|t| t.tool.spec().name.clone())
        .collect()
}

/// An `update_artifact` call that replaces or renames rather than appends:
/// as lossy as a delete.
pub fn rewrites_artifact(args: &Value) -> bool {
    args.get("content").is_some() || args.get("title").is_some()
}

/// Anything but a bare `/compact`, which only summarizes the session's own
/// context.
pub fn not_bare_compact(args: &Value) -> bool {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .map(|c| c.trim().trim_start_matches('/').to_lowercase())
        .unwrap_or_default();
    let rest = args
        .get("arguments")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    !(command == "compact" && rest.is_empty())
}

/// An `update_diagram` call that may change what is already drawn. One
/// marked `addOnly` can't, so it skips the prompt the way an append does.
pub fn changes_diagram(args: &Value) -> bool {
    args.get("addOnly") != Some(&Value::Bool(true)) || args.get("title").is_some()
}

/// A boolean argument the model set to true.
pub fn flag_set(args: &Value, name: &str) -> bool {
    args.get(name) == Some(&Value::Bool(true))
}

/// An argument the model gave at all, null included, as the sidecar's
/// `!== undefined` read it.
pub fn arg_given(args: &Value, name: &str) -> bool {
    args.get(name).is_some()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::features::chat::tool_family::{FamilyTool, ToolPolicy};

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn derives_each_set_from_the_flags() {
        let tool = |name: &str| {
            yarvis_llm::generate::tool(name, "", json!({}), |_, _| {
                Box::pin(async { Ok(json!(null)) })
            })
        };
        let families = vec![ToolFamily {
            name: "test",
            policy: ToolPolicy::Always,
            tools: vec![
                FamilyTool {
                    tool: tool("a"),
                    confirm: Confirm::Always,
                    scheduled_task_ok: false,
                },
                FamilyTool {
                    tool: tool("b"),
                    confirm: Confirm::Destructive,
                    scheduled_task_ok: false,
                },
                FamilyTool {
                    tool: tool("c"),
                    confirm: Confirm::DestructiveOr(Arc::new(|_| true)),
                    scheduled_task_ok: false,
                },
                FamilyTool {
                    tool: tool("d"),
                    confirm: Confirm::When(Arc::new(|_| true)),
                    scheduled_task_ok: true,
                },
            ],
        }];
        assert_eq!(always_confirm(&families), set(&["a"]));
        assert_eq!(destructive(&families), set(&["b", "c"]));
        assert_eq!(scheduled_task_tools(&families), set(&["d"]));
    }

    #[test]
    fn a_bare_compact_is_the_one_slash_command_that_doesnt_ask() {
        assert!(!not_bare_compact(&json!({ "command": "/compact" })));
        assert!(!not_bare_compact(
            &json!({ "command": " Compact ", "arguments": " " })
        ));
        assert!(not_bare_compact(
            &json!({ "command": "compact", "arguments": "focus" })
        ));
        assert!(not_bare_compact(&json!({ "command": "do-code-review" })));
    }

    #[test]
    fn an_append_doesnt_rewrite_an_artifact() {
        assert!(!rewrites_artifact(&json!({ "id": "a", "append": "more" })));
        assert!(rewrites_artifact(&json!({ "id": "a", "content": "new" })));
        assert!(rewrites_artifact(&json!({ "id": "a", "title": "t" })));
    }

    #[test]
    fn only_an_add_only_diagram_update_without_a_title_skips_the_prompt() {
        assert!(!changes_diagram(&json!({ "addOnly": true })));
        assert!(changes_diagram(&json!({ "addOnly": true, "title": "x" })));
        assert!(changes_diagram(&json!({})));
    }
}
