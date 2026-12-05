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
//!
//! zod's `.nullable().optional()` is an `Option<Option<T>>` with
//! `#[serde(default, deserialize_with = "double_option")]` and
//! `#[schemars(extend("nullable" = true))]`: the property keeps its `null` as
//! `anyOf: [<T>, { type: null }]`, the shape zod emitted. A zod `.uuid()`
//! string is `#[schemars(with = "UuidString")]` (or `Option<UuidString>`,
//! `Vec<UuidString>`).
//!
//! [`typed_tool`] checks the arguments against the schema before parsing
//! them, as the AI SDK checked them against the zod schema. See
//! [`InputValidator`] for the keywords it understands.

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use regex::Regex;
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

use crate::generate::{Tool, ToolContext, ToolError, parse_input, tool};

/// The meta-schema zod-to-json-schema stamped on every tool schema.
pub const DRAFT_07: &str = "http://json-schema.org/draft-07/schema#";

/// The pattern zod's `.uuid()` emits beside `format: uuid`.
pub const UUID_PATTERN: &str = "^([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[1-8][0-9a-fA-F]{3}-[89abAB][0-9a-fA-F]{3}-[0-9a-fA-F]{12}|00000000-0000-0000-0000-000000000000|ffffffff-ffff-ffff-ffff-ffffffffffff)$";

/// zod's `.datetime({ offset: true })`: an ISO 8601 datetime with `Z` or an
/// offset. zod emitted it beside `format: date-time`.
pub const DATETIME_PATTERN: &str = r"^(?:(?:\d\d[2468][048]|\d\d[13579][26]|\d\d0[48]|[02468][048]00|[13579][26]00)-02-29|\d{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12]\d|3[01])|(?:0[469]|11)-(?:0[1-9]|[12]\d|30)|(?:02)-(?:0[1-9]|1\d|2[0-8])))T(?:(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:\.\d+)?(?:Z|([+-](?:[01]\d|2[0-3]):[0-5]\d)))$";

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

/// A tool whose input is `T`, checked against its schema and parsed before
/// `run` sees it. Arguments that don't fit come back to the model as invalid
/// input, naming where and why.
///
/// Panics when the schema uses a keyword [`InputValidator`] can't check, so a
/// tool can't ship with a rule that is silently skipped. Families are built
/// by every test that snapshots them, so that shows up in tests.
pub fn typed_tool<T, F>(name: &str, description: &str, run: F) -> Arc<dyn Tool>
where
    T: JsonSchema + DeserializeOwned + Send + 'static,
    F: Fn(T, ToolContext) -> BoxFuture<'static, Result<Value, ToolError>> + Send + Sync + 'static,
{
    let schema = input_schema::<T>();
    let validator = InputValidator::new(&schema)
        .unwrap_or_else(|e| panic!("tool {name}: its input schema can't be checked: {e}"));
    tool(name, description, schema, move |input, context| {
        let parsed = validator
            .validate(&input)
            .map_err(ToolError::InvalidInput)
            .and_then(|()| parse_input::<T>(input));
        match parsed {
            Ok(parsed) => run(parsed, context),
            Err(error) => Box::pin(async move { Err(error) }),
        }
    })
}

// The schema of a zod `.uuid()` string, for `#[schemars(with)]`. A doc comment
// here would become the schema's description.
#[derive(JsonSchema)]
#[schemars(extend("format" = "uuid", "pattern" = UUID_PATTERN))]
#[allow(dead_code)]
pub struct UuidString(String);

/// Tells a field the model left out (`None`) from one it set to `null`
/// (`Some(None)`). Use with `#[serde(default)]`.
pub fn double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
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
    // A required `nullable` property (zod's `.nullable()` alone) is rewritten too.
    let optional: Vec<String> = properties
        .iter()
        .filter(|(k, v)| !required.contains(k) || v.get("nullable") == Some(&Value::Bool(true)))
        .map(|(k, _)| k.clone())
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

