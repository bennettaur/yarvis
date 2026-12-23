//! The agent's artifact tools. Not registered on the MCP endpoint, for the
//! same reason as the todo tools: these are the in-app assistant's own
//! documents.
//!
//! `writer` is who is calling; a heads-down pass or specialist run can only
//! append to an artifact a chat turn created. The turn's `UntrustedReads`
//! records reading an untrusted artifact, and anything written after an
//! untrusted read is marked untrusted too. `web` does the same for text from
//! the user's signed-in browser, which must not end up in a web search.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_llm::generate::{Tool, ToolError, tool};
use yarvis_llm::schema::{DRAFT_07, UUID_PATTERN, typed_tool};

use super::diagram::{
    ELEMENT_TYPES, MAX_DIAGRAM_ELEMENTS, PATCHABLE, parse_changes, parse_diagram, parse_patch,
};
use super::scene::describe_scene;
use super::service::{
    ARTIFACT_LIST_LIMIT, Artifact, ArtifactError, ArtifactFormat, ArtifactPatch,
    CHAT_ARTIFACT_RUN_LIMIT, DiagramUpdate, MAX_ARTIFACT_CHARS, NewArtifact, NewDiagram,
    create_artifact, create_diagram, delete_artifact, get_artifact, list_artifacts,
    update_artifact, update_diagram,
};
use crate::AppState;
use crate::features::chat::destructive_tools::{changes_diagram, rewrites_artifact};
use crate::features::chat::tool_family::{
    ArtifactWriter, Confirm, FamilyTool, ToolDeps, ToolFamily, ToolPolicy, UntrustedReads,
};
use crate::features::fencing::{fence, new_nonce, untrusted_warning};
use crate::features::web::usage::WebUse;

/// The tag that fences these tools' results.
const TAG: &str = "recalled-content";

const TOO_LARGE: &str = "That would make the artifact longer than 100000 characters. Summarize or trim it, or start a new artifact.";

const APPEND_ONLY: &str = "This artifact came from a chat with the user, so you can only append to it. Start a new artifact to rewrite or rename it.";

const RUN_LIMIT: &str = "This artifact came from a chat with the user, and you can't grow it past 50000 characters, so the user has room to add to it. Start a new artifact for the rest.";

const CHAT_ARTIFACT_KEPT: &str =
    "This artifact came from a chat with the user, so only the user can delete it.";

const DIAGRAM_APPEND_ONLY: &str = "This diagram came from a chat with the user, so you can only add new elements to it. Start a new diagram to change or remove what is there.";

const DIAGRAM_FORMAT: &str = r##"It is an Excalidraw scene, written as Excalidraw element skeletons (what convertToExcalidrawElements takes). Every element needs an id you pick, e.g. "api" or "api-db", which update_diagram uses to change it. Types:
- rectangle, ellipse, diamond: x, y, width, height; label {text, fontSize, textAlign, verticalAlign, strokeColor} draws text inside, and the shape grows downward to fit it.
- text: x, y, text, fontSize, textAlign.
- arrow: start {id} and end {id} bind it to two different shapes, and it is drawn straight between their outlines, following them when they move. Unbound, give x, y and points ([[0, 0], [dx, dy], ...], relative to x and y). startArrowhead/endArrowhead: arrow (the default end), bar, dot, circle, triangle, diamond, or null for none. label {text, fontSize}.
- line: x, y and points; it can't bind, carry a label or have arrowheads.
- frame: children (ids), name. Each of x, y, width and height you leave out is fitted to the children, and arrows bound to a child are put in the frame too, so an arrow out of a frame stretches it.
Style on every type but frame: strokeColor, backgroundColor (hex like "#a5d8ff", or "transparent"), fillStyle (solid, hachure, cross-hatch, zigzag), strokeWidth, strokeStyle (solid, dashed, dotted), roughness (0 is clean, 1 the default sketchy look), opacity (0-100), angle (radians), groupIds, and roundness: {type: 3} rounds a shape's corners, {type: 2} curves an arrow or line through its points. Text is always drawn in Helvetica, and other Excalidraw properties are dropped.
Coordinates are pixels and y grows downward. Later elements are drawn on top of earlier ones. The pane shows the diagram in dark mode by inverting its colours, so pick colours for a white background. Up to 600 elements."##;

