//! The `callReason` argument every approved tool call carries: the model's
//! own account of why it is making the call. It is shown on the approval bar
//! and weighed by the reviewer, and never counts as the user asking.
//!
//! The field is added to the tool's input schema and taken off again before
//! the tool runs, so the tool itself never sees it.

use serde_json::{Value, json};
use yarvis_llm::types::ToolSpec;

/// Named so it won't collide with a tool's own arguments; a tool that has one
/// keeps its schema.
pub const CALL_REASON_FIELD: &str = "callReason";

/// Long enough for a sentence, short enough to read at a glance in the prompt.
pub const MAX_CALL_REASON_CHARS: usize = 300;

fn call_reason_property() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": MAX_CALL_REASON_CHARS,
        "description": "Why you are making this call, in one short sentence, tied to what the user asked. It needs their approval, and they see this before deciding.",
    })
}

/// Whether the schema can take a `callReason`: a plain object schema without
/// one of its own. A union or reference at the root is left as it was.
pub fn takes_reason(schema: &Value) -> bool {
    schema.get("type").and_then(Value::as_str) == Some("object")
        && !schema
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|props| props.contains_key(CALL_REASON_FIELD))
}

/// The spec with a required `callReason` string property added, or unchanged
/// when [`takes_reason`] says it can't take one.
pub fn with_call_reason(spec: &ToolSpec) -> ToolSpec {
    let mut spec = spec.clone();
    if !takes_reason(&spec.input_schema) {
        return spec;
    }
    let Some(schema) = spec.input_schema.as_object_mut() else {
        return spec;
    };
    let properties = schema
        .entry("properties")
        .or_insert_with(|| Value::Object(Default::default()));
    if let Some(properties) = properties.as_object_mut() {
        properties.insert(CALL_REASON_FIELD.to_string(), call_reason_property());
    }
    let required = schema
        .entry("required")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(required) = required.as_array_mut() {
        required.push(Value::String(CALL_REASON_FIELD.to_string()));
    }
    spec
}

/// Takes `callReason` out of the arguments. A reason over the cap is cut.
/// Anything but an object comes back as it was, with no reason.
pub fn split_call_reason(args: Value) -> (Option<String>, Value) {
    let Value::Object(mut map) = args else {
        return (None, args);
    };
    let reason = match map.remove(CALL_REASON_FIELD) {
        Some(Value::String(reason)) => Some(cut(reason)),
        _ => None,
    };
    (reason, Value::Object(map))
}

fn cut(reason: String) -> String {
    match reason.char_indices().nth(MAX_CALL_REASON_CHARS) {
        Some((end, _)) => reason[..end].to_string(),
        None => reason,
    }
}

/// Text with something to read once spaces and invisible characters are gone.
fn has_text(text: &str) -> bool {
    text.chars().any(|c| {
        !c.is_whitespace() && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}')
    })
}

/// Why a call's reason is refused, as the model reads it. A refused call
/// fails as invalid input, and the model tries again with one.
pub fn check_reason(args: &Value) -> Result<(), String> {
    let reason = args.get(CALL_REASON_FIELD).and_then(Value::as_str);
    match reason {
        Some(reason) if has_text(reason) && reason.chars().count() <= MAX_CALL_REASON_CHARS => {
            Ok(())
        }
        _ => Err(format!(
            "{CALL_REASON_FIELD} is required: one sentence, at most {MAX_CALL_REASON_CHARS} characters, on why you are making this call"
        )),
    }
}

/// The schema's required properties the arguments leave out. The tool parses
/// its own input when it runs, after approval, so this catches the common
/// mistake before the user is asked about a call that would fail anyway.
pub fn missing_required(schema: &Value, args: &Value) -> Vec<String> {
    let Some(required) = schema.get("required").and_then(Value::as_array) else {
        return Vec::new();
    };
    required
        .iter()
        .filter_map(Value::as_str)
        .filter(|name| *name != CALL_REASON_FIELD && args.get(*name).is_none())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive() -> ToolSpec {
        ToolSpec {
            name: "archive".into(),
            description: Some("Archive a workspace".into()),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "workspaceId": { "type": "string" },
                    "keepBranches": { "type": "boolean", "default": true },
                },
                "required": ["workspaceId"],
                "additionalProperties": false,
            }),
        }
    }

    #[test]
    fn asks_the_model_for_a_reason_alongside_the_tools_own_arguments() {
        let schema = with_call_reason(&archive()).input_schema;
        let required: Vec<&str> = schema["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(required.contains(&CALL_REASON_FIELD));
        assert!(required.contains(&"workspaceId"));
        assert!(schema["properties"].get(CALL_REASON_FIELD).is_some());
    }

    #[test]
    fn refuses_a_call_with_no_reason_or_a_reason_too_long_to_read_at_a_glance() {
        assert!(check_reason(&json!({ "workspaceId": "w1" })).is_err());
        assert!(
            check_reason(&json!({ "workspaceId": "w1", "callReason": "x".repeat(301) })).is_err()
        );
        assert!(
            check_reason(&json!({ "workspaceId": "w1", "callReason": "The user asked" })).is_ok()
        );
    }

    #[test]
    fn still_refuses_arguments_the_tool_itself_would_refuse() {
        let schema = with_call_reason(&archive()).input_schema;
        assert_eq!(
            missing_required(&schema, &json!({ "callReason": "because" })),
            vec!["workspaceId".to_string()]
        );
    }

    #[test]
    fn extends_an_mcp_tools_json_schema_the_same_way() {
        let spec = ToolSpec {
            name: "post".into(),
            description: Some("Post a message".into()),
            input_schema: json!({
                "type": "object",
                "properties": { "channel": { "type": "string" } },
                "required": ["channel"],
            }),
        };
        let schema = with_call_reason(&spec).input_schema;
        assert_eq!(schema["required"], json!(["channel", CALL_REASON_FIELD]));
    }

    #[test]
    fn keeps_its_own_call_reason_argument_and_isnt_asked_for_one() {
        let spec = ToolSpec {
            name: "log".into(),
            description: Some("Log why".into()),
            input_schema: json!({
                "type": "object",
                "properties": { "callReason": { "type": "string" } },
                "required": ["callReason"],
            }),
        };
        assert!(!takes_reason(&spec.input_schema));
        assert_eq!(
            with_call_reason(&spec).input_schema["required"],
            json!(["callReason"])
        );
    }

    #[test]
    fn is_left_as_it_was_when_its_schema_isnt_a_plain_object() {
        let spec = ToolSpec {
            name: "either".into(),
            description: None,
            input_schema: json!({ "anyOf": [{ "type": "object" }, { "type": "string" }] }),
        };
        assert!(!takes_reason(&spec.input_schema));
        assert_eq!(with_call_reason(&spec).input_schema, spec.input_schema);
    }

    #[test]
    fn must_have_something_to_read_not_just_invisible_characters() {
        assert!(check_reason(&json!({ "callReason": "\u{200b}\u{200b} " })).is_err());
    }

    #[test]
    fn takes_the_reason_off_the_arguments_the_tool_will_run_with() {
        assert_eq!(
            split_call_reason(json!({ "channel": "#x", "callReason": "asked to" })),
            (Some("asked to".to_string()), json!({ "channel": "#x" }))
        );
        assert_eq!(
            split_call_reason(json!({ "channel": "#x" })),
            (None, json!({ "channel": "#x" }))
        );
    }
}
