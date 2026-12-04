//! The agent's own todo tools. Not registered on the MCP endpoint: this is
//! the in-app assistant's working state, and a Claude Code session writing to
//! it would be one agent rewriting another's plan.
//! Ported from `sidecar/src/todos/tools.ts`.

use std::sync::Arc;

use futures_util::FutureExt;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_llm::generate::Tool;
use yarvis_llm::schema::{UUID_PATTERN, typed_tool};

use super::{
    ListTodos, NewTodo, Priority, TodoPatch, TodoStatus, create_todo, delete_todo, get_todo,
    list_todos, update_todo,
};
use crate::AppState;
use crate::features::chat::tool_family::{FamilyTool, ToolDeps, ToolFamily, ToolPolicy};
use crate::features::tasks::tool_input::{
    DATETIME_PATTERN, UuidString, check_len, check_opt_len, failed, offset_datetime, pool,
    priority_schema, string_enum,
};

pub fn tools(deps: &ToolDeps) -> ToolFamily {
    let state = &deps.state;
    let scheduled_ok = |tool| FamilyTool {
        scheduled_task_ok: true,
        ..FamilyTool::plain(tool)
    };
    ToolFamily {
        tools: vec![
            FamilyTool::plain(create(state.clone())),
            scheduled_ok(list(state.clone())),
            scheduled_ok(get(state.clone())),
            FamilyTool::plain(update(state.clone())),
            FamilyTool::plain(delete(state.clone())),
        ],
        ..ToolFamily::empty("todos", ToolPolicy::Always)
    }
}

const STATUSES: [&str; 5] = ["pending", "in_progress", "blocked", "done", "wont_do"];

fn status_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    string_enum(&STATUSES)
}

fn statuses_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "description": "Defaults to the open ones",
        "type": "array",
        "items": { "type": "string", "enum": STATUSES },
    })
}