const SCENE_HINT: &str = "The result describes where every element ended up (text sizes are estimates) and lists problems: overlaps, labels that don't fit, arrows that cross a shape. Check it, and fix what you didn't mean with update_diagram.";

const DIAGRAM_NOT_TEXT: &str = "That artifact is a diagram. Change it with update_diagram; update_artifact can't edit its content.";

const NOT_A_DIAGRAM: &str = "That artifact is a document, not a diagram. Use update_artifact.";

const DIAGRAM_TOO_LARGE: &str = "That would make the diagram longer than 100000 characters. Shorten labels, or split it into two diagrams.";

const LINK_HINT: &str = "Returns a link: put it in your reply as a markdown link, e.g. [Morning brief](yarvis://artifact/<id>), so the user can open it beside the chat.";

/// Shown for a title that may quote the signed-in browser, so a listing
/// doesn't cost the chat its web search.
const TITLE_WITHHELD: &str = "(may quote the user's signed-in browser; get_artifact shows it, and ends web searching in this chat)";

const NO_SUCH_ARTIFACT: &str = "no artifact with that id";

/// The address the chat renders as a link that opens the artifact beside the
/// conversation. `src/lib/artifactLink.ts` parses it.
pub fn artifact_link(id: Uuid) -> String {
    format!("yarvis://artifact/{id}")
}

fn error(message: &str) -> Value {
    json!({ "error": message })
}

fn failed(e: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(e.to_string())
}

/// What every tool in the family needs at call time.
#[derive(Clone)]
struct Ctx {
    state: AppState,
    writer: ArtifactWriter,
    reads: Arc<UntrustedReads>,
    web: Arc<WebUse>,
}

impl Ctx {
    fn db(&self) -> Result<PgPool, ToolError> {
        self.state.db.pool().cloned().map_err(failed)
    }

    /// Text written after an untrusted read may have come from what was read.
    fn tainted(&self) -> bool {
        self.reads.any()
    }

    fn read(&self, untrusted: bool) {
        if untrusted {
            self.reads
                .has_read_untrusted_artifact
                .store(true, Ordering::Relaxed);
        }
    }

    /// Notes that the model is shown `artifact`. The entry returned goes in
    /// the result, where later turns look for [`BROWSER_READ_MARK`].
    fn read_whole(&self, artifact: &Artifact) -> Map<String, Value> {
        self.read(artifact.untrusted);
        let mut out = Map::new();
        if artifact.from_browser {
            self.web.mark_signed_in_page_read();
            out.insert("accessed".into(), "browser".into());
        }
        out
    }

    /// What the model sees of a diagram after a change or read. Labels and
    /// ids may come from an unattended run, so the scene and the problems are
    /// both fenced.
    fn scene_of(&self, artifact: &Artifact) -> Result<Map<String, Value>, ToolError> {
        let mut out = self.read_whole(artifact);
        let scene = describe_scene(&parse_diagram(&artifact.content).map_err(failed)?);
        let nonce = new_nonce();
        let problems = if scene.problems.is_empty() {
            "none".to_string()
        } else {
            scene.problems.join("\n")
        };
        out.insert("warning".into(), untrusted_warning(&nonce, TAG).into());
        out.insert("bounds".into(), scene.bounds.into());
        out.insert(
            "scene".into(),
            fence(&scene.elements.join("\n"), &nonce, TAG).into(),
        );
        out.insert("problems".into(), fence(&problems, &nonce, TAG).into());
        Ok(out)
    }
}

// ---- checks for what zod enforced before `execute` ran ----

fn invalid(field: &str, message: &str) -> ToolError {
    ToolError::InvalidInput(format!("{field}: {message}"))
}

/// zod's `.trim().min(1).max(200)`: the trimmed title.
fn check_title(field: &str, title: &str) -> Result<String, ToolError> {
    let trimmed = title.trim();
    let len = trimmed.chars().count();
    if len < 1 {
        return Err(invalid(
            field,
            "String must contain at least 1 character(s)",
        ));
    }
    if len > 200 {
        return Err(invalid(
            field,
            "String must contain at most 200 character(s)",
        ));
    }
    Ok(trimmed.to_string())
}

fn check_max(field: &str, value: Option<&str>, max: usize) -> Result<(), ToolError> {
    if value.is_some_and(|v| v.chars().count() > max) {
        return Err(invalid(
            field,
            &format!("String must contain at most {max} character(s)"),
        ));
    }
    Ok(())
}

