//! What `ask_user` and `wait_for_answer` look like to the agent calling them.
//! Shared by the MCP tools a coding session reaches (`mcp_server`) and the
//! in-app agent's built-ins ([`super::tools`]), so the two stay the same tool.

use std::collections::HashSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::service::{AgentQuestion, QuestionStatus};

/// How long one call waits for a reply when it can't send anything
/// meanwhile. A chat turn, and an MCP call from a client that sent no
/// progress token, hold an HTTP connection open while waiting, and a proxy
/// or client may drop one that sends nothing for longer. A wait that runs
/// out returns `pending`, and the agent calls `wait_for_answer` to keep
/// waiting.
pub const ANSWER_WAIT: Duration = Duration::from_secs(240);

/// Also the answer for another session's question, so its existence isn't
/// confirmed.
pub const NO_SUCH_QUESTION: &str = "No question with that id.";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A single question in an `ask_user` call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuestionItem {
    pub question: String,
    /// A short tag shown above the question, like "Auth method".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// Absent means the question is answered in free text only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<QuestionOption>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub multi_select: Option<bool>,
}

/// The user's reply to one question, in the same order as the questions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    /// Labels of the options picked; empty when the user only typed.
    pub selected: Vec<String>,
    /// Free text the user added, as its own answer or alongside a choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// What the agent says it is working on, shown beside the questions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionContext {
    pub task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// `ask_user`'s arguments.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AskInput {
    pub task: String,
    #[serde(default)]
    pub reason: Option<String>,
    pub questions: Vec<QuestionItem>,
}

impl AskInput {
    /// The bounds `ask_user`'s schema states, which a model's arguments are
    /// held to before anything is stored.
    pub fn validate(&self) -> Result<(), String> {
        within("task", &self.task, 1, 500)?;
        if let Some(reason) = &self.reason {
            within("reason", reason, 0, 1000)?;
        }
        if self.questions.is_empty() || self.questions.len() > 4 {
            return Err("questions must hold 1 to 4 questions".into());
        }
        for (i, q) in self.questions.iter().enumerate() {
            let n = i + 1;
            within(&format!("question {n}"), &q.question, 1, 1000)?;
            if let Some(header) = &q.header {
                within(&format!("question {n}'s header"), header, 0, 40)?;
            }
            if let Some(options) = &q.options {
                if options.len() < 2 || options.len() > 6 {
                    return Err(format!("question {n} must offer 2 to 6 options"));
                }
                for option in options {
                    within(
                        &format!("question {n}'s option label"),
                        &option.label,
                        1,
                        80,
                    )?;
                    if let Some(description) = &option.description {
                        within(
                            &format!("question {n}'s option description"),
                            description,
                            0,
                            300,
                        )?;
                    }
                }
                // Answers name the options they pick by label.
                let labels: HashSet<&str> = options.iter().map(|o| o.label.as_str()).collect();
                if labels.len() != options.len() {
                    return Err("option labels must be unique".into());
                }
            }
        }
        Ok(())
    }

    pub fn context(&self) -> QuestionContext {
        QuestionContext {
            task: self.task.clone(),
            reason: self.reason.clone().filter(|r| !r.is_empty()),
        }
    }
}

/// `wait_for_answer`'s arguments.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitInput {
    pub question_id: String,
}

fn within(field: &str, value: &str, min: usize, max: usize) -> Result<(), String> {
    let len = value.chars().count();
    if len < min || len > max {
        return Err(if min == 0 {
            format!("{field} must be at most {max} characters")
        } else {
            format!("{field} must be {min} to {max} characters")
        });
    }
    Ok(())
}

const SHORT_ASK_GUIDANCE: &str = "Blocks for up to four minutes; if the user hasn't answered by then it returns status 'pending' and a questionId to pass to wait_for_answer.";
const SHORT_WAIT_GUIDANCE: &str =
    "Blocks for up to four minutes, then returns the answers, a decline, or 'pending' again.";

