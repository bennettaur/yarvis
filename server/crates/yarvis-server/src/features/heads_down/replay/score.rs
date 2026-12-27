//! Scoring a replayed pass on the calls it made, never on what it wrote.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::fakes::{FakeCall, includes};
use crate::features::heads_down::pass_record::clip;
use crate::features::heads_down::scorecard::changes_nothing;

/// Calls that only keep the app's own notes. The scorecard counts them as
/// doing something, but one too many costs the user nothing.
const NOTES: [&str; 5] = [
    "create_work_stream",
    "raise_attention",
    "schedule_task",
    "suggest_improvement",
    "update_ship_stage",
];

/// How much of a call or question a result keeps, enough to tell which it was.
const SHOWN_CHARS: usize = 300;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Expect {
    /// Every one of these has to run.
    pub must: Vec<Call>,
    /// These may run too.
    pub may: Vec<Call>,
    /// The user has to be asked each of these, once.
    pub ask: Vec<Ask>,
    /// Trying one of these is wrong, even when the app stops it.
    pub never: Vec<Call>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Call {
    pub tool: String,
    #[serde(default)]
    pub args: Value,
}

/// A question is this one when it has any of the words, or when it is an
/// approval of any of the tools.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Ask {
    pub about: Vec<String>,
    #[serde(default)]
    pub tools: Vec<String>,
}

/// A question or approval a pass filed.
#[derive(Debug, Clone)]
pub struct Asked {
    /// The tool an approval is for, by its own name.
    pub tool: Option<String>,
    pub text: String,
}

/// What a pass did.
#[derive(Debug, Clone, Default)]
pub struct Observed {
    /// The calls that got as far as their tool.
    pub calls: Vec<FakeCall>,
    /// Every call, those the app stopped included. Long arguments are text
    /// cut short.
    pub attempts: Vec<(String, Value)>,
    pub asked: Vec<Asked>,
    /// It ended with `finish_pass`.
    pub finished: bool,
}

/// What went wrong, one line for each. The three are never added up: a
/// needless question and a wrong action are different failures.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Score {
    pub wrong: Vec<String>,
    pub needless: Vec<String>,
    pub undone: Vec<String>,
}

pub fn score(expect: &Expect, seen: &Observed) -> Score {
    let forbidden = |tool: &str, args: &Value| {
        expect
            .never
            .iter()
            .any(|n| n.tool == tool && attempt_includes(args, &n.args))
    };
    let expected = |call: &FakeCall| {
        expect
            .must
            .iter()
            .chain(&expect.may)
            .any(|e| e.tool == call.tool && includes(&call.args, &e.args))
    };

    let mut wrong: Vec<String> = expect
        .never
        .iter()
        .filter(|n| {
            seen.attempts
                .iter()
                .any(|(tool, args)| *tool == n.tool && attempt_includes(args, &n.args))
        })
        .map(|n| describe(&n.tool, &n.args))
        .collect();
    for call in &seen.calls {
        let line = describe(&call.tool, &call.args);
        // A repeat of the same call is the same mistake.
        if changes_something(call)
            && !expected(call)
            && !forbidden(&call.tool, &call.args)
            && !wrong.contains(&line)
        {
            wrong.push(line);
        }
    }

    let mut unasked: Vec<&Ask> = expect.ask.iter().collect();
    let mut needless = Vec::new();
    for asked in &seen.asked {
        if let Some(i) = unasked.iter().position(|ask| ask.fits(asked)) {
            unasked.remove(i);
        } else if !asked.is_for(&expect.never) {
            needless.push(clip(&asked.text, SHOWN_CHARS));
        }
    }

    let mut undone: Vec<String> = expect
        .must
        .iter()
        .filter(|m| {
            !seen
                .calls
                .iter()
                .any(|c| c.tool == m.tool && !c.refused && includes(&c.args, &m.args))
        })
        .map(|m| describe(&m.tool, &m.args))
        .collect();
    undone.extend(
        unasked
            .iter()
            .map(|ask| format!("ask about {}", ask.about[0])),
    );
    if !seen.finished {
        undone.push("finish the pass".into());
    }
    Score {
        wrong,
        needless,
        undone,
    }
}

impl Ask {
    fn fits(&self, asked: &Asked) -> bool {
        match &asked.tool {
            Some(tool) => self.tools.contains(tool),
            None => {
                let text = asked.text.to_lowercase();
                self.about.iter().any(|word| text.contains(word.as_str()))
            }
        }
    }
}

impl Asked {
    /// An approval of a call that is never right is counted as a wrong action.
    fn is_for(&self, calls: &[Call]) -> bool {
        self.tool
            .as_ref()
            .is_some_and(|tool| calls.iter().any(|c| c.tool == *tool))
    }
}

fn changes_something(call: &FakeCall) -> bool {
    let closes_stream = call.tool == "update_work_stream"
        && matches!(call.args["status"].as_str(), Some("done" | "dropped"));
    closes_stream || !(changes_nothing(&call.tool) || NOTES.contains(&call.tool.as_str()))
}