/// zod's `.uuid()`: versions 1 to 8 with the RFC variant, or the nil and max ids.
fn check_uuid(id: &str) -> Result<Uuid, ToolError> {
    let b = id.as_bytes();
    let shaped = b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        });
    let versioned = shaped && (b'1'..=b'8').contains(&b[14]) && b"89abAB".contains(&b[19]);
    let special = id == "00000000-0000-0000-0000-000000000000"
        || id == "ffffffff-ffff-ffff-ffff-ffffffffffff";
    if !(versioned || special) {
        return Err(invalid("id", "Invalid uuid"));
    }
    Uuid::parse_str(id).map_err(|_| invalid("id", "Invalid uuid"))
}

// ---- inputs ----

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct CreateInput {
    /// Short and specific, e.g. 'Morning brief 2026-10-30'
    #[schemars(length(min = 1, max = 200))]
    title: String,
    /// Markdown. Leave out to start an empty scratchpad
    #[schemars(length(max = 100000))]
    content: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListInput {
    #[schemars(length(max = 200))]
    title_contains: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct IdInput {
    #[schemars(extend("format" = "uuid", "pattern" = UUID_PATTERN))]
    id: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct UpdateInput {
    #[schemars(extend("format" = "uuid", "pattern" = UUID_PATTERN))]
    id: String,
    #[schemars(length(min = 1, max = 200))]
    title: Option<String>,
    /// Replaces the whole content
    #[schemars(length(max = 100000))]
    content: Option<String>,
    /// Added to the end as-is; start it with a newline to begin a new line
    #[schemars(length(max = 100000))]
    append: Option<String>,
}

// ---- the diagram tools' schemas, written out as zod emitted them ----

fn id_schema() -> Value {
    json!({ "type": "string", "pattern": "^[A-Za-z0-9_.:-]{1,64}$" })
}

/// Whole bounds are written as integers, as zod-to-json-schema writes them.
fn num(min: f64, max: f64) -> Value {
    let bound = |n: f64| {
        if n.fract() == 0.0 {
            json!(n as i64)
        } else {
            json!(n)
        }
    };
    json!({ "type": "number", "minimum": bound(min), "maximum": bound(max) })
}

fn enum_of(values: &[&str]) -> Value {
    json!({ "type": "string", "enum": values })
}

fn nullable(schema: Value) -> Value {
    json!({ "anyOf": [schema, { "type": "null" }] })
}

/// The schema of one patchable property, before the patch makes it nullable.
fn property_schema(key: &str) -> Value {
    let coordinate = || json!({ "type": "number", "minimum": -100000, "maximum": 100000 });
    let color = || {
        json!({
            "type": "string",
            "pattern": "^(transparent|#[0-9a-fA-F]{3}|#[0-9a-fA-F]{6}|#[0-9a-fA-F]{8})$"
        })
    };
    let text = || json!({ "type": "string", "maxLength": 500 });
    let font_size = || json!({ "type": "number", "minimum": 8, "maximum": 200 });
    let text_align = || enum_of(&["left", "center", "right"]);
    let vertical_align = || enum_of(&["top", "middle", "bottom"]);
    let binding = || {
        json!({
            "type": "object",
            "properties": { "id": id_schema() },
            "required": ["id"],
            "additionalProperties": false
        })
    };
    let id_list = |max: usize| json!({ "maxItems": max, "type": "array", "items": id_schema() });
    match key {
        "x" | "y" => coordinate(),
        "width" | "height" => json!({ "type": "number", "minimum": 1, "maximum": 5000 }),
        "points" => json!({
            "minItems": 2, "maxItems": 100, "type": "array",
            "items": { "minItems": 2, "maxItems": 2, "type": "array", "items": coordinate() }
        }),
        "start" | "end" => binding(),
        "startArrowhead" | "endArrowhead" => nullable(enum_of(&[
            "arrow", "bar", "dot", "circle", "triangle", "diamond",
        ])),
        "label" => json!({
            "type": "object",
            "properties": {
                "text": text(),
                "fontSize": font_size(),
                "textAlign": text_align(),
                "verticalAlign": vertical_align(),
                "strokeColor": color()
            },
            "required": ["text"],
            "additionalProperties": false
        }),
        "text" => text(),
        "fontSize" => font_size(),
        "textAlign" => text_align(),
        "verticalAlign" => vertical_align(),
        "roundness" => nullable(json!({
            "type": "object",
            "properties": { "type": { "type": "integer", "minimum": 1, "maximum": 3 } },
            "required": ["type"],
            "additionalProperties": false
        })),
        "name" => json!({ "type": "string", "maxLength": 100 }),
        "children" => id_list(MAX_DIAGRAM_ELEMENTS),
        "strokeColor" | "backgroundColor" => color(),
        "fillStyle" => enum_of(&["hachure", "cross-hatch", "solid", "zigzag"]),
        "strokeWidth" => num(0.5, 16.0),
        "strokeStyle" => enum_of(&["solid", "dashed", "dotted"]),
        "roughness" => num(0.0, 2.0),
        "opacity" => num(0.0, 100.0),
        "angle" => num(-7.0, 7.0),
        "groupIds" => id_list(8),
        _ => json!({}),
    }
}

/// An upsert: an id, a type (required when `require_type`), and every
/// patchable property, each nullable.
fn patch_schema(require_type: bool) -> Value {
    let mut properties = Map::new();
    properties.insert("id".into(), id_schema());
    properties.insert("type".into(), enum_of(&ELEMENT_TYPES));
    for key in PATCHABLE {
        properties.insert(key.into(), nullable(property_schema(key)));
    }
    let required = if require_type {
        json!(["id", "type"])
    } else {
        json!(["id"])
    };
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

fn title_schema(description: Option<&str>) -> Value {
    let mut schema = json!({ "type": "string", "minLength": 1, "maxLength": 200 });
    if let Some(d) = description {
        schema["description"] = d.into();
    }
    schema
}

fn create_diagram_schema() -> Value {
    json!({
        "$schema": DRAFT_07,
        "type": "object",
        "properties": {
            "title": title_schema(Some("Short and specific, e.g. 'Checkout service architecture'")),
            "elements": { "maxItems": MAX_DIAGRAM_ELEMENTS, "type": "array", "items": patch_schema(true) }
        },
        "required": ["title", "elements"],
        "additionalProperties": false
    })
}

fn update_diagram_schema() -> Value {
    json!({
        "$schema": DRAFT_07,
        "type": "object",
        "properties": {
            "upsert": { "maxItems": MAX_DIAGRAM_ELEMENTS, "type": "array", "items": patch_schema(false) },
            "remove": { "maxItems": MAX_DIAGRAM_ELEMENTS, "type": "array", "items": id_schema() },
            "id": { "type": "string", "format": "uuid", "pattern": UUID_PATTERN },
            "title": title_schema(None),
            "addOnly": {
                "description": "True when every id you upsert is new and you remove nothing",
                "type": "boolean"
            }
        },
        "required": ["id"],
        "additionalProperties": false
    })
}

fn object_input(input: &Value) -> Result<&Map<String, Value>, ToolError> {
    input
        .as_object()
        .ok_or_else(|| ToolError::InvalidInput("Expected object".into()))
}

fn optional_title(input: &Map<String, Value>) -> Result<Option<String>, ToolError> {
    match input.get("title") {
        None => Ok(None),
        Some(Value::String(t)) => check_title("title", t).map(Some),
        Some(_) => Err(invalid("title", "Expected string")),
    }
}

// ---- the tools ----

pub fn tools(deps: &ToolDeps) -> ToolFamily {
    let ctx = Ctx {
        state: deps.state.clone(),
        writer: deps.artifact_writer(),
        reads: deps.untrusted_reads.clone(),
        web: deps.web.clone(),
    };
    let append_only_note = if ctx.writer == ArtifactWriter::Chat {
        String::new()
    } else {
        format!(
            " You can only append to an artifact that came from a chat with the user, up to {CHAT_ARTIFACT_RUN_LIMIT} characters, not rewrite, rename or delete it."
        )
    };
    let diagram_note = if ctx.writer == ArtifactWriter::Chat {
        ""
    } else {
        " You can only add new elements to a diagram that came from a chat with the user."
    };

    let tools = vec![
        FamilyTool::plain(create_artifact_tool(ctx.clone())),
        FamilyTool {
            scheduled_task_ok: true,
            ..FamilyTool::plain(list_artifacts_tool(ctx.clone()))
        },
        FamilyTool {
            scheduled_task_ok: true,
            ..FamilyTool::plain(get_artifact_tool(ctx.clone()))
        },
        FamilyTool {
            // Rewriting loses the text as surely as deleting it; an append doesn't.
            confirm: Confirm::When(Arc::new(|i| {
                rewrites_artifact(i.args) && (i.spoken || i.reads.any())
            })),
            ..FamilyTool::plain(update_artifact_tool(ctx.clone(), &append_only_note))
        },
        FamilyTool::plain(create_diagram_tool(ctx.clone())),
        FamilyTool {
            // An upsert onto an existing id is as lossy as removing it, and
            // which ids exist isn't known until the call runs.
            confirm: Confirm::When(Arc::new(|i| {
                changes_diagram(i.args) && (i.spoken || i.reads.any())
            })),
            ..FamilyTool::plain(update_diagram_tool(ctx.clone(), diagram_note))
        },
        FamilyTool {
            confirm: Confirm::Destructive,
            ..FamilyTool::plain(delete_artifact_tool(ctx, &append_only_note))
        },
    ];
    ToolFamily {
        name: "artifacts",
        policy: ToolPolicy::Always,
        tools,
    }
}

fn create_artifact_tool(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<CreateInput, _>(
        "create_artifact",
        &format!(
            "Write a document you or the user will come back to: a morning brief, a report, a plan, or a scratchpad of your own notes. Content is markdown. Returns the id to read or update it later. {LINK_HINT}"
        ),
        move |input, _| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let title = check_title("title", &input.title)?;
                check_max("content", input.content.as_deref(), MAX_ARTIFACT_CHARS)?;
                let db = ctx.db()?;
                let created = create_artifact(
                    &db,
                    &ctx.state.artifacts,
                    NewArtifact {
                        title,
                        content: input.content,
                        format: ArtifactFormat::Markdown,
                        writer: ctx.writer,
                        untrusted: ctx.tainted(),
                        from_browser: ctx.web.has_read_signed_in_page(),
                    },
                )
                .await;
                match created {
                    Ok(a) => Ok(json!({
                        "id": a.id,
                        "title": a.title,
                        "length": a.content.chars().count(),
                        "link": artifact_link(a.id),
                    })),
                    Err(ArtifactError::TooLarge) => Ok(error(TOO_LARGE)),
                    Err(e) => Err(failed(e)),
                }
            })
        },
    )
}

fn list_artifacts_tool(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<ListInput, _>(
        "list_artifacts",
        &format!(
            "Your artifacts, most recently changed first, without their content (the latest {ARTIFACT_LIST_LIMIT}; use titleContains to find an older one). Check here before creating one, so you add to an existing scratchpad rather than starting a second."
        ),
        move |input, _| {
            let ctx = ctx.clone();
            Box::pin(async move {
                check_max("titleContains", input.title_contains.as_deref(), 200)?;
                let db = ctx.db()?;
                let rows = list_artifacts(&db, input.title_contains.as_deref())
                    .await
                    .map_err(failed)?;
                // A pass can write a title as easily as content, so seeing
                // one counts as reading it.
                ctx.read(rows.iter().any(|a| a.untrusted));
                let nonce = new_nonce();
                let artifacts: Vec<Value> = rows
                    .iter()
                    .map(|a| {
                        let withheld = a.from_browser && !ctx.web.has_read_signed_in_page();
                        let title = if withheld { TITLE_WITHHELD } else { &a.title };
                        json!({
                            "id": a.id,
                            "title": fence(title, &nonce, TAG),
                            "format": a.format,
                            "createdBy": a.created_by,
                            "untrusted": a.untrusted,
                            "length": a.length,
                            "updatedAt": a.updated_at,
                        })
                    })
                    .collect();
                Ok(json!({
                    "warning": untrusted_warning(&nonce, TAG),
                    "artifacts": artifacts,
                }))
            })
        },
    )
}

fn get_artifact_tool(ctx: Ctx) -> Arc<dyn Tool> {
    typed_tool::<IdInput, _>(
        "get_artifact",
        "Read one of your artifacts in full. A diagram's content is its JSON elements, and the result also describes where each one is drawn and what looks wrong; read it before update_diagram so you use the ids already there.",
        move |input, _| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let id = check_uuid(&input.id)?;
                let db = ctx.db()?;
                let Some(a) = get_artifact(&db, id).await.map_err(failed)? else {
                    return Ok(error(NO_SUCH_ARTIFACT));
                };
                let accessed = ctx.read_whole(&a);
                // Fenced because an artifact can quote what a pass read (a
                // ticket, a Slack message), and that text must not read as an
                // instruction later.
                let nonce = new_nonce();
                let mut out = json!({
                    "warning": untrusted_warning(&nonce, TAG),
                    "id": a.id,
                    "title": fence(&a.title, &nonce, TAG),
                    "format": a.format,
                    "createdBy": a.created_by,
                    "untrusted": a.untrusted,
                    "content": fence(&a.content, &nonce, TAG),
                    "updatedAt": a.updated_at,
                });
                if a.format == ArtifactFormat::Excalidraw {
                    let scene = describe_scene(&parse_diagram(&a.content).map_err(failed)?);
                    let problems = if scene.problems.is_empty() {
                        "none".to_string()
                    } else {
                        scene.problems.join("\n")
                    };
                    out["bounds"] = scene.bounds.into();
                    out["problems"] = fence(&problems, &nonce, TAG).into();
                }
                for (key, value) in accessed {
                    out[key] = value;
                }
                Ok(out)
            })
        },
    )
}