/// `wait_for_answer`'s description. `wait_guidance` says how long one call
/// blocks; `None` is the four-minute wait.
pub fn wait_description(wait_guidance: Option<&str>) -> String {
    format!(
        "Keep waiting for the user's answer to an earlier ask_user call that returned status 'pending'. {}",
        wait_guidance.unwrap_or(SHORT_WAIT_GUIDANCE)
    )
}

/// `ask_user`'s description. Each caller says where the user sees the
/// question and when to ask, and how long one call blocks.
pub fn ask_description(caller_guidance: &str, wait_guidance: Option<&str>) -> String {
    format!(
        "Ask the user one or more questions and wait for their answers. {caller_guidance} Never ask for passwords, tokens, keys or other secrets. {}",
        wait_guidance.unwrap_or(SHORT_ASK_GUIDANCE)
    )
}

/// `ask_user`'s input schema, as zod-to-json-schema emitted it.
pub fn ask_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "task": {
                "type": "string",
                "minLength": 1,
                "maxLength": 500,
                "description": "What you are working on, in one sentence, so the user can answer without opening this conversation"
            },
            "reason": {
                "description": "Why you need the user's input now, and what you'll do with the answer",
                "type": "string",
                "maxLength": 1000
            },
            "questions": {
                "minItems": 1,
                "maxItems": 4,
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "question": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": 1000,
                            "description": "The full question, ending with a question mark"
                        },
                        "header": {
                            "description": "A short tag shown above the question, like \"Auth method\"",
                            "type": "string",
                            "maxLength": 40
                        },
                        "options": {
                            "description": "Choices to pick from. Leave out for a free-text question; the user can always add text.",
                            "minItems": 2,
                            "maxItems": 6,
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "label": {
                                        "type": "string",
                                        "minLength": 1,
                                        "maxLength": 80,
                                        "description": "The choice as the user will see it, a few words"
                                    },
                                    "description": {
                                        "description": "What picking this means, or its trade-off",
                                        "type": "string",
                                        "maxLength": 300
                                    }
                                },
                                "required": ["label"],
                                "additionalProperties": false
                            }
                        },
                        "multiSelect": {
                            "description": "Let the user pick more than one option",
                            "type": "boolean"
                        }
                    },
                    "required": ["question"],
                    "additionalProperties": false
                },
                "description": "The questions, asked together"
            }
        },
        "required": ["task", "questions"],
        "additionalProperties": false
    })
}

/// `wait_for_answer`'s input schema.
pub fn wait_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "questionId": {
                "type": "string",
                "pattern": "^[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$",
                "description": "The questionId ask_user returned"
            }
        },
        "required": ["questionId"],
        "additionalProperties": false
    })
}

pub const PENDING_MESSAGE: &str = "The user hasn't answered yet. Call wait_for_answer with this questionId to keep waiting, or carry on with work that doesn't depend on the answer and check back later.";

/// What an MCP `ask_user` called with `wait: false` returns. The last
/// sentence is the point of the mode: an open question goes back to the user
/// through the inbox, not buried in a pull request's description.
pub const NOT_WAITING_MESSAGE: &str = "Asked without waiting: the question is in the user's Yarvis inbox. Carry on with work that doesn't depend on it, and call list_questions later to pick up the answer. Before you finish or open a pull request, check list_questions again and act on any answers; list any question still unanswered as open rather than deciding it yourself.";

/// [`NOT_WAITING_MESSAGE`] for a client Yarvis didn't launch, which can't
/// call `list_questions` and picks the answer up by its questionId instead.
pub const NOT_WAITING_UNVERIFIED_MESSAGE: &str = "Asked without waiting: the question is in the user's Yarvis inbox. Carry on with work that doesn't depend on it, and call wait_for_answer with this questionId when you need the answer; it returns the answer once there is one, or 'pending' again. Before you finish or open a pull request, check with wait_for_answer again and act on the answer; if it is still unanswered, list it as open rather than deciding it yourself.";