fn no_todo() -> Value {
    json!({ "error": "no todo with that id" })
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct CreateInput {
    #[schemars(length(min = 1, max = 500))]
    title: String,
    /// What doing this involves
    #[schemars(length(max = 4000))]
    details: Option<String>,
    #[serde(default)]
    #[schemars(schema_with = "priority_schema")]
    priority: Option<Priority>,
    /// Project this serves, if any
    #[schemars(with = "Option<String>", extend("format" = "uuid", "pattern" = UUID_PATTERN))]
    project_id: Option<Uuid>,
    /// When this needs to be done by, as an ISO timestamp
    #[schemars(extend("format" = "date-time"), regex(pattern = DATETIME_PATTERN))]
    due_at: Option<String>,
}

fn create(state: AppState) -> Arc<dyn Tool> {
    typed_tool::<CreateInput, _>(
        "create_todo",
        "Add something to YOUR OWN todo list — work you have taken on, not something the user is going to do (use create_task for that). Use it when you commit to following up: preparing for a meeting, checking back on a PR, drafting something before a deadline.",
        move |input, _| {
            let state = state.clone();
            async move {
                check_len(&input.title, 1, 500, "title")?;
                check_opt_len(input.details.as_deref(), 0, 4000, "details")?;
                let due_at = input
                    .due_at
                    .as_deref()
                    .map(|d| offset_datetime(d, "dueAt"))
                    .transpose()?;
                let todo = create_todo(
                    &pool(&state)?,
                    NewTodo {
                        title: input.title,
                        details: input.details,
                        priority: input.priority,
                        project_id: input.project_id,
                        due_at,
                    },
                )
                .await
                .map_err(failed)?;
                Ok(json!({
                    "id": todo.id,
                    "title": todo.title,
                    "priority": todo.priority,
                    "status": todo.status,
                }))
            }
            .boxed()
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ListInput {
    #[serde(default)]
    #[schemars(schema_with = "statuses_schema")]
    statuses: Option<Vec<TodoStatus>>,
    #[schemars(with = "Option<String>", extend("format" = "uuid", "pattern" = UUID_PATTERN))]
    project_id: Option<Uuid>,
    /// Only todos due by then (undated ones are always included)
    #[schemars(extend("format" = "date-time"), regex(pattern = DATETIME_PATTERN))]
    due_by: Option<String>,
}

fn list(state: AppState) -> Arc<dyn Tool> {
    typed_tool::<ListInput, _>(
        "list_todos",
        "Your own todo list. Defaults to what is still live (pending, in progress, blocked), most urgent first. Read this at the start of a planning turn so you pick up what you already committed to.",
        move |input, _| {
            let state = state.clone();
            async move {
                let due_by = input
                    .due_by
                    .as_deref()
                    .map(|d| offset_datetime(d, "dueBy"))
                    .transpose()?;
                let todos = list_todos(
                    &pool(&state)?,
                    &ListTodos {
                        statuses: input.statuses,
                        project_id: input.project_id,
                        due_by,
                    },
                )
                .await
                .map_err(failed)?;
                Ok(todos
                    .iter()
                    .map(|t| {
                        json!({
                            "id": t.id,
                            "title": t.title,
                            "status": t.status,
                            "priority": t.priority,
                            "dueAt": t.due_at,
                            "projectId": t.project_id,
                            "noteCount": t.notes.0.len(),
                        })
                    })
                    .collect())
            }
            .boxed()
        },
    )
}

#[derive(Deserialize, JsonSchema)]
struct IdInput {
    #[schemars(with = "UuidString")]
    id: Uuid,
}

fn get(state: AppState) -> Arc<dyn Tool> {
    typed_tool::<IdInput, _>(
        "get_todo",
        "One of your todos in full, including its progress notes.",
        move |input, _| {
            let state = state.clone();
            async move {
                Ok(
                    match get_todo(&pool(&state)?, input.id).await.map_err(failed)? {
                        Some(t) => json!({
                            "id": t.id,
                            "title": t.title,
                            "details": t.details,
                            "status": t.status,
                            "priority": t.priority,
                            "dueAt": t.due_at,
                            "notes": t.notes.0,
                        }),
                        None => no_todo(),
                    },
                )
            }
            .boxed()
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct UpdateInput {
    #[schemars(with = "UuidString")]
    id: Uuid,
    #[serde(default)]
    #[schemars(schema_with = "status_schema")]
    status: Option<TodoStatus>,
    #[serde(default)]
    #[schemars(schema_with = "priority_schema")]
    priority: Option<Priority>,
    #[schemars(length(min = 1, max = 500))]
    title: Option<String>,
    #[schemars(length(max = 4000))]
    details: Option<String>,
    /// When this needs to be done by, as an ISO timestamp
    #[schemars(extend("format" = "date-time"), regex(pattern = DATETIME_PATTERN))]
    due_at: Option<String>,
    /// Appended to the progress log
    #[schemars(length(max = 2000))]
    note: Option<String>,
}

fn update(state: AppState) -> Arc<dyn Tool> {
    typed_tool::<UpdateInput, _>(
        "update_todo",
        "Move one of your todos along: change its status ('in_progress' when you start, 'blocked' when you can't proceed, 'done' when finished, 'wont_do' when you decide against it), adjust its priority or deadline, or append a progress note. Notes accumulate — each call adds one rather than replacing the log.",
        move |input, _| {
            let state = state.clone();
            async move {
                check_opt_len(input.title.as_deref(), 1, 500, "title")?;
                check_opt_len(input.details.as_deref(), 0, 4000, "details")?;
                check_opt_len(input.note.as_deref(), 0, 2000, "note")?;
                let due_at = input
                    .due_at
                    .as_deref()
                    .map(|d| offset_datetime(d, "dueAt"))
                    .transpose()?;
                let patch = TodoPatch {
                    title: input.title,
                    details: input.details.map(Some),
                    status: input.status,
                    priority: input.priority,
                    due_at: due_at.map(Some),
                    note: input.note,
                    ..TodoPatch::default()
                };
                Ok(
                    match update_todo(&pool(&state)?, input.id, patch)
                        .await
                        .map_err(failed)?
                    {
                        Some(t) => {
                            json!({ "id": t.id, "status": t.status, "priority": t.priority })
                        }
                        None => no_todo(),
                    },
                )
            }
            .boxed()
        },
    )
}

fn delete(state: AppState) -> Arc<dyn Tool> {
    typed_tool::<IdInput, _>(
        "delete_todo",
        "Permanently remove one of your todos. Prefer update_todo with status 'wont_do' when you decided against it — that keeps the reasoning.",
        move |input, _| {
            let state = state.clone();
            async move {
                Ok(
                    if delete_todo(&pool(&state)?, input.id)
                        .await
                        .map_err(failed)?
                    {
                        json!({ "id": input.id, "deleted": true })
                    } else {
                        no_todo()
                    },
                )
            }
            .boxed()
        },
    )
}