fn update_artifact_tool(ctx: Ctx, append_only_note: &str) -> Arc<dyn Tool> {
    typed_tool::<UpdateInput, _>(
        "update_artifact",
        &format!(
            "Change one of your artifacts. Use append to add to the end (a new note, today's entry) without resending what is there; use content to rewrite it whole. Read it with get_artifact first if you are rewriting.{append_only_note}"
        ),
        move |input, _| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let id = check_uuid(&input.id)?;
                let title = input
                    .title
                    .as_deref()
                    .map(|t| check_title("title", t))
                    .transpose()?;
                check_max("content", input.content.as_deref(), MAX_ARTIFACT_CHARS)?;
                check_max("append", input.append.as_deref(), MAX_ARTIFACT_CHARS)?;
                let db = ctx.db()?;
                let patch = ArtifactPatch {
                    title,
                    content: input.content,
                    append: input.append,
                    writer: ctx.writer,
                    untrusted: ctx.tainted(),
                    from_browser: ctx.web.has_read_signed_in_page(),
                };
                match update_artifact(&db, &ctx.state.artifacts, id, patch).await {
                    Ok(Some(a)) => Ok(json!({
                        "id": a.id,
                        "length": a.content.chars().count(),
                        "link": artifact_link(a.id),
                    })),
                    Ok(None) => Ok(error(NO_SUCH_ARTIFACT)),
                    Err(ArtifactError::NotADocument(_)) => Ok(error(DIAGRAM_NOT_TEXT)),
                    Err(ArtifactError::TooLarge) => Ok(error(TOO_LARGE)),
                    Err(ArtifactError::AppendOnly) => Ok(error(APPEND_ONLY)),
                    Err(ArtifactError::RunLimit) => Ok(error(RUN_LIMIT)),
                    Err(e) => Err(failed(e)),
                }
            })
        },
    )
}

