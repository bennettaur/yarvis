//! The tools an agent uses to write down how a pull request's code fits
//! together while it reads, and to read that back. They sit beside the
//! reading tools in `code_tools`, over a `CodeGraph` the caller keeps for the
//! run.
//!
//! Ported from the graph half of `sidecar/src/pr/codeTools.ts`.

use std::sync::{Arc, Mutex};

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use yarvis_llm::generate::{Tool, ToolError};
use yarvis_llm::schema::typed_tool;

use super::graph::{CodeGraph, GraphEdge, GraphNode};

/// The graph one agent run builds. Shared with the caller, which reads it
/// once the run ends.
pub type SharedGraph = Arc<Mutex<CodeGraph>>;

pub fn build_graph_tools(graph: SharedGraph) -> Vec<Arc<dyn Tool>> {
    vec![
        record_node(graph.clone()),
        record_edge(graph.clone()),
        query_graph(graph),
    ]
}

/// JavaScript's largest safe integer, the bound zod gave `int()`.
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecordNodeInput {
    /// Stable identifier, e.g. 'POST /api/orders'
    #[schemars(length(min = 1, max = 200))]
    id: String,
    /// endpoint, function, table, component, …
    #[schemars(length(min = 1, max = 60))]
    kind: String,
    #[schemars(length(max = 1024))]
    file: Option<String>,
    /// First line of the code
    #[schemars(range(min = 1, max = 9_007_199_254_740_991_i64))]
    line: Option<i64>,
    /// Last line, for code that spans several, such as a function
    #[schemars(range(min = 1, max = 9_007_199_254_740_991_i64))]
    end_line: Option<i64>,
    /// One sentence on what it does
    #[schemars(length(max = 500))]
    summary: Option<String>,
    /// True when this pull request changes it
    changed: Option<bool>,
}

/// The schema isn't enforced when a call is parsed, so lengths and ranges
/// are checked here.
fn check_len(value: &str, field: &str, min: usize, max: usize) -> Result<(), ToolError> {
    let len = value.encode_utf16().count();
    if len < min || len > max {
        return Err(ToolError::InvalidInput(format!(
            "{field} must be {min} to {max} characters"
        )));
    }
    Ok(())
}

fn check_line(value: Option<i64>, field: &str) -> Result<(), ToolError> {
    match value {
        Some(v) if !(1..=MAX_SAFE_INTEGER).contains(&v) => Err(ToolError::InvalidInput(format!(
            "{field} must be a positive line number"
        ))),
        _ => Ok(()),
    }
}

