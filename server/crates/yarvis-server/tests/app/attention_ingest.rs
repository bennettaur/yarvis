//! Tests for the attention remainder: raising items, categories, the
//! assistant's attention tools, permissions and `/ingest`. Ported from
//! `sidecar/src/attention/raise.test.ts` and the ingest and permission half
//! of `routes.test.ts`.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use yarvis_llm::generate::{Tool, ToolContext};
use yarvis_server::features::attention::category::{stream_category, workspace_category};
use yarvis_server::features::attention::raise::*;
use yarvis_server::features::attention::tools::MAX_RAISES_PER_TURN;
use yarvis_server::features::attention::*;
use yarvis_server::features::chat::tool_family::{AttentionState, ToolDeps, UntrustedReads};

use crate::common::features::Api;

const WORKSPACE_ID: &str = "22222222-2222-4222-8222-222222222222";

fn workspace_id() -> Uuid {
    Uuid::parse_str(WORKSPACE_ID).unwrap()
}

async fn seed_workspace(api: &Api) {
    sqlx::query(
        "INSERT INTO workspaces (id, name, slug, status, root_path)
         VALUES ($1, 'ws', 'ws', 'active', '/tmp/ws')",
    )
    .bind(workspace_id())
    .execute(api.db())
    .await
    .unwrap();
}

async fn pending(api: &Api) -> Vec<AttentionItem> {
    list_attention(
        api.db(),
        &ListAttention {
            status: Some(AttentionStatus::Pending),
            ..ListAttention::default()
        },
    )
    .await
    .unwrap()
}

fn raise(category: AttentionCategory, kind: RaisableKind, title: &str) -> RaiseAttention {
    RaiseAttention::new(category, kind, title)
}

fn keyed(category: AttentionCategory, title: &str, key: &str) -> RaiseAttention {
    RaiseAttention {
        dedupe_key: Some(key.into()),
        ..raise(category, RaisableKind::Action, title)
    }
}

// ---- raiseAttention ----

#[tokio::test]
async fn stores_the_item_with_its_category_and_kind() {
    let api = Api::new().await;
    let item = raise_attention(
        api.db(),
        RaiseAttention {
            body: Some("Add ordering".into()),
            nav_target: Some(nav_target::AttentionNavTarget::Pr {
                owner: "o".into(),
                repo: "r".into(),
                number: 1,
            }),
            ..raise(
                AttentionCategory::Review,
                RaisableKind::Action,
                "Review ready",
            )
        },
    )
    .await
    .unwrap();
    assert_eq!(item.category, AttentionCategory::Review);
    assert_eq!(item.kind, AttentionKind::Action);
    assert_eq!(item.source, AttentionSource::System);
    assert_eq!(item.status, AttentionStatus::Pending);
    assert_eq!(
        item.nav_target,
        Some(json!({ "type": "pr", "owner": "o", "repo": "r", "number": 1 }))
    );
}

#[tokio::test]
async fn updates_the_pending_item_raised_under_the_same_dedupe_key() {
    let api = Api::new().await;
    let message = |body: &str| RaiseAttention {
        body: Some(body.into()),
        dedupe_key: Some("ci:o/r#1".into()),
        ..raise(AttentionCategory::Build, RaisableKind::Message, "CI")
    };
    let first = raise_attention(api.db(), message("running")).await.unwrap();
    let second = raise_attention(api.db(), message("green")).await.unwrap();
    assert_eq!(second.id, first.id);
    let bodies: Vec<_> = pending(&api).await.into_iter().map(|i| i.body).collect();
    assert_eq!(bodies, vec![Some("green".to_string())]);
}

#[tokio::test]
async fn moves_a_re_raised_item_to_its_new_category() {
    let api = Api::new().await;
    raise_attention(api.db(), keyed(AttentionCategory::Build, "x", "k"))
        .await
        .unwrap();
    raise_attention(api.db(), keyed(AttentionCategory::Review, "x", "k"))
        .await
        .unwrap();
    let categories: Vec<_> = pending(&api)
        .await
        .into_iter()
        .map(|i| i.category)
        .collect();
    assert_eq!(categories, vec![AttentionCategory::Review]);
}

#[tokio::test]
async fn follows_a_re_raised_items_risk_level_and_clears_it_when_none_is_given() {
    let api = Api::new().await;
    let at = |risk: Option<RiskLevel>| RaiseAttention {
        risk,
        ..keyed(AttentionCategory::Review, "x", "k")
    };
    let risk = |item: AttentionItem| item.risk;
    assert_eq!(
        risk(
            raise_attention(api.db(), at(Some(RiskLevel::Low)))
                .await
                .unwrap()
        ),
        Some("low".into())
    );
    assert_eq!(
        risk(
            raise_attention(api.db(), at(Some(RiskLevel::High)))
                .await
                .unwrap()
        ),
        Some("high".into())
    );
    assert_eq!(
        risk(raise_attention(api.db(), at(None)).await.unwrap()),
        None
    );
}