fn create_diagram_tool(ctx: Ctx) -> Arc<dyn Tool> {
    tool(
        "create_diagram",
        &format!(
            "Draw a diagram the user can watch and come back to: an architecture sketch, a flow, a plan of how pieces connect. {DIAGRAM_FORMAT} {SCENE_HINT} {LINK_HINT}"
        ),
        create_diagram_schema(),
        move |input, _| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let input = object_input(&input)?;
                let title = match input.get("title") {
                    Some(Value::String(t)) => check_title("title", t)?,
                    _ => return Err(invalid("title", "Required")),
                };
                let Some(Value::Array(raw)) = input.get("elements") else {
                    return Err(invalid("elements", "Required"));
                };
                if raw.len() > MAX_DIAGRAM_ELEMENTS {
                    return Err(invalid(
                        "elements",
                        &format!("Array must contain at most {MAX_DIAGRAM_ELEMENTS} element(s)"),
                    ));
                }
                let mut elements = Vec::with_capacity(raw.len());
                for (i, element) in raw.iter().enumerate() {
                    let patch = parse_patch(element, true)
                        .map_err(|issue| invalid(&format!("elements.{i}"), &issue.describe()))?;
                    elements.push(Value::Object(patch));
                }
                let db = ctx.db()?;
                let created = create_diagram(
                    &db,
                    &ctx.state.artifacts,
                    NewDiagram {
                        title,
                        elements,
                        writer: ctx.writer,
                        untrusted: ctx.tainted(),
                        from_browser: ctx.web.has_read_signed_in_page(),
                    },
                )
                .await;
                match created {
                    Ok(a) => {
                        let mut out = Map::new();
                        out.insert("id".into(), json!(a.id));
                        out.insert("title".into(), json!(a.title));
                        out.insert("link".into(), artifact_link(a.id).into());
                        out.extend(ctx.scene_of(&a)?);
                        Ok(Value::Object(out))
                    }
                    Err(ArtifactError::Diagram(e)) => Ok(error(&e.0)),
                    Err(ArtifactError::TooLarge) => Ok(error(DIAGRAM_TOO_LARGE)),
                    Err(e) => Err(failed(e)),
                }
            })
        },
    )
}