/// What the agent gets back: the answers, a decline, or a pointer to keep
/// waiting. The answers are not fenced as untrusted text: only the user can
/// write them (the answer route needs a device token), and they are the
/// user's own direction to the agent.
pub fn reply_payload(row: &AgentQuestion, pending_message: &str) -> Value {
    match row.status {
        QuestionStatus::Answered => {
            json!({ "status": "answered", "answers": answers_payload(row) })
        }
        QuestionStatus::Declined => json!({
            "status": "declined",
            "message": "The user chose not to answer. Proceed on your own judgement, or stop and explain what you need.",
        }),
        QuestionStatus::Pending => json!({
            "status": "pending",
            "questionId": row.id,
            "message": pending_message,
        }),
    }
}

/// Each question beside the user's answer to it.
fn answers_payload(row: &AgentQuestion) -> Vec<Value> {
    let answers = row.answers.as_ref().map(|a| &a.0);
    row.questions
        .0
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let answer = answers.and_then(|a| a.get(i));
            let mut out = json!({
                "question": q.question,
                "selected": answer.map(|a| a.selected.clone()).unwrap_or_default(),
            });
            if let Some(text) = answer
                .and_then(|a| a.text.as_deref())
                .filter(|t| !t.is_empty())
            {
                out["text"] = json!(text);
            }
            out
        })
        .collect()
}

/// One entry of `list_questions`: what was asked and where it stands. An
/// answered question pairs each question with its answer; a pending or
/// declined one lists the questions asked. Unfenced for the same reason as
/// [`reply_payload`].
pub fn question_summary(row: &AgentQuestion) -> Value {
    let mut out = json!({
        "questionId": row.id,
        "task": row.context.task,
        "status": row.status,
        "askedAt": row.created_at,
    });
    if row.status == QuestionStatus::Answered {
        out["answers"] = json!(answers_payload(row));
    } else {
        let asked: Vec<&str> = row
            .questions
            .0
            .iter()
            .map(|q| q.question.as_str())
            .collect();
        out["questions"] = json!(asked);
    }
    if let Some(answered_at) = row.answered_at {
        out["answeredAt"] = json!(answered_at);
    }
    out
}

/// Whether `session_key` may wait on `row`'s answers: its own question, or a
/// sessionless one, since a client Yarvis didn't launch has no session to
/// match.
pub fn may_wait_on(row: &AgentQuestion, session_key: Option<&str>) -> bool {
    match row.session_key.as_deref() {
        None | Some("") => true,
        Some(own) => Some(own) == session_key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(questions: Value) -> AskInput {
        serde_json::from_value(json!({ "task": "t", "questions": questions })).unwrap()
    }

    #[test]
    fn refuses_duplicate_option_labels() {
        let input = ask(
            json!([{ "question": "Which?", "options": [{ "label": "Same" }, { "label": "Same" }] }]),
        );
        assert_eq!(
            input.validate().unwrap_err(),
            "option labels must be unique"
        );
    }

    #[test]
    fn holds_a_question_set_to_its_bounds() {
        assert!(ask(json!([{ "question": "Ok?" }])).validate().is_ok());
        assert!(ask(json!([])).validate().is_err());
        assert!(ask(json!([{ "question": "" }])).validate().is_err());
        assert!(
            ask(json!([{ "question": "Q?", "options": [{ "label": "only" }] }]))
                .validate()
                .is_err()
        );
        let five: Vec<Value> = (0..5)
            .map(|i| json!({ "question": format!("{i}?") }))
            .collect();
        assert!(ask(Value::Array(five)).validate().is_err());
    }

    #[test]
    fn refuses_a_field_the_schema_doesnt_name() {
        assert!(
            serde_json::from_value::<AskInput>(json!({ "task": "t", "questions": [], "x": 1 }))
                .is_err()
        );
    }
}
