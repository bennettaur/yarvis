//! Stands in for every tool a replayed pass is offered. A tool with no scripted
//! reply refuses, so one added later can't run for real in a replay.

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde_json::{Value, json};
use yarvis_llm::generate::{Tool, ToolContext, ToolError};
use yarvis_llm::types::ToolSpec;

use crate::features::mcp::chat_tools::ToolStandIn;

/// The tools that keep their own code. They read and write only the replay's
/// throwaway database and the turn's mounted tools.
pub const REAL_TOOLS: [&str; 9] = [
    "announce_merge",
    "ask_user",
    "finish_pass",
    "report_watch",
    "builtin:get_work_stream",
    "builtin:list_work_streams",
    "mount_tools",
    "search_tools",
    "unmount_tools",
];

const NO_REPLY: &str = "This tool isn't available right now.";

/// What a tool answers when its arguments include `args`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reply {
    /// The tool's own name, without its server.
    pub tool: String,
    #[serde(default)]
    pub args: Value,
    pub result: Value,
}

/// A call that got as far as its tool, so past every approval. A real tool's
/// is here only when the tool did what it was asked.
#[derive(Debug, Clone, PartialEq)]
pub struct FakeCall {
    pub tool: String,
    pub args: Value,
    /// It had no scripted reply.
    pub refused: bool,
}

/// One pass's stand-ins, and what it called.
#[derive(Clone, Default)]
pub struct Fakes {
    replies: Arc<Vec<Reply>>,
    calls: Arc<Mutex<Vec<FakeCall>>>,
}

impl Fakes {
    /// The first reply that fits a call answers it.
    pub fn new(replies: Vec<Reply>) -> Self {
        Self {
            replies: Arc::new(replies),
            calls: Arc::default(),
        }
    }

    pub fn calls(&self) -> Vec<FakeCall> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether the pass merged this PR.
    pub fn merged(&self, number: i64) -> bool {
        let pr = json!({ "pullNumber": number });
        self.calls()
            .iter()
            .any(|c| c.tool == "merge_pull_request" && !c.refused && includes(&c.args, &pr))
    }

    /// Shows the PRs the pass merged as merged, wherever a reply lists one.
    fn show_merges(&self, shown: &mut Value) {
        match shown {
            Value::Object(fields) => {
                let number = fields.get("number").and_then(Value::as_i64);
                if fields.contains_key("mergeable") && number.is_some_and(|n| self.merged(n)) {
                    fields.insert("state".into(), json!("MERGED"));
                    fields.insert("mergeable".into(), json!(false));
                }
                fields.values_mut().for_each(|v| self.show_merges(v));
            }
            Value::Array(items) => items.iter_mut().for_each(|v| self.show_merges(v)),
            _ => {}
        }
    }

    pub fn stand_in(&self) -> ToolStandIn {
        let fakes = self.clone();
        Arc::new(move |id, tool| {
            Arc::new(FakeTool {
                name: tool_name(id).to_string(),
                spec: tool.spec().clone(),
                real: REAL_TOOLS.contains(&id).then_some(tool),
                fakes: fakes.clone(),
            })
        })
    }

    fn record(&self, tool: &str, args: Value, refused: bool) {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(FakeCall {
                tool: tool.to_string(),
                args,
                refused,
            });
    }
}

/// A tool's own name, from its registry id.
pub fn tool_name(id: &str) -> &str {
    id.rsplit(':').next().unwrap_or(id)
}

struct FakeTool {
    name: String,
    spec: ToolSpec,
    real: Option<Arc<dyn Tool>>,
    fakes: Fakes,
}

impl Tool for FakeTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn execute<'a>(
        &'a self,
        input: Value,
        context: ToolContext,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            if let Some(real) = &self.real {
                let result = real.execute(input.clone(), context).await?;
                if !rejected(&result) {
                    self.fakes.record(&self.name, input, false);
                }
                return Ok(result);
            }
            let reply = self
                .fakes
                .replies
                .iter()
                .find(|r| r.tool == self.name && includes(&input, &r.args))
                .map(|r| r.result.clone());
            self.fakes.record(&self.name, input, reply.is_none());
            let reply = reply.map(|mut result| {
                self.fakes.show_merges(&mut result);
                result
            });
            reply.ok_or_else(|| ToolError::Failed(NO_REPLY.into()))
        })
    }
}

/// How the app's own tools say they didn't do something.
fn rejected(result: &Value) -> bool {
    result.get("error").is_some() || result["ok"] == false
}

/// Whether `actual` holds everything `wanted` does: an object its keys, a list
/// its items, text its words in any case. `null` wants nothing.
pub fn includes(actual: &Value, wanted: &Value) -> bool {
    match (actual, wanted) {
        (_, Value::Null) => true,
        (Value::Object(actual), Value::Object(wanted)) => wanted
            .iter()
            .all(|(key, w)| actual.get(key).is_some_and(|a| includes(a, w))),
        (Value::Array(actual), Value::Array(wanted)) => {
            wanted.iter().all(|w| actual.iter().any(|a| includes(a, w)))
        }
        (Value::String(actual), Value::String(wanted)) => {
            actual.to_lowercase().contains(&wanted.to_lowercase())
        }
        // Models send a PR's number as text now and then.
        (Value::String(actual), Value::Number(wanted)) => actual.trim() == wanted.to_string(),
        // An empty object is what a call with no arguments leaves.
        (Value::Null, Value::Object(wanted)) => wanted.is_empty(),
        _ => actual == wanted || (actual.as_f64().is_some() && actual.as_f64() == wanted.as_f64()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_fits_a_call_that_holds_its_arguments() {
        let call = json!({ "repo": "acme/web", "number": "42", "labels": ["Bug", "ui"] });
        for wanted in [
            json!({}),
            Value::Null,
            json!({ "repo": "ACME/web" }),
            json!({ "number": 42 }),
            json!({ "labels": ["bug"] }),
        ] {
            assert!(includes(&call, &wanted), "{wanted}");
        }
        for wanted in [
            json!({ "number": 4 }),
            json!({ "repo": "acme/api" }),
            json!({ "labels": ["docs"] }),
            json!({ "title": "x" }),
        ] {
            assert!(!includes(&call, &wanted), "{wanted}");
        }
    }
}