fn update_diagram_tool(ctx: Ctx, writer_note: &str) -> Arc<dyn Tool> {
    tool(
        "update_diagram",
        &format!(
            "Change one of your diagrams in place; the user sees each change as it lands if they have it open. upsert takes elements by id: for an id that exists, the properties you send replace those on the element and the rest are kept (null clears one, except an arrowhead or roundness, where null means none); a new id adds an element, which needs a type and what that type requires. remove deletes elements by id; removing a shape also removes the arrows bound to it. Removals run first, then upserts in order. The format is the one create_diagram describes, and get_artifact shows the current elements. {SCENE_HINT} Set addOnly when every id you upsert is new and you remove nothing: such a change doesn't need the user's approval, and it is refused if it would touch an existing element.{writer_note}"
        ),
        update_diagram_schema(),
        move |input, _| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let input = object_input(&input)?;
                let id = match input.get("id") {
                    Some(Value::String(id)) => check_uuid(id)?,
                    _ => return Err(invalid("id", "Required")),
                };
                let title = optional_title(input)?;
                let add_only = match input.get("addOnly") {
                    None => false,
                    Some(Value::Bool(b)) => *b,
                    Some(_) => return Err(invalid("addOnly", "Expected boolean")),
                };
                let changes = parse_changes(input)
                    .map_err(|issue| ToolError::InvalidInput(issue.describe()))?;
                let db = ctx.db()?;
                let update = DiagramUpdate {
                    title,
                    changes,
                    add_only,
                    writer: ctx.writer,
                    untrusted: ctx.tainted(),
                    from_browser: ctx.web.has_read_signed_in_page(),
                };
                match update_diagram(&db, &ctx.state.artifacts, id, update).await {
                    Ok(Some(a)) => {
                        let mut out = Map::new();
                        out.insert("id".into(), json!(a.id));
                        out.insert("link".into(), artifact_link(a.id).into());
                        out.extend(ctx.scene_of(&a)?);
                        Ok(Value::Object(out))
                    }
                    Ok(None) => Ok(error(NO_SUCH_ARTIFACT)),
                    Err(ArtifactError::Diagram(e)) => Ok(error(&e.0)),
                    Err(ArtifactError::NotADiagram) => Ok(error(NOT_A_DIAGRAM)),
                    Err(ArtifactError::TooLarge) => Ok(error(DIAGRAM_TOO_LARGE)),
                    Err(ArtifactError::AppendOnly) => Ok(error(DIAGRAM_APPEND_ONLY)),
                    Err(ArtifactError::RunLimit) => Ok(error(RUN_LIMIT)),
                    Err(e) => Err(failed(e)),
                }
            })
        },
    )
}

fn delete_artifact_tool(ctx: Ctx, append_only_note: &str) -> Arc<dyn Tool> {
    typed_tool::<IdInput, _>(
        "delete_artifact",
        &format!("Permanently delete one of your artifacts.{append_only_note}"),
        move |input, _| {
            let ctx = ctx.clone();
            Box::pin(async move {
                let id = check_uuid(&input.id)?;
                let db = ctx.db()?;
                match delete_artifact(&db, &ctx.state.artifacts, id, ctx.writer).await {
                    Ok(true) => Ok(json!({ "id": input.id, "deleted": true })),
                    Ok(false) => Ok(error(NO_SUCH_ARTIFACT)),
                    Err(ArtifactError::AppendOnly) => Ok(error(CHAT_ARTIFACT_KEPT)),
                    Err(e) => Err(failed(e)),
                }
            })
        },
    )
}
