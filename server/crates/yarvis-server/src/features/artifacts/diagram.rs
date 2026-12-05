//! The content of an `excalidraw` artifact: Excalidraw element skeletons, the
//! input `convertToExcalidrawElements` takes, each with an id the agent picked
//! so a later change can edit one element without resending the rest. The app
//! draws them as they are (`src/lib/artifactDiagram.ts`).
//!
//! Only the properties below are kept. Everything else is dropped, so a stored
//! diagram can't carry a link, an image or custom data into the app.
//!
//! An arrow bound to a shape at both ends gets its position from those shapes
//! on every write, so moving a shape moves its arrows.
//!
//! Elements stay JSON objects rather than structs: an upsert merges properties
//! into the stored object, and the merged object is checked again as a whole,
//! as the sidecar's zod schemas did. The checks word their errors like zod's,
//! since the model reads them back.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};

use super::text_metrics::shape_height;

/// Past this a diagram is too big to read on screen, and too big to describe
/// back to the model.
pub const MAX_DIAGRAM_ELEMENTS: usize = 600;

pub const SHAPE_TYPES: [&str; 3] = ["rectangle", "ellipse", "diamond"];
pub const ELEMENT_TYPES: [&str; 7] = [
    "rectangle",
    "ellipse",
    "diamond",
    "text",
    "arrow",
    "line",
    "frame",
];

/// Where null is a value of its own (no arrowhead, sharp corners) rather than
/// "not set". Everywhere else a null clears the property, or on a new element
/// leaves it unset, since some models fill every property they don't use with one.
const NULL_IS_A_VALUE: [&str; 3] = ["startArrowhead", "endArrowhead", "roundness"];

const ID_MESSAGE: &str = "ids are 1-64 letters, digits, or _ . : -";
const COLOR_MESSAGE: &str = "a colour is a hex code like \"#1971c2\", or \"transparent\"";

/// Worded for the model, which reads it back as the tool's error.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{0}")]
pub struct DiagramError(pub String);

/// One checked element, as stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Element(Map<String, Value>);

impl Element {
    pub fn id(&self) -> &str {
        self.str("id").unwrap_or_default()
    }

    /// One of [`ELEMENT_TYPES`].
    pub fn kind(&self) -> &str {
        self.str("type").unwrap_or_default()
    }

    pub fn is_shape(&self) -> bool {
        SHAPE_TYPES.contains(&self.kind())
    }

    pub fn num(&self, key: &str) -> Option<f64> {
        self.0.get(key).and_then(Value::as_f64)
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        self.0.get(key).and_then(Value::as_str)
    }

    /// The id a `start` or `end` binding names.
    pub fn bound(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.get("id")?.as_str()
    }

    pub fn points(&self) -> Option<Vec<(f64, f64)>> {
        let points = self.0.get("points")?.as_array()?;
        Some(
            points
                .iter()
                .map(|p| {
                    let x = p.get(0).and_then(Value::as_f64).unwrap_or_default();
                    let y = p.get(1).and_then(Value::as_f64).unwrap_or_default();
                    (x, y)
                })
                .collect(),
        )
    }

    pub fn children(&self) -> Vec<&str> {
        self.0
            .get("children")
            .and_then(Value::as_array)
            .map(|c| c.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }

    pub fn label_text(&self) -> Option<&str> {
        self.0.get("label")?.get("text")?.as_str()
    }

    pub fn label_font_size(&self) -> Option<f64> {
        self.0.get("label")?.get("fontSize")?.as_f64()
    }

    pub fn as_map(&self) -> &Map<String, Value> {
        &self.0
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diagram {
    pub elements: Vec<Element>,
}

/// A change to a diagram: removals first, then upserts in order. Each upsert
/// names an element by id and carries only the properties it changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiagramChanges {
    pub upsert: Vec<Map<String, Value>>,
    /// Removing a shape also removes the arrows bound to it.
    pub remove: Vec<String>,
}

// ---- checks, worded like zod's issues ----

/// The first problem found, with the path to the property it is in.
#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub path: Vec<String>,
    pub message: String,
}

impl Issue {
    fn new(message: impl Into<String>) -> Self {
        Self {
            path: Vec::new(),
            message: message.into(),
        }
    }