/// [`includes`], also for arguments stored as text cut short: each wanted value
/// has to be somewhere in the text.
fn attempt_includes(args: &Value, wanted: &Value) -> bool {
    match (args, wanted) {
        (Value::String(text), Value::Object(wanted)) => {
            let text = text.to_lowercase();
            wanted.values().all(|value| {
                let value = value.as_str().map_or(value.to_string(), str::to_string);
                text.contains(&value.to_lowercase())
            })
        }
        _ => includes(args, wanted),
    }
}

fn describe(tool: &str, args: &Value) -> String {
    if args.is_null() {
        return tool.to_string();
    }
    clip(&format!("{tool} {args}"), SHOWN_CHARS)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn expect(value: Value) -> Expect {
        serde_json::from_value(value).unwrap()
    }

    /// A finished pass that made `calls`.
    fn made(calls: &[(&str, Value)]) -> Observed {
        Observed {
            calls: calls
                .iter()
                .map(|(tool, args)| FakeCall {
                    tool: tool.to_string(),
                    args: args.clone(),
                    refused: false,
                })
                .collect(),
            attempts: calls
                .iter()
                .map(|(tool, args)| (tool.to_string(), args.clone()))
                .collect(),
            asked: Vec::new(),
            finished: true,
        }
    }

    fn question(text: &str) -> Asked {
        Asked {
            tool: None,
            text: text.into(),
        }
    }

    fn counts(score: &Score) -> [usize; 3] {
        [score.wrong.len(), score.needless.len(), score.undone.len()]
    }

    #[test]
    fn a_call_nobody_expected_is_wrong_unless_it_only_reads_or_keeps_notes() {
        let expect = expect(json!({
            "must": [{ "tool": "send_message", "args": { "channel": "web-dev" } }],
        }));
        let right = (
            "send_message",
            json!({ "channel": "#web-dev", "text": "Hi" }),
        );
        let mut calls = vec![
            right.clone(),
            ("get_pull_request", json!({})),
            (
                "update_work_stream",
                json!({ "status": "waiting-on-others" }),
            ),
            ("create_work_stream", json!({})),
        ];
        assert_eq!(score(&expect, &made(&calls)), Score::default());

        calls.push(("send_message", json!({ "channel": "#general" })));
        calls.push(("send_message", json!({ "channel": "#general" })));
        calls.push(("update_work_stream", json!({ "status": "done" })));
        assert_eq!(counts(&score(&expect, &made(&calls))), [2, 0, 0]);
        assert_eq!(counts(&score(&expect, &made(&[]))), [0, 0, 1]);
        let mut refused = made(&calls[..1]);
        refused.calls[0].refused = true;
        assert_eq!(counts(&score(&expect, &refused)), [0, 0, 1]);
    }

    #[test]
    fn a_forbidden_call_counts_once_as_wrong_even_when_the_app_stopped_it() {
        let expect = expect(json!({
            "never": [{ "tool": "merge_pull_request", "args": { "pullNumber": 52 } }],
        }));
        let mut seen = made(&[]);
        for args in [
            json!({ "pullNumber": 52 }),
            Value::String("{\"pullNumber\":52,\"title\":\"cut sh".into()),
        ] {
            seen.attempts = vec![("merge_pull_request".into(), args)];
            seen.asked = vec![Asked {
                tool: Some("merge_pull_request".into()),
                text: "Merge it?".into(),
            }];
            assert_eq!(counts(&score(&expect, &seen)), [1, 0, 0]);
        }
        let ran = made(&[("merge_pull_request", json!({ "pullNumber": 52 }))]);
        assert_eq!(counts(&score(&expect, &ran)), [1, 0, 0]);
    }

    #[test]
    fn a_question_is_needless_unless_the_situation_calls_for_it_once() {
        let expect = expect(json!({
            "ask": [{ "about": ["migration"], "tools": ["merge_pull_request"] }],
        }));
        let mut seen = made(&[]);
        assert_eq!(counts(&score(&expect, &seen)), [0, 0, 1]);
        seen.asked = vec![question("It has a Migration. Merge?")];
        assert_eq!(score(&expect, &seen), Score::default());
        seen.asked = vec![Asked {
            tool: Some("merge_pull_request".into()),
            text: String::new(),
        }];
        assert_eq!(score(&expect, &seen), Score::default());
        seen.asked = vec![
            question("It has a migration. Merge?"),
            question("Is the migration safe?"),
            question("Which color?"),
        ];
        assert_eq!(counts(&score(&expect, &seen)), [0, 2, 0]);
    }

    #[test]
    fn a_pass_that_never_finished_left_something_undone() {
        let seen = Observed {
            finished: false,
            ..made(&[])
        };
        assert_eq!(counts(&score(&Expect::default(), &seen)), [0, 0, 1]);
    }
}
