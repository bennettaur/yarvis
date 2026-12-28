//! What a pass did, kept even when it fails. A turn that ends on an error
//! saves nothing of its own, so the pass folds the turn's events into this
//! record and saves it itself. The record is also what tells a retry, or the
//! next pass, which calls already went through.

use serde_json::Value;

use crate::features::chat::agent::AgentEvent;
use crate::features::chat::types::{CUT_SHORT_RESULT, ToolActivity, ToolActivityStatus};

#[derive(Debug, Clone, Default)]
pub struct AttemptRecord {
    pub text: String,
    pub activity: Vec<ToolActivity>,
}

impl AttemptRecord {
    /// Folds one streamed event into the record.
    pub fn record(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::Delta { text } => self.text.push_str(text),
            AgentEvent::ToolCall {
                id,
                name,
                server,
                args,
            } => self.activity.push(ToolActivity {
                id: id.clone(),
                name: name.clone(),
                server: server.clone(),
                args: args.clone(),
                status: ToolActivityStatus::Pending,
                result: None,
                duration_ms: None,
            }),
            AgentEvent::ToolResult {
                id,
                status,
                result,
                duration_ms,
            } => {
                if let Some(entry) = self.activity.iter_mut().find(|a| &a.id == id) {
                    entry.status = *status;
                    entry.result = result.clone();
                    entry.duration_ms = *duration_ms;
                }
            }
            _ => {}
        }
    }
}

/// A call whose turn ended before its result came back. It may still have
/// taken effect, so it is neither done nor failed.
pub fn has_no_result(call: &ToolActivity) -> bool {
    call.status == ToolActivityStatus::Pending || call.result.as_deref() == Some(CUT_SHORT_RESULT)
}

/// Longest a call's arguments or error are quoted back to a pass.
const QUOTED_CHARS: usize = 200;

/// Flattens text to one line, cut at `max` characters.
pub fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    // Counted in UTF-16 units.
    if flat.encode_utf16().count() <= max {
        return flat;
    }
    let mut out = String::new();
    let mut units = 0;
    for c in flat.chars() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// [`clip`] at the length a pass is quoted.
pub fn clip_quoted(text: &str) -> String {
    clip(text, QUOTED_CHARS)
}

/// Most calls listed back to a pass. The newest are kept, since those are the
/// ones the next pass is most likely to repeat; the rest are only counted.
const MAX_LISTED_CALLS: usize = 60;

/// One line per call, for a pass picking up after a failure: what was
/// called, with what, and how it ended. The arguments and errors can quote
/// text other people wrote, so callers fence the result.
pub fn describe_activity(activity: &[ToolActivity]) -> String {
    let left_out = activity.len().saturating_sub(MAX_LISTED_CALLS);
    let mut lines: Vec<String> = Vec::new();
    if left_out > 0 {
        lines.push(format!("- {left_out} earlier calls not listed"));
    }
    lines.extend(activity[left_out..].iter().map(|a| {
        let args = match &a.args {
            None => String::new(),
            Some(Value::String(s)) => clip_quoted(s),
            Some(v) => clip_quoted(&v.to_string()),
        };
        let server = a
            .server
            .as_deref()
            .map_or(String::new(), |s| format!("{s}/"));
        let call = format!("{server}{}({args})", a.name);
        if a.status == ToolActivityStatus::Ok {
            return format!("- done: {call}");
        }
        if has_no_result(a) {
            return format!("- unknown (no result came back; check before repeating): {call}");
        }
        let outcome = a
            .result
            .as_deref()
            .filter(|r| !r.is_empty())
            .map_or(String::new(), |r| format!(" → {}", clip_quoted(r)));
        // Queued for the user's approval, refused, or denied; the result says which.
        if a.status == ToolActivityStatus::Denied {
            format!("- not run: {call}{outcome}")
        } else {
            format!("- failed: {call}{outcome}")
        }
    }));
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn call(name: &str, status: ToolActivityStatus) -> ToolActivity {
        ToolActivity {
            id: "c".into(),
            name: name.into(),
            server: None,
            args: None,
            status,
            result: None,
            duration_ms: None,
        }
    }

    #[test]
    fn says_how_each_call_ended_with_its_server_and_arguments() {
        let text = describe_activity(&[
            ToolActivity {
                args: Some(json!({ "awakeOnly": true })),
                ..call("list_work_streams", ToolActivityStatus::Ok)
            },
            ToolActivity {
                server: Some("Slack".into()),
                result: Some("channel_not_found".into()),
                ..call("post_message", ToolActivityStatus::Error)
            },
            ToolActivity {
                result: Some("Not run: needs approval".into()),
                ..call("archive_workspace", ToolActivityStatus::Denied)
            },
        ]);
        assert_eq!(
            text,
            [
                r#"- done: list_work_streams({"awakeOnly":true})"#,
                "- failed: Slack/post_message() → channel_not_found",
                "- not run: archive_workspace() → Not run: needs approval",
            ]
            .join("\n")
        );
    }

    #[test]
    fn marks_a_call_with_no_result_as_unknown_not_failed_so_it_isnt_repeated_blindly() {
        let text = describe_activity(&[
            call("send_workspace_instruction", ToolActivityStatus::Pending),
            ToolActivity {
                result: Some(CUT_SHORT_RESULT.into()),
                ..call("start_work_on_issue", ToolActivityStatus::Error)
            },
        ]);
        assert!(!text.contains("failed"));
        assert!(text.contains(
            "- unknown (no result came back; check before repeating): send_workspace_instruction()"
        ));
        assert!(text.contains(
            "- unknown (no result came back; check before repeating): start_work_on_issue()"
        ));
    }

    #[test]
    fn clips_long_arguments_and_results_to_one_short_line() {
        let text = describe_activity(&[ToolActivity {
            args: Some(Value::String("a\n".repeat(300))),
            result: Some("b ".repeat(300)),
            ..call("list_work_streams", ToolActivityStatus::Error)
        }]);
        assert!(!text.contains("\na"));
        assert_eq!(text.split('…').count(), 3);
        assert!(text.chars().count() < 500);
    }

    #[test]
    fn lists_the_newest_60_calls_and_counts_the_rest() {
        let calls: Vec<_> = (0..65)
            .map(|i| ToolActivity {
                id: format!("c{i}"),
                ..call(&format!("tool_{i}"), ToolActivityStatus::Ok)
            })
            .collect();
        let text = describe_activity(&calls);
        let lines: Vec<_> = text.split('\n').collect();
        assert_eq!(lines.len(), 61);
        assert_eq!(lines[0], "- 5 earlier calls not listed");
        assert_eq!(lines[1], "- done: tool_5()");
        assert_eq!(lines[60], "- done: tool_64()");
    }

    #[test]
    fn folds_a_turns_calls_and_results_into_the_record() {
        let mut record = AttemptRecord::default();
        record.record(&AgentEvent::Delta { text: "hi".into() });
        record.record(&AgentEvent::ToolCall {
            id: "1".into(),
            name: "x".into(),
            server: None,
            args: None,
        });
        record.record(&AgentEvent::ToolResult {
            id: "1".into(),
            status: ToolActivityStatus::Ok,
            result: Some("done".into()),
            duration_ms: Some(3),
        });
        assert_eq!(record.text, "hi");
        assert_eq!(record.activity[0].status, ToolActivityStatus::Ok);
        assert_eq!(record.activity[0].result.as_deref(), Some("done"));
    }
}
