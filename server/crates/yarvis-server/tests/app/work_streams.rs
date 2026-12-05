//! Tests for work streams. Ported from `sidecar/src/workStreams/*.test.ts`,
//! one submodule per file.

mod quick_task;
mod routes;
mod service;
mod ship;
mod watches;

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use yarvis_llm::generate::{Tool, ToolContext};
use yarvis_server::features::chat::tool_family::{ToolDeps, ToolFamily};
use yarvis_server::features::work_streams::ship::PrStateCheck;
use yarvis_server::features::work_streams::tools::tools_with;
use yarvis_server::features::work_streams::types::{PrProvider, WorkStreamLinkRef};

use crate::common::features::Api;

const PR_URL: &str = "https://github.com/acme/api/pull/12";

fn pr() -> WorkStreamLinkRef {
    WorkStreamLinkRef::Pr {
        provider: PrProvider::Github,
        url: PR_URL.into(),
    }
}

fn pr_json() -> Value {
    json!({ "kind": "pr", "provider": "github", "url": PR_URL })
}

/// The chat's tools, or a pass's with `unattended`. No PR check unless given.
fn family(api: &Api, unattended: bool) -> ToolFamily {
    tools_with(api.state.clone(), unattended, None)
}

fn family_checking(api: &Api, unattended: bool, check: PrStateCheck) -> ToolFamily {
    tools_with(api.state.clone(), unattended, Some(check))
}

fn named(family: &ToolFamily, name: &str) -> Arc<dyn Tool> {
    family
        .tools
        .iter()
        .find(|t| t.tool.spec().name == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
        .tool
        .clone()
}

fn context() -> ToolContext {
    ToolContext {
        tool_call_id: "test".into(),
        messages: Arc::new(Vec::new()),
        cancel: tokio_util::sync::CancellationToken::new(),
    }
}

async fn call(family: &ToolFamily, name: &str, input: Value) -> Value {
    named(family, name)
        .execute(input, context())
        .await
        .unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Whether the tool's input check refuses `input` before it runs.
async fn refuses_input(family: &ToolFamily, name: &str, input: Value) -> bool {
    named(family, name).execute(input, context()).await.is_err()
}

fn id_of(value: &Value) -> Uuid {
    value["id"].as_str().unwrap().parse().unwrap()
}

fn fixture(name: &str) -> Value {
    let path = format!(
        "{}/tests/fixtures/tool_schemas/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn assert_matches_fixture(family: &ToolFamily, name: &str) {
    let expected = fixture(name);
    let mut names: Vec<String> = family
        .tools
        .iter()
        .map(|t| t.tool.spec().name.clone())
        .collect();
    names.sort();
    let mut want: Vec<String> = expected.as_object().unwrap().keys().cloned().collect();
    want.sort();
    assert_eq!(names, want, "{name}: tool names");
    for tool in &family.tools {
        let spec = tool.tool.spec();
        let want = &expected[&spec.name];
        assert_eq!(
            spec.description.as_deref(),
            want["description"].as_str(),
            "{name}: {}",
            spec.name
        );
        for (prop, schema) in want["inputSchema"]["properties"]
            .as_object()
            .into_iter()
            .flatten()
        {
            assert_eq!(
                &spec.input_schema["properties"][prop], schema,
                "{name}: {}.{prop}",
                spec.name
            );
        }
        assert_eq!(
            &spec.input_schema, &want["inputSchema"],
            "{name}: {}",
            spec.name
        );
    }
}

#[tokio::test]
async fn schemas_match_the_sidecars() {
    let api = Api::without_db().await;
    let deps = ToolDeps::for_metadata(&api.state);
    assert_matches_fixture(
        &yarvis_server::features::work_streams::tools::tools(&deps),
        "workStreams",
    );
    let unattended = ToolDeps {
        unattended: true,
        ..ToolDeps::for_metadata(&api.state)
    };
    assert_matches_fixture(
        &yarvis_server::features::work_streams::tools::tools(&unattended),
        "workStreams.unattended",
    );
}