#[tokio::test]
async fn keeps_items_without_a_dedupe_key_apart() {
    let api = Api::new().await;
    for title in ["one", "two"] {
        raise_attention(
            api.db(),
            raise(AttentionCategory::General, RaisableKind::Message, title),
        )
        .await
        .unwrap();
    }
    assert_eq!(pending(&api).await.len(), 2);
}

#[tokio::test]
async fn resolves_what_was_raised_under_a_key_and_nothing_else() {
    let api = Api::new().await;
    raise_attention(api.db(), keyed(AttentionCategory::Review, "a", "a"))
        .await
        .unwrap();
    let other = raise_attention(api.db(), keyed(AttentionCategory::Review, "b", "b"))
        .await
        .unwrap();
    resolve_raised_attention(api.db(), "a", AttentionSource::System)
        .await
        .unwrap();
    let ids: Vec<_> = pending(&api).await.into_iter().map(|i| i.id).collect();
    assert_eq!(ids, vec![other.id]);
}

// ---- raise_attention tool ----

fn deps(api: &Api) -> ToolDeps {
    ToolDeps {
        state: api.state.clone(),
        session_id: "chat-1".into(),
        attention: Arc::new(Mutex::new(AttentionState::default())),
        remote_control: false,
        untrusted_reads: Arc::new(UntrustedReads::default()),
        at_the_app: true,
        unattended: false,
        specialist_run: false,
        scheduled_task: None,
    }
}

fn tool_named(deps: &ToolDeps, name: &str) -> Arc<dyn Tool> {
    tools::tools(deps)
        .tools
        .into_iter()
        .find(|t| t.tool.spec().name == name)
        .unwrap()
        .tool
}

fn context() -> ToolContext {
    ToolContext {
        tool_call_id: "test".into(),
        messages: Arc::new(Vec::new()),
        cancel: CancellationToken::new(),
    }
}

#[tokio::test]
async fn raises_an_item_as_the_assistant() {
    let api = Api::new().await;
    let result = tool_named(&deps(&api), "raise_attention")
        .execute(
            json!({
                "category": "slack",
                "kind": "message",
                "title": "Reply waiting",
                "body": "Sam asked about the deploy",
                "dedupeKey": "slack:C1/123",
            }),
            context(),
        )
        .await
        .unwrap();
    let [item] = pending(&api).await.try_into().unwrap();
    assert_eq!(result, json!({ "id": item.id }));
    // The title is the app's; the model's heading leads the body.
    assert_eq!(item.source, AttentionSource::ChatAgent);
    assert_eq!(item.category, AttentionCategory::Slack);
    assert_eq!(item.kind, AttentionKind::Message);
    assert_eq!(item.title, "Note from Yarvis");
    assert_eq!(
        item.body.as_deref(),
        Some("Reply waiting\nSam asked about the deploy")
    );
}

#[tokio::test]
async fn stops_raising_after_the_per_turn_cap() {
    let api = Api::new().await;
    let tool = tool_named(&deps(&api), "raise_attention");
    let call = |n: u32| {
        tool.execute(
            json!({ "category": "general", "kind": "action", "title": format!("item {n}") }),
            context(),
        )
    };
    for n in 0..MAX_RAISES_PER_TURN {
        call(n).await.unwrap();
    }
    assert!(call(99).await.unwrap().get("error").is_some());
    assert_eq!(pending(&api).await.len(), MAX_RAISES_PER_TURN as usize);
}

#[tokio::test]
async fn cant_rewrite_an_item_the_app_raised_under_the_same_key() {
    let api = Api::new().await;
    let own = raise_attention(
        api.db(),
        keyed(AttentionCategory::Review, "Review ready", "pr:o/r#1"),
    )
    .await
    .unwrap();
    tool_named(&deps(&api), "raise_attention")
        .execute(
            json!({ "category": "review", "kind": "action", "title": "Something else", "dedupeKey": "pr:o/r#1" }),
            context(),
        )
        .await
        .unwrap();
    let items = pending(&api).await;
    assert_eq!(items.len(), 2);
    let kept = items.iter().find(|i| i.id == own.id).unwrap();
    assert_eq!(kept.title, "Review ready");
}