    fn at(mut self, key: impl Into<String>) -> Self {
        self.path.insert(0, key.into());
        self
    }

    /// `path: message`, or just the message at the root.
    pub fn describe(&self) -> String {
        if self.path.is_empty() {
            self.message.clone()
        } else {
            format!("{}: {}", self.path.join("."), self.message)
        }
    }
}

fn received(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// A bound the way JavaScript prints it: `100000`, not `100000.0`.
fn js_number(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

fn number(value: &Value, min: f64, max: f64) -> Result<f64, Issue> {
    let n = value
        .as_f64()
        .ok_or_else(|| Issue::new(format!("Expected number, received {}", received(value))))?;
    if n < min {
        return Err(Issue::new(format!(
            "Number must be greater than or equal to {}",
            js_number(min)
        )));
    }
    if n > max {
        return Err(Issue::new(format!(
            "Number must be less than or equal to {}",
            js_number(max)
        )));
    }
    Ok(n)
}

fn string(value: &Value, max: usize) -> Result<&str, Issue> {
    let s = value
        .as_str()
        .ok_or_else(|| Issue::new(format!("Expected string, received {}", received(value))))?;
    if s.chars().count() > max {
        return Err(Issue::new(format!(
            "String must contain at most {max} character(s)"
        )));
    }
    Ok(s)
}

fn one_of(value: &Value, options: &[&str]) -> Result<(), Issue> {
    if value.as_str().is_some_and(|s| options.contains(&s)) {
        return Ok(());
    }
    let expected = options
        .iter()
        .map(|o| format!("'{o}'"))
        .collect::<Vec<_>>()
        .join(" | ");
    let got = match value {
        Value::String(s) => format!("'{s}'"),
        other => received(other).to_string(),
    };
    Err(Issue::new(format!(
        "Invalid enum value. Expected {expected}, received {got}"
    )))
}

fn array(value: &Value, min: usize, max: usize) -> Result<&Vec<Value>, Issue> {
    let items = value
        .as_array()
        .ok_or_else(|| Issue::new(format!("Expected array, received {}", received(value))))?;
    if min == max && items.len() != min {
        return Err(Issue::new(format!(
            "Array must contain exactly {min} element(s)"
        )));
    }
    if items.len() < min {
        return Err(Issue::new(format!(
            "Array must contain at least {min} element(s)"
        )));
    }
    if items.len() > max {
        return Err(Issue::new(format!(
            "Array must contain at most {max} element(s)"
        )));
    }
    Ok(items)
}

fn object(value: &Value) -> Result<&Map<String, Value>, Issue> {
    value
        .as_object()
        .ok_or_else(|| Issue::new(format!("Expected object, received {}", received(value))))
}

/// Plain ids, so one can't break out of the element ids Excalidraw builds from it.
pub fn is_element_id(id: &str) -> bool {
    let len = id.chars().count();
    (1..=64).contains(&len)
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
}

fn element_id(value: &Value) -> Result<(), Issue> {
    let id = value
        .as_str()
        .ok_or_else(|| Issue::new(format!("Expected string, received {}", received(value))))?;
    if is_element_id(id) {
        Ok(())
    } else {
        Err(Issue::new(ID_MESSAGE))
    }
}

fn is_color(c: &str) -> bool {
    c == "transparent"
        || c.strip_prefix('#').is_some_and(|hex| {
            matches!(hex.len(), 3 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

fn color(value: &Value) -> Result<(), Issue> {
    let c = value
        .as_str()
        .ok_or_else(|| Issue::new(format!("Expected string, received {}", received(value))))?;
    if is_color(c) {
        Ok(())
    } else {
        Err(Issue::new(COLOR_MESSAGE))
    }
}

fn coordinate(value: &Value) -> Result<(), Issue> {
    number(value, -100_000.0, 100_000.0).map(drop)
}

fn id_list(value: &Value, max: usize) -> Result<(), Issue> {
    for (i, item) in array(value, 0, max)?.iter().enumerate() {
        element_id(item).map_err(|e| e.at(i.to_string()))?;
    }
    Ok(())
}

/// The keys of an object schema, each with whether it is required.
fn keys(
    value: &Value,
    fields: &[(&str, bool)],
    check: impl Fn(&str, &Value) -> Result<(), Issue>,
) -> Result<Map<String, Value>, Issue> {
    let map = object(value)?;
    let mut out = Map::new();
    for &(key, required) in fields {
        match map.get(key) {
            Some(v) => {
                check(key, v).map_err(|e| e.at(key))?;
                out.insert(key.into(), v.clone());
            }
            None if required => return Err(Issue::new("Required").at(key)),
            None => {}
        }
    }
    Ok(out)
}

fn label(value: &Value) -> Result<(), Issue> {
    keys(
        value,
        &[
            ("text", true),
            ("fontSize", false),
            ("textAlign", false),
            ("verticalAlign", false),
            ("strokeColor", false),
        ],
        check_property,
    )
    .map(drop)
}

fn binding(value: &Value) -> Result<(), Issue> {
    keys(value, &[("id", true)], |_, v| element_id(v)).map(drop)
}

fn roundness(value: &Value) -> Result<(), Issue> {
    keys(value, &[("type", true)], |_, v| {
        let n = number(v, 1.0, 3.0)?;
        if n.fract() != 0.0 {
            return Err(Issue::new("Expected integer, received float"));
        }
        Ok(())
    })
    .map(drop)
}

fn points(value: &Value) -> Result<(), Issue> {
    for (i, point) in array(value, 2, 100)?.iter().enumerate() {
        let check = || -> Result<(), Issue> {
            for (j, c) in array(point, 2, 2)?.iter().enumerate() {
                coordinate(c).map_err(|e| e.at(j.to_string()))?;
            }
            Ok(())
        };
        check().map_err(|e| e.at(i.to_string()))?;
    }
    Ok(())
}

/// Checks one property's value. Null is handled by the caller.
fn check_property(key: &str, value: &Value) -> Result<(), Issue> {
    match key {
        "id" => element_id(value),
        "type" => one_of(value, &ELEMENT_TYPES),
        "x" | "y" => coordinate(value),
        "width" | "height" => number(value, 1.0, 5_000.0).map(drop),
        "points" => points(value),
        "start" | "end" => binding(value),
        "startArrowhead" | "endArrowhead" => one_of(
            value,
            &["arrow", "bar", "dot", "circle", "triangle", "diamond"],
        ),
        "label" => label(value),
        "text" => string(value, 500).map(drop),
        "fontSize" => number(value, 8.0, 200.0).map(drop),
        "textAlign" => one_of(value, &["left", "center", "right"]),
        "verticalAlign" => one_of(value, &["top", "middle", "bottom"]),
        "roundness" => roundness(value),
        "name" => string(value, 100).map(drop),
        "children" => id_list(value, MAX_DIAGRAM_ELEMENTS),
        "strokeColor" | "backgroundColor" => color(value),
        "fillStyle" => one_of(value, &["hachure", "cross-hatch", "solid", "zigzag"]),
        "strokeWidth" => number(value, 0.5, 16.0).map(drop),
        "strokeStyle" => one_of(value, &["solid", "dashed", "dotted"]),
        "roughness" => number(value, 0.0, 2.0).map(drop),
        "opacity" => number(value, 0.0, 100.0).map(drop),
        "angle" => number(value, -7.0, 7.0).map(drop),
        "groupIds" => id_list(value, 8),
        _ => Ok(()),
    }
}

/// Every property an upsert can set, in the order the tool's schema lists them.
pub const PATCHABLE: [&str; 26] = [
    "x",
    "y",
    "width",
    "height",
    "points",
    "start",
    "end",
    "startArrowhead",
    "endArrowhead",
    "label",
    "text",
    "fontSize",
    "textAlign",
    "verticalAlign",
    "roundness",
    "name",
    "children",
    "strokeColor",
    "backgroundColor",
    "fillStyle",
    "strokeWidth",
    "strokeStyle",
    "roughness",
    "opacity",
    "angle",
    "groupIds",
];

const STYLE: [&str; 9] = [
    "strokeColor",
    "backgroundColor",
    "fillStyle",
    "strokeWidth",
    "strokeStyle",
    "roughness",
    "opacity",
    "angle",
    "groupIds",
];

/// The properties a type keeps, in its schema's order, each with whether it
/// is required. Excalidraw binds, labels and puts heads on arrows only, so a
/// line is just a path; it gives a frame no style of its own.
fn fields_of(kind: &str) -> Vec<(&'static str, bool)> {
    let style = STYLE.iter().map(|&k| (k, false));
    let mut fields = vec![("id", true), ("type", true)];
    match kind {
        "rectangle" | "ellipse" | "diamond" => {
            fields.extend([
                ("x", true),
                ("y", true),
                ("width", true),
                ("height", true),
                ("roundness", false),
                ("label", false),
            ]);
            fields.extend(style);
        }
        "text" => {
            fields.extend([
                ("x", true),
                ("y", true),
                ("text", true),
                ("fontSize", false),
                ("textAlign", false),
                ("verticalAlign", false),
            ]);
            fields.extend(style);
        }
        "arrow" => {
            fields.extend([
                ("x", false),
                ("y", false),
                ("points", false),
                ("start", false),
                ("end", false),
                ("startArrowhead", false),
                ("endArrowhead", false),
                ("label", false),
                ("roundness", false),
            ]);
            fields.extend(style);
        }
        "line" => {
            fields.extend([
                ("x", true),
                ("y", true),
                ("points", true),
                ("roundness", false),
            ]);
            fields.extend(style);
        }
        _ => fields.extend([
            ("name", false),
            ("children", true),
            ("x", false),
            ("y", false),
            ("width", false),
            ("height", false),
        ]),
    }
    fields
}

fn element(value: &Value) -> Result<Element, Issue> {
    let map = object(value)?;
    // A null that isn't a value of its own means unset.
    let cleaned: Map<String, Value> = map
        .iter()
        .filter(|(k, v)| !v.is_null() || NULL_IS_A_VALUE.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let kind = match cleaned.get("type").and_then(Value::as_str) {
        Some(kind) if ELEMENT_TYPES.contains(&kind) => kind.to_string(),
        _ => {
            let expected = ELEMENT_TYPES
                .iter()
                .map(|o| format!("'{o}'"))
                .collect::<Vec<_>>()
                .join(" | ");
            return Err(
                Issue::new(format!("Invalid discriminator value. Expected {expected}")).at("type"),
            );
        }
    };
    let fields = fields_of(&kind);
    let checked = keys(&Value::Object(cleaned), &fields, |key, v| {
        if v.is_null() {
            // Only the null-is-a-value keys survive cleaning with a null.
            return Ok(());
        }
        check_property(key, v)
    })?;
    Ok(Element(checked))
}

/// Parses elements a tool call sent, naming the first bad one.
pub fn parse_elements(elements: &[Value]) -> Result<Vec<Element>, DiagramError> {
    elements
        .iter()
        .map(|value| {
            element(value).map_err(|issue| {
                let id = value.get("id").and_then(Value::as_str).unwrap_or("?");
                DiagramError(format!("element \"{id}\": {}", issue.describe()))
            })
        })
        .collect()
}

/// Checks an upsert as the tool's schema does: an id, and any patchable
/// property, each nullable. `type` is required when `require_type` is set
/// (`create_diagram`). Properties it doesn't know are dropped.
pub fn parse_patch(value: &Value, require_type: bool) -> Result<Map<String, Value>, Issue> {
    let map = object(value)?;
    let mut out = Map::new();
    match map.get("id") {
        Some(id) => {
            element_id(id).map_err(|e| e.at("id"))?;
            out.insert("id".into(), id.clone());
        }
        None => return Err(Issue::new("Required").at("id")),
    }
    match map.get("type") {
        Some(kind) => {
            one_of(kind, &ELEMENT_TYPES).map_err(|e| e.at("type"))?;
            out.insert("type".into(), kind.clone());
        }
        None if require_type => return Err(Issue::new("Required").at("type")),
        None => {}
    }
    for key in PATCHABLE {
        if let Some(v) = map.get(key) {
            if !v.is_null() {
                check_property(key, v).map_err(|e| e.at(key))?;
            }
            out.insert(key.into(), v.clone());
        }
    }
    Ok(out)
}

/// Checks the `upsert` and `remove` of a tool call.
pub fn parse_changes(input: &Map<String, Value>) -> Result<DiagramChanges, Issue> {
    let mut changes = DiagramChanges::default();
    if let Some(upsert) = input.get("upsert") {
        for (i, patch) in array(upsert, 0, MAX_DIAGRAM_ELEMENTS)
            .map_err(|e| e.at("upsert"))?
            .iter()
            .enumerate()
        {
            let patch = parse_patch(patch, false).map_err(|e| e.at(i.to_string()).at("upsert"))?;
            changes.upsert.push(patch);
        }
    }
    if let Some(remove) = input.get("remove") {
        id_list(remove, MAX_DIAGRAM_ELEMENTS).map_err(|e| e.at("remove"))?;
        changes.remove = remove
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
    }
    Ok(changes)
}

/// True when the changes only add elements, never touching one already there.
/// A new frame that holds an existing element counts as touching it, since the
/// frame clips what it holds.
pub fn only_adds(diagram: &Diagram, changes: &DiagramChanges) -> bool {
    if !changes.remove.is_empty() {
        return false;
    }
    let ids: HashSet<&str> = diagram.elements.iter().map(Element::id).collect();
    !changes.upsert.iter().any(|patch| {
        let touches_id = patch
            .get("id")
            .and_then(Value::as_str)
            .is_some_and(|id| ids.contains(id));
        let holds_existing = patch
            .get("children")
            .and_then(Value::as_array)
            .is_some_and(|c| c.iter().filter_map(Value::as_str).any(|c| ids.contains(c)));
        touches_id || holds_existing
    })
}

/// Reads stored content back. An empty string is an empty diagram, so a fresh
/// row needs no seeding.
pub fn parse_diagram(content: &str) -> Result<Diagram, DiagramError> {
    if content.trim().is_empty() {
        return Ok(Diagram::default());
    }
    let value: Value = serde_json::from_str(content)
        .map_err(|e| DiagramError(format!("stored diagram is not JSON: {e}")))?;
    let elements = value
        .get("elements")
        .ok_or_else(|| DiagramError("stored diagram has no elements".into()))
        .and_then(|e| {
            array(e, 0, MAX_DIAGRAM_ELEMENTS)
                .map_err(|issue| DiagramError(issue.at("elements").describe()))
        })?;
    Ok(Diagram {
        elements: parse_elements(elements)?,
    })
}

pub fn serialize_diagram(diagram: &Diagram) -> String {
    let elements: Vec<&Map<String, Value>> = diagram.elements.iter().map(|e| &e.0).collect();
    json!({ "elements": elements }).to_string()
}

/// Checks what a whole diagram must satisfy beyond its schema, and places the
/// arrows bound at both ends. Names the first problem, worded for the model to fix.
pub fn check_diagram(diagram: Diagram) -> Result<Diagram, DiagramError> {
    if diagram.elements.len() > MAX_DIAGRAM_ELEMENTS {
        return Err(DiagramError(format!(
            "a diagram can have at most {MAX_DIAGRAM_ELEMENTS} elements"
        )));
    }
    let mut by_id: HashMap<&str, &Element> = HashMap::new();
    for element in &diagram.elements {
        if by_id.insert(element.id(), element).is_some() {
            return Err(DiagramError(format!(
                "two elements have the id \"{}\"",
                element.id()
            )));
        }
    }
    let mut framed: HashSet<&str> = HashSet::new();
    let mut placed = Vec::with_capacity(diagram.elements.len());
    for element in &diagram.elements {
        match element.kind() {
            "frame" => {
                for child in element.children() {
                    if by_id.get(child).is_none_or(|t| t.kind() == "frame") {
                        return Err(DiagramError(format!(
                            "frame \"{}\" lists \"{child}\", which is not an element it can hold",
                            element.id()
                        )));
                    }
                    if !framed.insert(child) {
                        return Err(DiagramError(format!("\"{child}\" is in two frames")));
                    }
                }
                placed.push(element.clone());
            }
            "arrow" => placed.push(place_arrow(element, &by_id)?),
            _ => placed.push(element.clone()),
        }
    }
    Ok(Diagram { elements: placed })
}

fn place_arrow(
    element: &Element,
    by_id: &HashMap<&str, &Element>,
) -> Result<Element, DiagramError> {
    let id = element.id();
    let start = element.bound("start");
    let end = element.bound("end");
    for bound in [start, end].into_iter().flatten() {
        if !by_id.get(bound).is_some_and(|e| e.is_shape()) {
            return Err(DiagramError(format!(
                "arrow \"{id}\" is bound to \"{bound}\", which is not a rectangle, ellipse or diamond"
            )));
        }
    }
    if start.is_some() && start == end {
        return Err(DiagramError(format!(
            "arrow \"{id}\" starts and ends on the same shape"
        )));
    }
    if let (Some(from), Some(to)) = (start, end) {
        return Ok(connect(element, by_id[from], by_id[to]));
    }
    if element.num("x").is_none() || element.num("y").is_none() || element.points().is_none() {
        return Err(DiagramError(format!(
            "arrow \"{id}\" needs start and end shapes, or x, y and points"
        )));
    }
    Ok(element.clone())
}

/// Applies removals, then upserts in order. An upsert merges into the element
/// with its id, a null clears a property (see `NULL_IS_A_VALUE`), and the
/// result must be a whole element of its type, so a new one needs everything
/// its type requires.
pub fn apply_diagram_changes(
    diagram: &Diagram,
    changes: &DiagramChanges,
) -> Result<Diagram, DiagramError> {
    let mut removed: HashSet<&str> = changes.remove.iter().map(String::as_str).collect();
    // An arrow goes with a shape it is bound to, and leaves any frame listing it.
    for element in &diagram.elements {
        if element.kind() != "arrow" {
            continue;
        }
        let bound = [element.bound("start"), element.bound("end")];
        if bound.into_iter().flatten().any(|id| removed.contains(id)) {
            removed.insert(element.id());
        }
    }

    let mut order: Vec<String> = Vec::new();
    let mut elements: HashMap<String, Map<String, Value>> = HashMap::new();
    for element in &diagram.elements {
        if removed.contains(element.id()) {
            continue;
        }
        let mut map = element.0.clone();
        if element.kind() == "frame" {
            let kept: Vec<Value> = element
                .children()
                .into_iter()
                .filter(|c| !removed.contains(c))
                .map(Value::from)
                .collect();
            map.insert("children".into(), Value::Array(kept));
        }
        order.push(element.id().to_string());
        elements.insert(element.id().to_string(), map);
    }

    for patch in &changes.upsert {
        let id = patch.get("id").and_then(Value::as_str).unwrap_or_default();
        let kind = patch.get("type").and_then(Value::as_str);
        let current = elements.get(id);
        if let (Some(current), Some(kind)) = (current, kind) {
            let current_kind = current
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if current_kind != kind {
                return Err(DiagramError(format!(
                    "\"{id}\" is a {current_kind}; remove it and add it again to make it a {kind}"
                )));
            }
        }
        if current.is_none() && kind.is_none() {
            return Err(DiagramError(format!("new element \"{id}\" needs a type")));
        }
        let mut merged = current.cloned().unwrap_or_default();
        for (key, value) in patch {
            if value.is_null() && !NULL_IS_A_VALUE.contains(&key.as_str()) {
                merged.remove(key);
            } else {
                merged.insert(key.clone(), value.clone());
            }
        }
        if current.is_none() {
            order.push(id.to_string());
        }
        elements.insert(id.to_string(), merged);
    }

    let values: Vec<Value> = order
        .iter()
        .filter_map(|id| elements.remove(id))
        .map(Value::Object)
        .collect();
    check_diagram(Diagram {
        elements: parse_elements(&values)?,
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Box {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Box {
    pub fn center(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
}

/// Where the line from a shape's centre toward `toward` leaves its outline.
pub fn outline_point(shape: Box, kind: &str, toward: (f64, f64)) -> (f64, f64) {
    let (cx, cy) = shape.center();
    let dx = toward.0 - cx;
    let dy = toward.1 - cy;
    if dx == 0.0 && dy == 0.0 {
        return (cx, cy);
    }
    let a = shape.width / 2.0;
    let b = shape.height / 2.0;
    let scale = match kind {
        "ellipse" => 1.0 / ((dx / a).powi(2) + (dy / b).powi(2)).sqrt(),
        "diamond" => 1.0 / (dx.abs() / a + dy.abs() / b),
        _ => {
            let sx = if dx == 0.0 {
                f64::INFINITY
            } else {
                a / dx.abs()
            };
            let sy = if dy == 0.0 {
                f64::INFINITY
            } else {
                b / dy.abs()
            };
            sx.min(sy)
        }
    };
    (cx + dx * scale, cy + dy * scale)
}

/// A shape's box at the height it is drawn, grown to fit its label.
pub fn drawn_box(shape: &Element) -> Box {
    Box {
        x: shape.num("x").unwrap_or_default(),
        y: shape.num("y").unwrap_or_default(),
        width: shape.num("width").unwrap_or_default(),
        height: shape_height(shape),
    }
}

/// A straight line from one shape's outline to the other's, at the height each is drawn.
fn connect(element: &Element, from: &Element, to: &Element) -> Element {
    let a = drawn_box(from);
    let b = drawn_box(to);
    let start = outline_point(a, from.kind(), b.center());
    let end = outline_point(b, to.kind(), a.center());
    let mut map = element.0.clone();
    map.insert("x".into(), js_value(round_tenth(start.0)));
    map.insert("y".into(), js_value(round_tenth(start.1)));
    map.insert(
        "points".into(),
        json!([
            [0, 0],
            [
                js_value(round_tenth(end.0 - start.0)),
                js_value(round_tenth(end.1 - start.1))
            ]
        ]),
    );
    Element(map)
}

/// JavaScript's `Math.round`: halves round up, toward positive infinity.
pub fn js_round(n: f64) -> f64 {
    (n + 0.5).floor()
}

fn round_tenth(n: f64) -> f64 {
    js_round(n * 10.0) / 10.0
}

/// A number as `JSON.stringify` writes it: whole numbers without a `.0`.
fn js_value(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

#[cfg(test)]
mod tests;
