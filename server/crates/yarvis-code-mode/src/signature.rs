//! A tool's JSON Schema as a Python signature. The model reads it and Monty's
//! type checker checks the program against it, so the two can't disagree.

use serde_json::Value;

use crate::Function;

const KEYWORDS: [&str; 35] = [
    "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue",
    "def", "del", "elif", "else", "except", "finally", "for", "from", "global", "if", "import",
    "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return", "try", "while",
    "with", "yield",
];

/// What the signatures need in scope.
pub(crate) const STUB_IMPORTS: &str = "from typing import Any, Literal\n";

fn is_python_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !KEYWORDS.contains(&name)
}

/// `async def name(*, a: str, b: int = ...) -> Any: ...`. Tools declare no
/// output schema, so the result is `Any`.
pub fn signature(function: &Function) -> String {
    let properties = function.schema.get("properties").and_then(Value::as_object);
    let required: Vec<&str> = function
        .schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut params = Vec::new();
    let mut unspellable = false;
    for (name, schema) in properties.into_iter().flatten() {
        if !is_python_name(name) {
            unspellable = true;
            continue;
        }
        let default = if required.contains(&name.as_str()) {
            ""
        } else {
            " = ..."
        };
        params.push(format!("{name}: {}{default}", python_type(schema)));
    }
    if !params.is_empty() {
        params.insert(0, "*".into());
    }
    if unspellable {
        params.push("**kwargs: Any".into());
    }
    format!(
        "async def {}({}) -> Any: ...",
        function.name,
        params.join(", ")
    )
}

fn python_type(schema: &Value) -> String {
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        // A JSON string or number is a Python literal too.
        let literals: Option<Vec<String>> = options
            .iter()
            .map(|option| match option {
                Value::String(_) | Value::Number(_) => Some(option.to_string()),
                Value::Null => Some("None".into()),
                _ => None,
            })
            .collect();
        return literals.map_or("Any".into(), |l| format!("Literal[{}]", l.join(", ")));
    }
    if let Some(options) = schema.get("anyOf").and_then(Value::as_array) {
        return union(options.iter().map(python_type));
    }
    match schema.get("type") {
        Some(Value::String(kind)) => named_type(kind, schema),
        Some(Value::Array(kinds)) => union(
            kinds
                .iter()
                .filter_map(Value::as_str)
                .map(|kind| named_type(kind, schema)),
        ),
        _ => "Any".into(),
    }
}

fn union(types: impl Iterator<Item = String>) -> String {
    let types: Vec<String> = types.collect();
    if types.is_empty() || types.iter().any(|t| t == "Any") {
        return "Any".into();
    }
    types.join(" | ")
}

fn named_type(kind: &str, schema: &Value) -> String {
    match kind {
        "string" => "str".into(),
        "integer" => "int".into(),
        "number" => "float".into(),
        "boolean" => "bool".into(),
        "null" => "None".into(),
        "object" => "dict[str, Any]".into(),
        "array" => format!(
            "list[{}]",
            schema.get("items").map_or("Any".into(), python_type)
        ),
        _ => "Any".into(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn of(schema: Value) -> String {
        signature(&Function {
            name: "f".into(),
            schema,
        })
    }

    #[test]
    fn writes_required_and_optional_arguments() {
        let schema = json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "limit": { "type": "integer" },
                "tags": { "type": "array", "items": { "type": "string" } },
                "status": { "type": "string", "enum": ["open", "done"] },
                "due": { "anyOf": [{ "type": "string" }, { "type": "null" }] },
                "extra": { "type": "object" },
            },
            "required": ["id"],
        });
        let text = of(schema);
        for part in [
            "async def f(*, ",
            "id: str,",
            "limit: int = ...",
            "tags: list[str] = ...",
            r#"status: Literal["open", "done"] = ..."#,
            "due: str | None = ...",
            "extra: dict[str, Any] = ...",
            ") -> Any: ...",
        ] {
            assert!(text.contains(part), "{part} in {text}");
        }
    }

    #[test]
    fn takes_an_argument_python_cant_spell_through_kwargs() {
        let schema = json!({ "properties": {
            "from": { "type": "string" }, "page-id": { "type": "integer" },
        } });
        assert_eq!(of(schema), "async def f(**kwargs: Any) -> Any: ...");
        assert_eq!(of(json!({ "type": "object" })), "async def f() -> Any: ...");
    }

    #[test]
    fn falls_back_to_any_for_a_shape_it_doesnt_know() {
        let schema = json!({ "properties": { "x": { "anyOf": [{ "type": "string" }, {}] } } });
        assert_eq!(of(schema), "async def f(*, x: Any = ...) -> Any: ...");
    }
}
