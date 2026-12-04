//! Tool input schemas from Rust types, shaped like the ones the sidecar's
//! zod schemas produced, so a ported tool offers the model the same schema.
//!
//! Generated with schemars (draft 7), then post-processed:
//! - subschemas are inlined, and the root's `title` is dropped;
//! - an optional property loses the `null` schemars gives an `Option`, since a
//!   zod `.optional()` field is simply left out of `required`;
//! - an integer loses schemars' `format: int64` and the like;
//! - every object with `properties` gets `additionalProperties: false` unless
//!   it says otherwise, as zod's strip mode emitted.
//!
//! Write input structs with `#[serde(rename_all = "camelCase")]`, doc comments
//! as descriptions (on the struct too, where it becomes the root's
//! description, so use `//` for a note that isn't for the model), `i64` for an unbounded integer (an unsigned type adds
//! `minimum: 0`), and `#[schemars(range(..))]` / `#[schemars(length(..))]`
//! for zod's `.min()` and `.max()`.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::generate::{Tool, ToolContext, ToolError, parse_input, tool};

/// The meta-schema zod-to-json-schema stamped on every tool schema.
pub const DRAFT_07: &str = "http://json-schema.org/draft-07/schema#";

/// The pattern zod's `.uuid()` emits beside `format: uuid`.
pub const UUID_PATTERN: &str = "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}|00000000-0000-0000-0000-000000000000|ffffffff-ffff-ffff-ffff-ffffffffffff)$";

/// The input schema for `T`, ready for a [`crate::types::ToolSpec`].
pub fn input_schema<T: JsonSchema>() -> Value {
    let mut settings = SchemaSettings::draft07();
    settings.inline_subschemas = true;
    let schema = settings.into_generator().into_root_schema_for::<T>();
    let mut value = schema.to_value();
    if let Some(root) = value.as_object_mut() {
        root.remove("title");
        root.remove("definitions");
        root.insert("$schema".into(), Value::String(DRAFT_07.into()));
    }
    tidy(&mut value);
    value
}

/// A tool whose input is `T`, parsed before `run` sees it. Arguments that
/// don't fit come back to the model as invalid input.
pub fn typed_tool<T, F>(name: &str, description: &str, run: F) -> Arc<dyn Tool>
where
    T: JsonSchema + DeserializeOwned + Send + 'static,
    F: Fn(T, ToolContext) -> BoxFuture<'static, Result<Value, ToolError>> + Send + Sync + 'static,
{
    tool(
        name,
        description,
        input_schema::<T>(),
        move |input, context| match parse_input::<T>(input) {
            Ok(parsed) => run(parsed, context),
            Err(error) => Box::pin(async move { Err(error) }),
        },
    )
}

const INTEGER_FORMATS: &[&str] = &[
    "int", "int8", "int16", "int32", "int64", "int128", "uint", "uint8", "uint16", "uint32",
    "uint64", "uint128",
];