fn record_node(graph: SharedGraph) -> Arc<dyn Tool> {
    typed_tool(
        "record_node",
        "Write down a piece of code that matters to this review — an endpoint, a function, a table, a component. Give it a stable id you can refer to from record_edge. Record what you find as you go rather than holding it all in your head.",
        move |input: RecordNodeInput, _| {
            let graph = graph.clone();
            Box::pin(async move {
                check_len(&input.id, "id", 1, 200)?;
                check_len(&input.kind, "kind", 1, 60)?;
                if let Some(file) = &input.file {
                    check_len(file, "file", 0, 1024)?;
                }
                if let Some(summary) = &input.summary {
                    check_len(summary, "summary", 0, 500)?;
                }
                check_line(input.line, "line")?;
                check_line(input.end_line, "endLine")?;
                let node = graph.lock().unwrap().add_node(GraphNode {
                    id: input.id,
                    kind: input.kind,
                    file: input.file,
                    line: input.line,
                    end_line: input.end_line,
                    summary: input.summary,
                    changed: input.changed,
                });
                Ok(json!(node))
            })
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RecordEdgeInput {
    #[schemars(length(min = 1, max = 200))]
    from: String,
    #[schemars(length(min = 1, max = 200))]
    to: String,
    /// calls, imports, reads, writes, renders, …
    #[schemars(length(min = 1, max = 60))]
    kind: String,
}

fn record_edge(graph: SharedGraph) -> Arc<dyn Tool> {
    typed_tool(
        "record_edge",
        "Write down how two recorded pieces of code relate — which calls which, which writes which table. These are what let a review be ordered from the outside in.",
        move |input: RecordEdgeInput, _| {
            let graph = graph.clone();
            Box::pin(async move {
                check_len(&input.from, "from", 1, 200)?;
                check_len(&input.to, "to", 1, 200)?;
                check_len(&input.kind, "kind", 1, 60)?;
                let added = graph
                    .lock()
                    .unwrap()
                    .add_edge(GraphEdge::new(input.from, input.to, input.kind));
                Ok(match added {
                    Some(edge) => json!(edge),
                    None => json!({
                        "skipped": "already recorded, or an edge from a node to itself"
                    }),
                })
            })
        },
    )
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct QueryGraphInput {
    #[schemars(length(max = 200))]
    id: Option<String>,
}

fn query_graph(graph: SharedGraph) -> Arc<dyn Tool> {
    typed_tool(
        "query_graph",
        "Read back what you have recorded. Without an id, returns the entry points — the nodes nothing else points at, which are where a review should start. With an id, returns that node and everything it connects to.",
        move |input: QueryGraphInput, _| {
            let graph = graph.clone();
            Box::pin(async move {
                if let Some(id) = &input.id {
                    check_len(id, "id", 0, 200)?;
                }
                let graph = graph.lock().unwrap();
                // An empty id reads as no id, as it did in the sidecar.
                let Some(id) = input.id.filter(|id| !id.is_empty()) else {
                    return Ok(json!({
                        "entryPoints": graph.entry_points(),
                        "nodeCount": graph.nodes().len(),
                        "edgeCount": graph.edges().len(),
                    }));
                };
                let Some(node) = graph.node(&id) else {
                    return Ok(json!({ "error": format!("no node recorded with id {id}") }));
                };
                let mut answer = json!({ "node": node });
                if let (Value::Object(answer), Value::Object(edges)) =
                    (&mut answer, json!(graph.edges_for(&id)))
                {
                    answer.extend(edges);
                }
                Ok(answer)
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use tokio_util::sync::CancellationToken;
    use yarvis_llm::generate::ToolContext;

    use super::*;

    fn context() -> ToolContext {
        ToolContext {
            tool_call_id: "call".into(),
            messages: Arc::new(Vec::new()),
            cancel: CancellationToken::new(),
        }
    }

    async fn run(tools: &[Arc<dyn Tool>], name: &str, input: Value) -> Result<Value, ToolError> {
        let tool = tools.iter().find(|t| t.spec().name == name).unwrap();
        tool.execute(input, context()).await
    }

    #[tokio::test]
    async fn records_nodes_and_edges_and_reads_them_back() {
        let graph = SharedGraph::default();
        let tools = build_graph_tools(graph.clone());
        run(
            &tools,
            "record_node",
            json!({ "id": "POST /orders", "kind": "endpoint", "file": "./src/routes.ts", "line": 4 }),
        )
        .await
        .unwrap();
        run(
            &tools,
            "record_node",
            json!({ "id": "saveOrder", "kind": "function" }),
        )
        .await
        .unwrap();
        let edge = run(
            &tools,
            "record_edge",
            json!({ "from": "POST /orders", "to": "saveOrder", "kind": "calls" }),
        )
        .await
        .unwrap();
        assert_eq!(
            edge,
            json!({ "from": "POST /orders", "to": "saveOrder", "kind": "calls" })
        );
        let again = run(
            &tools,
            "record_edge",
            json!({ "from": "POST /orders", "to": "saveOrder", "kind": "calls" }),
        )
        .await
        .unwrap();
        assert!(again.get("skipped").is_some());

        let overview = run(&tools, "query_graph", json!({})).await.unwrap();
        assert_eq!(overview["nodeCount"], 2);
        assert_eq!(overview["edgeCount"], 1);
        assert_eq!(overview["entryPoints"][0]["id"], "POST /orders");
        assert_eq!(overview["entryPoints"][0]["file"], "src/routes.ts");

        let one = run(&tools, "query_graph", json!({ "id": "saveOrder" }))
            .await
            .unwrap();
        assert_eq!(one["node"]["kind"], "function");
        assert_eq!(one["incoming"][0]["from"], "POST /orders");

        let missing = run(&tools, "query_graph", json!({ "id": "nope" }))
            .await
            .unwrap();
        assert_eq!(missing["error"], "no node recorded with id nope");
        assert_eq!(graph.lock().unwrap().nodes().len(), 2);
    }

    #[tokio::test]
    async fn refuses_input_outside_the_schemas_bounds() {
        let tools = build_graph_tools(SharedGraph::default());
        for (name, input) in [
            ("record_node", json!({ "id": "", "kind": "function" })),
            (
                "record_node",
                json!({ "id": "a", "kind": "function", "line": 0 }),
            ),
            (
                "record_node",
                json!({ "id": "a", "kind": "function", "other": 1 }),
            ),
            (
                "record_edge",
                json!({ "from": "a", "to": "b", "kind": "x".repeat(61) }),
            ),
            ("query_graph", json!({ "id": "x".repeat(201) })),
        ] {
            assert!(
                matches!(
                    run(&tools, name, input.clone()).await,
                    Err(ToolError::InvalidInput(_))
                ),
                "{name} {input}"
            );
        }
    }
}