/// Takes the `null` schemars adds for an `Option` off an optional property,
/// or for one marked `nullable`, puts it back the way zod wrote it.
fn drop_null(property: &mut Map<String, Value>) {
    // `#[serde(default)]` on an `Option` adds a `default: null` zod never emitted.
    if property.get("default").is_some_and(Value::is_null) {
        property.remove("default");
    }
    let nullable = property.remove("nullable") == Some(Value::Bool(true));
    strip_null(property);
    if nullable {
        let description = property.remove("description");
        let inner = Value::Object(std::mem::take(property));
        if let Some(description) = description {
            property.insert("description".into(), description);
        }
        property.insert(
            "anyOf".into(),
            Value::Array(vec![inner, serde_json::json!({ "type": "null" })]),
        );
    }
}

fn strip_null(property: &mut Map<String, Value>) {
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

/// The keywords [`InputValidator`] checks, or reads past because they
/// describe rather than constrain.
const KNOWN_KEYWORDS: &[&str] = &[
    "$schema",
    "title",
    "description",
    "default",
    "type",
    "enum",
    "const",
    "properties",
    "required",
    "additionalProperties",
    "propertyNames",
    "items",
    "minItems",
    "maxItems",
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "anyOf",
    "oneOf",
    "allOf",
];

const KNOWN_FORMATS: &[&str] = &["uuid", "date-time", "email", "uri"];

/// Checks a tool's arguments against its input schema, as the AI SDK checked
/// them against the zod schema the sidecar wrote.
///
/// Understands the keywords zod-to-json-schema emitted for our tools:
/// `type` (one or a list), `enum`, `const`, `properties`, `required`,
/// `additionalProperties` (a schema; `false` only strips, as zod's default
/// did, and serde ignores unknown fields anyway), `propertyNames`, `items`,
/// `minItems`, `maxItems`, `minLength`, `maxLength` (in UTF-16 code units, as
/// JavaScript counts), `pattern`, `format` (`uuid`, `date-time`, `email`,
/// `uri`), `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`,
/// `anyOf`, `oneOf` and `allOf`. Any other keyword, any other format, or a
/// pattern the `regex` crate can't compile (lookaround, backreferences) is an
/// error from [`InputValidator::new`].
///
/// Patterns are compiled once, when the tool is built.
pub struct InputValidator {
    schema: Value,
    patterns: HashMap<String, Regex>,
}

impl InputValidator {
    pub fn new(schema: &Value) -> Result<Self, String> {
        let mut patterns = HashMap::new();
        compile(schema, "input", &mut patterns)?;
        Ok(Self {
            schema: schema.clone(),
            patterns,
        })
    }

    /// `Err` names the first problem found, with its path, in words the model
    /// can act on.
    pub fn validate(&self, value: &Value) -> Result<(), String> {
        self.check(&self.schema, value, "input")
    }

    fn check(&self, schema: &Value, value: &Value, path: &str) -> Result<(), String> {
        let Value::Object(schema) = schema else {
            return Ok(());
        };
        if let Some(types) = schema.get("type")
            && !type_matches(types, value)
        {
            return Err(format!(
                "{path} must be {}, not {}",
                describe_types(types),
                json_type(value)
            ));
        }
        if let Some(Value::Array(allowed)) = schema.get("enum")
            && !allowed.contains(value)
        {
            return Err(format!("{path} must be one of {}", list_values(allowed)));
        }
        if let Some(constant) = schema.get("const")
            && constant != value
        {
            return Err(format!("{path} must be {constant}"));
        }
        match value {
            Value::String(text) => self.check_string(schema, text, path)?,
            Value::Number(n) => check_number(schema, n.as_f64().unwrap_or(f64::NAN), path)?,
            Value::Array(items) => self.check_array(schema, items, path)?,
            Value::Object(fields) => self.check_object(schema, fields, path)?,
            _ => {}
        }
        if let Some(Value::Array(variants)) = schema.get("allOf") {
            for variant in variants {
                self.check(variant, value, path)?;
            }
        }
        if let Some(Value::Array(variants)) = schema.get("anyOf") {
            let errors: Vec<String> = variants
                .iter()
                .filter_map(|v| self.check(v, value, path).err())
                .collect();
            if errors.len() == variants.len() {
                return Err(self.closest_error(variants, value, errors, path));
            }
        }
        if let Some(Value::Array(variants)) = schema.get("oneOf") {
            let errors: Vec<String> = variants
                .iter()
                .filter_map(|v| self.check(v, value, path).err())
                .collect();
            match variants.len() - errors.len() {
                1 => {}
                0 => return Err(self.closest_error(variants, value, errors, path)),
                _ => {
                    return Err(format!(
                        "{path} matches more than one of the allowed shapes"
                    ));
                }
            }
        }
        Ok(())
    }

    /// The error of the variant whose type fits the value, which is the one
    /// the caller meant (a string with a bad pattern, not "isn't null").
    fn closest_error(
        &self,
        variants: &[Value],
        value: &Value,
        errors: Vec<String>,
        path: &str,
    ) -> String {
        variants
            .iter()
            .zip(&errors)
            .find(|(v, _)| v.get("type").is_some_and(|t| type_matches(t, value)))
            .map(|(_, e)| e.clone())
            .unwrap_or_else(|| {
                if errors.len() == 1 {
                    errors[0].clone()
                } else {
                    format!("{path} doesn't match any of the allowed shapes")
                }
            })
    }

    fn check_string(
        &self,
        schema: &Map<String, Value>,
        text: &str,
        path: &str,
    ) -> Result<(), String> {
        let len = text.encode_utf16().count() as u64;
        if let Some(min) = schema.get("minLength").and_then(Value::as_u64)
            && len < min
        {
            return Err(format!("{path} must be at least {min} characters"));
        }
        if let Some(max) = schema.get("maxLength").and_then(Value::as_u64)
            && len > max
        {
            return Err(format!("{path} must be at most {max} characters"));
        }
        if let Some(Value::String(pattern)) = schema.get("pattern")
            && !self.patterns[pattern].is_match(text)
        {
            return Err(format!("{path} must match the pattern {pattern}"));
        }
        if let Some(Value::String(format)) = schema.get("format")
            && !format_matches(format, text)
        {
            return Err(format!("{path} must be a valid {format}"));
        }
        Ok(())
    }

    fn check_array(
        &self,
        schema: &Map<String, Value>,
        items: &[Value],
        path: &str,
    ) -> Result<(), String> {
        let len = items.len() as u64;
        if let Some(min) = schema.get("minItems").and_then(Value::as_u64)
            && len < min
        {
            return Err(format!("{path} must have at least {min} items"));
        }
        if let Some(max) = schema.get("maxItems").and_then(Value::as_u64)
            && len > max
        {
            return Err(format!("{path} must have at most {max} items"));
        }
        if let Some(item_schema) = schema.get("items") {
            for (i, item) in items.iter().enumerate() {
                self.check(item_schema, item, &format!("{path}[{i}]"))?;
            }
        }
        Ok(())
    }

    fn check_object(
        &self,
        schema: &Map<String, Value>,
        fields: &Map<String, Value>,
        path: &str,
    ) -> Result<(), String> {
        if let Some(Value::Array(required)) = schema.get("required") {
            for name in required.iter().filter_map(Value::as_str) {
                if !fields.contains_key(name) {
                    return Err(format!("{path}.{name} is required"));
                }
            }
        }
        let properties = schema.get("properties").and_then(Value::as_object);
        for (name, field) in fields {
            let field_path = format!("{path}.{name}");
            match properties.and_then(|p| p.get(name)) {
                Some(property) => self.check(property, field, &field_path)?,
                None => {
                    if let Some(extra @ Value::Object(_)) = schema.get("additionalProperties") {
                        self.check(extra, field, &field_path)?;
                    }
                }
            }
            if let Some(names) = schema.get("propertyNames") {
                self.check(names, &Value::String(name.clone()), &field_path)?;
            }
        }
        Ok(())
    }
}

fn compile(
    schema: &Value,
    path: &str,
    patterns: &mut HashMap<String, Regex>,
) -> Result<(), String> {
    let schema = match schema {
        Value::Bool(_) => return Ok(()),
        Value::Object(schema) => schema,
        _ => return Err(format!("{path}: a schema must be an object")),
    };
    for (key, value) in schema {
        if !KNOWN_KEYWORDS.contains(&key.as_str()) {
            return Err(format!("{path}: unsupported keyword {key}"));
        }
        match (key.as_str(), value) {
            ("pattern", Value::String(pattern)) => {
                if !patterns.contains_key(pattern) {
                    let regex = Regex::new(pattern)
                        .map_err(|e| format!("{path}: pattern {pattern} doesn't compile: {e}"))?;
                    patterns.insert(pattern.clone(), regex);
                }
            }
            ("format", Value::String(format)) if !KNOWN_FORMATS.contains(&format.as_str()) => {
                return Err(format!("{path}: unsupported format {format}"));
            }
            ("properties", Value::Object(properties)) => {
                for (name, property) in properties {
                    compile(property, &format!("{path}.{name}"), patterns)?;
                }
            }
            ("items" | "additionalProperties" | "propertyNames", child) => {
                compile(child, &format!("{path}.{key}"), patterns)?;
            }
            ("anyOf" | "oneOf" | "allOf", Value::Array(variants)) => {
                for (i, variant) in variants.iter().enumerate() {
                    compile(variant, &format!("{path}.{key}[{i}]"), patterns)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn type_matches(types: &Value, value: &Value) -> bool {
    let one = |t: &str| match t {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "number" => value.is_number(),
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|f| f.fract() == 0.0)
        }
        _ => false,
    };
    match types {
        Value::String(t) => one(t),
        Value::Array(ts) => ts.iter().filter_map(Value::as_str).any(one),
        _ => true,
    }
}

fn describe_types(types: &Value) -> String {
    let name = |t: &str| match t {
        "integer" => "an integer".to_string(),
        "object" | "array" => format!("an {t}"),
        "null" => "null".to_string(),
        other => format!("a {other}"),
    };
    match types {
        Value::String(t) => name(t),
        Value::Array(ts) => ts
            .iter()
            .filter_map(Value::as_str)
            .map(name)
            .collect::<Vec<_>>()
            .join(" or "),
        other => other.to_string(),
    }
}

fn list_values(values: &[Value]) -> String {
    values
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn check_number(schema: &Map<String, Value>, n: f64, path: &str) -> Result<(), String> {
    let bound = |key: &str| schema.get(key).and_then(Value::as_f64);
    if let Some(min) = bound("minimum")
        && n < min
    {
        return Err(format!("{path} must be at least {min}"));
    }
    if let Some(max) = bound("maximum")
        && n > max
    {
        return Err(format!("{path} must be at most {max}"));
    }
    if let Some(min) = bound("exclusiveMinimum")
        && n <= min
    {
        return Err(format!("{path} must be more than {min}"));
    }
    if let Some(max) = bound("exclusiveMaximum")
        && n >= max
    {
        return Err(format!("{path} must be less than {max}"));
    }
    Ok(())
}

static DATETIME_REGEX: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
    Regex::new(DATETIME_PATTERN).expect("the datetime pattern compiles")
});

static UUID_REGEX: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(UUID_PATTERN).expect("the uuid pattern compiles"));

fn format_matches(format: &str, text: &str) -> bool {
    match format {
        "uuid" => UUID_REGEX.is_match(text),
        "date-time" => DATETIME_REGEX.is_match(text),
        // zod's email check is stricter; this keeps an obvious non-address out.
        "email" => text.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && domain.contains('.') && !text.contains(char::is_whitespace)
        }),
        "uri" => url::Url::parse(text).is_ok(),
        _ => false,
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

    // ---- input validation ----

    fn validator(schema: Value) -> InputValidator {
        InputValidator::new(&schema).unwrap()
    }

    fn rejects(schema: Value, value: Value, expected: &str) {
        let error = validator(schema).validate(&value).unwrap_err();
        assert_eq!(error, expected);
    }

    #[test]
    fn checks_type_and_names_the_path() {
        let schema = json!({ "type": "object", "properties": { "ids": { "type": "array", "items": { "type": "string" } } } });
        rejects(
            schema,
            json!({ "ids": ["a", 2] }),
            "input.ids[1] must be a string, not a number",
        );
        rejects(
            json!({ "type": "integer" }),
            json!(1.5),
            "input must be an integer, not a number",
        );
        assert!(
            validator(json!({ "type": "integer" }))
                .validate(&json!(2))
                .is_ok()
        );
    }

    #[test]
    fn checks_required_and_strips_unknown_fields() {
        let schema = json!({
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"],
            "additionalProperties": false
        });
        rejects(schema.clone(), json!({}), "input.id is required");
        // zod's default mode strips an unknown key rather than refusing it.
        assert!(
            validator(schema)
                .validate(&json!({ "id": "x", "extra": 1 }))
                .is_ok()
        );
    }

    #[test]
    fn checks_string_lengths_in_utf16_units() {
        let schema = json!({ "type": "string", "minLength": 1, "maxLength": 2 });
        rejects(
            schema.clone(),
            json!(""),
            "input must be at least 1 characters",
        );
        rejects(
            schema.clone(),
            json!("abc"),
            "input must be at most 2 characters",
        );
        // One emoji is two UTF-16 units, as JavaScript's length counts it.
        assert!(validator(schema.clone()).validate(&json!("😀")).is_ok());
        rejects(schema, json!("😀a"), "input must be at most 2 characters");
    }

    #[test]
    fn checks_patterns_and_formats() {
        rejects(
            json!({ "type": "string", "pattern": r"^\d{4}-\d{2}-\d{2}$" }),
            json!("2026-5-1"),
            r"input must match the pattern ^\d{4}-\d{2}-\d{2}$",
        );
        rejects(
            json!({ "type": "string", "format": "uuid" }),
            json!("{00000000-0000-4000-8000-000000000000}"),
            "input must be a valid uuid",
        );
        rejects(
            json!({ "type": "string", "format": "date-time" }),
            json!("2026-12-05T09:00:00"),
            "input must be a valid date-time",
        );
        rejects(
            json!({ "type": "string", "format": "uri" }),
            json!("not a url"),
            "input must be a valid uri",
        );
        rejects(
            json!({ "type": "string", "format": "email" }),
            json!("nobody"),
            "input must be a valid email",
        );
        assert!(
            validator(json!({ "format": "date-time" }))
                .validate(&json!("2026-12-05T09:00:00+01:00"))
                .is_ok()
        );
    }

    #[test]
    fn checks_numeric_bounds() {
        let schema = json!({ "type": "integer", "minimum": 1, "maximum": 90 });
        rejects(schema.clone(), json!(0), "input must be at least 1");
        rejects(schema, json!(91), "input must be at most 90");
        rejects(
            json!({ "exclusiveMinimum": 0 }),
            json!(0),
            "input must be more than 0",
        );
        rejects(
            json!({ "exclusiveMaximum": 1 }),
            json!(1),
            "input must be less than 1",
        );
    }

    #[test]
    fn checks_array_sizes() {
        let schema = json!({ "type": "array", "minItems": 1, "maxItems": 2 });
        rejects(
            schema.clone(),
            json!([]),
            "input must have at least 1 items",
        );
        rejects(schema, json!([1, 2, 3]), "input must have at most 2 items");
    }

    #[test]
    fn checks_enum_and_const() {
        rejects(
            json!({ "enum": ["open", "done"] }),
            json!("closed"),
            r#"input must be one of "open", "done""#,
        );
        rejects(json!({ "const": "x" }), json!("y"), r#"input must be "x""#);
    }

    #[test]
    fn reports_the_nullable_variant_that_fits() {
        let schema = json!({ "anyOf": [{ "type": "string", "maxLength": 2 }, { "type": "null" }] });
        assert!(validator(schema.clone()).validate(&Value::Null).is_ok());
        rejects(schema, json!("abc"), "input must be at most 2 characters");
    }

    #[test]
    fn checks_one_of_and_all_of() {
        let one_of = json!({ "oneOf": [{ "type": "string" }, { "type": "integer" }] });
        assert!(validator(one_of.clone()).validate(&json!(1)).is_ok());
        rejects(
            one_of,
            json!(true),
            "input doesn't match any of the allowed shapes",
        );
        let all_of =
            json!({ "allOf": [{ "type": "string", "maxLength": 3 }, { "pattern": "^[a-z]+$" }] });
        rejects(all_of, json!("AB"), "input must match the pattern ^[a-z]+$");
    }

    #[test]
    fn checks_property_names_and_additional_property_schemas() {
        let schema = json!({ "type": "object", "additionalProperties": { "type": "string" }, "propertyNames": { "pattern": "^[a-z]+$" } });
        rejects(
            schema.clone(),
            json!({ "a": 1 }),
            "input.a must be a string, not a number",
        );
        rejects(
            schema,
            json!({ "B": "x" }),
            "input.B must match the pattern ^[a-z]+$",
        );
    }

    #[test]
    fn refuses_a_keyword_or_format_it_cant_check() {
        assert!(InputValidator::new(&json!({ "multipleOf": 2 })).is_err());
        assert!(InputValidator::new(&json!({ "format": "ipv4" })).is_err());
        assert!(InputValidator::new(&json!({ "pattern": "(?=x)" })).is_err());
    }

    /// Every schema the sidecar offered compiles, so nothing it relied on is
    /// skipped.
    #[test]
    fn understands_every_sidecar_tool_schema() {
        let dir = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../yarvis-server/tests/fixtures/tool_schemas"
        );
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let tools: Value =
                serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            for (name, tool) in tools.as_object().unwrap() {
                if let Err(e) = InputValidator::new(&tool["inputSchema"]) {
                    panic!("{}: {name}: {e}", path.display());
                }
            }
        }
    }

    #[derive(Deserialize, JsonSchema)]
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)]
    struct Nullable {
        #[serde(default, deserialize_with = "double_option")]
        #[schemars(extend("nullable" = true), regex(pattern = "^x$"))]
        target_date: Option<Option<String>>,
        /// Who it waits on
        #[serde(default, deserialize_with = "double_option")]
        #[schemars(extend("nullable" = true), length(max = 5))]
        waiting_on: Option<Option<String>>,
        #[schemars(with = "Option<Vec<UuidString>>")]
        ids: Option<Vec<String>>,
    }

    #[test]
    fn writes_a_nullable_field_as_zod_did() {
        let schema = input_schema::<Nullable>();
        assert_eq!(
            schema["properties"]["targetDate"],
            json!({ "anyOf": [{ "type": "string", "pattern": "^x$" }, { "type": "null" }] })
        );
        assert_eq!(
            schema["properties"]["waitingOn"],
            json!({
                "description": "Who it waits on",
                "anyOf": [{ "type": "string", "maxLength": 5 }, { "type": "null" }]
            })
        );
        assert_eq!(
            schema["properties"]["ids"],
            json!({ "type": "array", "items": { "type": "string", "format": "uuid", "pattern": UUID_PATTERN } })
        );
        assert!(schema.get("required").is_none());
    }
}