fn tidy(value: &mut Value) {
    match value {
        Value::Object(map) => {
            tidy_schema(map);
            for child in map.values_mut() {
                tidy(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(tidy),
        _ => {}
    }
}

fn tidy_schema(map: &mut Map<String, Value>) {
    let is_integer = map.get("type").and_then(Value::as_str) == Some("integer");
    if is_integer
        && map
            .get("format")
            .and_then(Value::as_str)
            .is_some_and(|f| INTEGER_FORMATS.contains(&f))
    {
        map.remove("format");
    }
    // Numbers carry `format: double` from schemars; zod emitted none.
    if map.get("type").and_then(Value::as_str) == Some("number")
        && matches!(
            map.get("format").and_then(Value::as_str),
            Some("double" | "float")
        )
    {
        map.remove("format");
    }

    let Some(Value::Object(properties)) = map.get("properties") else {
        return;
    };
    let required: Vec<String> = map
        .get("required")
        .and_then(Value::as_array)
        .map(|r| {
            r.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let optional: Vec<String> = properties
        .keys()
        .filter(|k| !required.contains(k))
        .cloned()
        .collect();
    if let Some(Value::Object(properties)) = map.get_mut("properties") {
        for name in optional {
            if let Some(Value::Object(property)) = properties.get_mut(&name) {
                drop_null(property);
            }
        }
    }
    if map.get("type").and_then(Value::as_str) == Some("object") {
        map.entry("additionalProperties")
            .or_insert(Value::Bool(false));
    }
}

/// Takes the `null` schemars adds for an `Option` off an optional property.
fn drop_null(property: &mut Map<String, Value>) {
    // `#[serde(default)]` on an `Option` adds a `default: null` zod never emitted.
    if property.get("default").is_some_and(Value::is_null) {
        property.remove("default");
    }
    // An `Option` of a unit-variant enum lists `null` among the values too.
    if let Some(Value::Array(values)) = property.get_mut("enum") {
        values.retain(|v| !v.is_null());
    }
    if let Some(Value::Array(types)) = property.get_mut("type") {
        types.retain(|t| t != "null");
        if types.len() == 1 {
            let only = types.remove(0);
            property.insert("type".into(), only);
        }
    }
    let Some(Value::Array(variants)) = property.get_mut("anyOf") else {
        return;
    };
    variants.retain(|v| v.get("type").and_then(Value::as_str) != Some("null"));
    if variants.len() == 1 {
        let Some(Value::Object(only)) = variants.pop() else {
            return;
        };
        property.remove("anyOf");
        for (key, value) in only {
            property.entry(key).or_insert(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::json;

    use super::*;

    // `search_tools` in the sidecar's `meta.json` fixture. A doc comment here
    // would become the schema's root description.
    #[derive(Deserialize, JsonSchema)]
    #[allow(dead_code)]
    struct SearchInput {
        /// What you want to accomplish, in natural language
        query: String,
        #[schemars(range(min = 1, max = 25))]
        limit: Option<i64>,
    }

    /// Provide either ids or all: true
    #[derive(Deserialize, JsonSchema)]
    #[allow(dead_code)]
    struct UnmountInput {
        ids: Option<Vec<String>>,
        all: Option<bool>,
    }

    #[derive(Deserialize, JsonSchema)]
    #[serde(rename_all = "lowercase")]
    enum Scope {
        Daily,
        Weekly,
    }

    #[derive(Deserialize, JsonSchema)]
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)]
    struct CreateTask {
        /// Short description of the task
        title: String,
        scope: Scope,
        /// Project this task serves, if any
        #[schemars(extend("format" = "uuid", "pattern" = UUID_PATTERN))]
        project_id: Option<String>,
        #[schemars(length(min = 1, max = 50))]
        tags: Vec<Nested>,
    }

    #[derive(Deserialize, JsonSchema)]
    #[allow(dead_code)]
    struct Nested {
        label: String,
    }

    #[test]
    fn matches_zods_output_for_an_optional_bounded_integer() {
        assert_eq!(
            input_schema::<SearchInput>(),
            json!({
                "$schema": DRAFT_07,
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "What you want to accomplish, in natural language"
                    },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 25 }
                },
                "required": ["query"],
                "additionalProperties": false
            })
        );
    }

    #[test]
    fn keeps_a_root_description_and_has_no_required_when_nothing_is() {
        assert_eq!(
            input_schema::<UnmountInput>(),
            json!({
                "$schema": DRAFT_07,
                "type": "object",
                "properties": {
                    "ids": { "type": "array", "items": { "type": "string" } },
                    "all": { "type": "boolean" }
                },
                "description": "Provide either ids or all: true",
                "additionalProperties": false
            })
        );
    }

    #[test]
    fn inlines_enums_and_nested_objects() {
        let schema = input_schema::<CreateTask>();
        assert!(schema.get("definitions").is_none());
        assert_eq!(
            schema["properties"]["scope"],
            json!({ "type": "string", "enum": ["daily", "weekly"] })
        );
        assert_eq!(
            schema["properties"]["projectId"],
            json!({
                "type": "string",
                "description": "Project this task serves, if any",
                "format": "uuid",
                "pattern": UUID_PATTERN
            })
        );
        assert_eq!(
            schema["properties"]["tags"],
            json!({
                "type": "array",
                "minItems": 1,
                "maxItems": 50,
                "items": {
                    "type": "object",
                    "properties": { "label": { "type": "string" } },
                    "required": ["label"],
                    "additionalProperties": false
                }
            })
        );
        assert_eq!(schema["required"], json!(["title", "scope", "tags"]));
    }

    #[tokio::test]
    async fn a_typed_tool_refuses_arguments_that_dont_fit() {
        let search = typed_tool::<SearchInput, _>("search", "Search", |input, _| {
            Box::pin(async move { Ok(json!({ "query": input.query })) })
        });
        let context = ToolContext {
            tool_call_id: "c".into(),
            messages: Arc::new(Vec::new()),
            cancel: tokio_util::sync::CancellationToken::new(),
        };
        assert_eq!(
            search
                .execute(json!({ "query": "x" }), context.clone())
                .await,
            Ok(json!({ "query": "x" }))
        );
        assert!(matches!(
            search.execute(json!({ "limit": 2 }), context).await,
            Err(ToolError::InvalidInput(_))
        ));
    }
}