#[tokio::test]
async fn refuses_a_category_that_doesnt_exist_and_a_malformed_target() {
    let api = Api::new().await;
    let tool = tool_named(&deps(&api), "raise_attention");
    for input in [
        json!({ "category": "urgent", "kind": "action", "title": "x" }),
        json!({
            "category": "review",
            "kind": "action",
            "title": "x",
            "navTarget": { "type": "workspace", "workspaceId": "not-a-uuid" },
        }),
    ] {
        assert!(
            tool.execute(input.clone(), context()).await.is_err(),
            "{input}"
        );
    }
    assert!(pending(&api).await.is_empty());
}

#[tokio::test]
async fn request_attention_records_the_reason_for_the_turn() {
    let api = Api::new().await;
    let deps = deps(&api);
    let result = tool_named(&deps, "request_attention")
        .execute(json!({ "reason": "Build finished" }), context())
        .await
        .unwrap();
    assert_eq!(result, json!({ "acknowledged": true }));
    let state = deps.attention.lock().unwrap();
    assert!(state.requested);
    assert_eq!(state.reason.as_deref(), Some("Build finished"));
}

/// The fixture without `$schema`, which the port leaves out of every tool
/// schema.
fn fixture(family: &str) -> Value {
    let path = format!(
        "{}/tests/fixtures/tool_schemas/{family}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let mut value: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for tool in value.as_object_mut().unwrap().values_mut() {
        tool["inputSchema"]
            .as_object_mut()
            .unwrap()
            .remove("$schema");
    }
    value
}

/// A family's tools in the fixture's shape.
pub fn family_schemas(family: &yarvis_server::features::chat::tool_family::ToolFamily) -> Value {
    family
        .tools
        .iter()
        .map(|t| {
            let spec = t.tool.spec();
            (
                spec.name.clone(),
                json!({ "description": spec.description, "inputSchema": spec.input_schema }),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

#[tokio::test]
async fn the_tool_schemas_match_the_sidecars() {
    let api = Api::new().await;
    assert_eq!(
        family_schemas(&tools::tools(&deps(&api))),
        fixture("attention")
    );
    assert_eq!(
        family_schemas(&yarvis_server::features::questions::tools::tools(&deps(
            &api
        ))),
        fixture("questions")
    );
}

// ---- categories from work streams ----

async fn create_stream(api: &Api, title: &str, category: Option<&str>) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO work_streams (title, category) VALUES ($1, $2::attention_category) RETURNING id",
    )
    .bind(title)
    .bind(category)
    .fetch_one(api.db())
    .await
    .unwrap()
}

/// As `linkToStream` stores a workspace link.
async fn link_workspace(api: &Api, stream: Uuid) {
    sqlx::query(
        "INSERT INTO work_stream_links (stream_id, kind, ref_key, ref)
         VALUES ($1, 'workspace', $2, $3)",
    )
    .bind(stream)
    .bind(json!(["workspace", WORKSPACE_ID]).to_string())
    .bind(json!({ "kind": "workspace", "workspaceId": WORKSPACE_ID }))
    .execute(api.db())
    .await
    .unwrap();
}

#[tokio::test]
async fn gives_a_workspaces_sessions_build_when_no_stream_says_otherwise() {
    let api = Api::new().await;
    seed_workspace(&api).await;
    assert_eq!(
        workspace_category(api.db(), Some(workspace_id()))
            .await
            .unwrap(),
        AttentionCategory::Build
    );
    assert_eq!(
        workspace_category(api.db(), None).await.unwrap(),
        AttentionCategory::Build
    );
}

#[tokio::test]
async fn gives_a_workspaces_sessions_its_open_streams_category() {
    let api = Api::new().await;
    seed_workspace(&api).await;
    let stream = create_stream(&api, "Review Sam's PR", Some("review")).await;
    link_workspace(&api, stream).await;
    assert_eq!(
        workspace_category(api.db(), Some(workspace_id()))
            .await
            .unwrap(),
        AttentionCategory::Review
    );

    sqlx::query("UPDATE work_streams SET status = 'done' WHERE id = $1")
        .bind(stream)
        .execute(api.db())
        .await
        .unwrap();
    assert_eq!(
        workspace_category(api.db(), Some(workspace_id()))
            .await
            .unwrap(),
        AttentionCategory::Build
    );
}

#[tokio::test]
async fn reads_none_for_a_stream_with_no_category_or_none_at_all() {
    let api = Api::new().await;
    let stream = create_stream(&api, "Untagged", None).await;
    assert_eq!(stream_category(api.db(), Some(stream)).await.unwrap(), None);
    assert_eq!(stream_category(api.db(), None).await.unwrap(), None);
    let tagged = create_stream(&api, "Answer Sam", Some("slack")).await;
    assert_eq!(
        stream_category(api.db(), Some(tagged)).await.unwrap(),
        Some(AttentionCategory::Slack)
    );
}
