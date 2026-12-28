//! Tests for the attention remainder: raising items, categories, the
//! assistant's attention tools, permissions and `/ingest`.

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
        web: Default::default(),
        feeder_repos: Arc::default(),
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

// ---- /ingest ----

mod ingest {
    use std::time::Duration;

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use hmac::{Hmac, KeyInit, Mac};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use sha2::Sha256;
    use tokio::task::JoinHandle;
    use tower::ServiceExt;
    use yarvis_server::features::session_router;

    use crate::common::features::Api;

    const WORKSPACE_ID: &str = "11111111-1111-1111-1111-111111111111";

    fn session_key() -> String {
        format!("ws:{WORKSPACE_ID}/t1/p1")
    }

    /// The token the core puts in a PTY's environment for `key`.
    fn token_for(key: &str, signing_key: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(signing_key.as_bytes()).unwrap();
        mac.update(format!("session:{key}").as_bytes());
        mac.finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    async fn seed_workspace(api: &Api, name: &str) {
        sqlx::query(
            "INSERT INTO workspaces (id, name, slug, status, root_path)
             VALUES ($1::uuid, $2, $2, 'active', '/tmp/ws')",
        )
        .bind(WORKSPACE_ID)
        .bind(name)
        .execute(api.db())
        .await
        .unwrap();
    }

    type Headers = Vec<(String, String)>;

    fn ingest_auth(api: &Api) -> Headers {
        vec![(
            "authorization".into(),
            format!("Bearer {}", api.state.session_tokens.attention),
        )]
    }

    /// What a permission hook in `key`'s terminal sends.
    fn permission_auth_for(api: &Api, key: &str) -> Headers {
        let mut headers = ingest_auth(api);
        headers.push(("x-yarvis-workspace-id".into(), WORKSPACE_ID.into()));
        headers.push(("x-yarvis-session-key".into(), key.into()));
        headers.push((
            "x-yarvis-session-token".into(),
            token_for(key, &api.state.session_tokens.signing_key),
        ));
        headers
    }

    fn permission_auth(api: &Api) -> Headers {
        permission_auth_for(api, &session_key())
    }

    /// A request to the session listener's routes.
    fn post(
        api: &Api,
        path: &str,
        headers: &Headers,
        body: &Value,
    ) -> impl Future<Output = (StatusCode, String)> + Send + 'static {
        let mut request = Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let request = request.body(Body::from(body.to_string())).unwrap();
        let router = session_router(&api.state).with_state(api.state.clone());
        async move {
            let response = router.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            (status, String::from_utf8(bytes.to_vec()).unwrap())
        }
    }

    async fn raise(api: &Api, body: Value) -> StatusCode {
        post(api, "/ingest/attention", &ingest_auth(api), &body)
            .await
            .0
    }

    async fn pending_items(api: &Api) -> Vec<Value> {
        let (_, rows) = api.get("/api/attention?status=pending").await;
        rows.as_array().unwrap().clone()
    }

    async fn pending_kinds(api: &Api) -> Vec<String> {
        let mut kinds: Vec<String> = pending_items(api)
            .await
            .iter()
            .map(|i| i["kind"].as_str().unwrap().to_string())
            .collect();
        kinds.sort();
        kinds
    }

    #[tokio::test]
    async fn creates_an_item_with_the_scoped_attention_token_and_titles_it_from_the_workspace() {
        let api = Api::new().await;
        seed_workspace(&api, "Fix the API").await;
        let status = raise(
            &api,
            json!({ "workspaceId": WORKSPACE_ID, "sessionKey": format!("ws-claude:{WORKSPACE_ID}"), "kind": "permission" }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let rows = pending_items(&api).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["title"], "Fix the API");
        assert_eq!(rows[0]["kind"], "permission");
    }

    #[tokio::test]
    async fn files_a_sessions_item_under_its_workspaces_work_stream_else_build() {
        let api = Api::new().await;
        seed_workspace(&api, "Review Sam's PR").await;
        let ingest = |key: String| {
            raise(
                &api,
                json!({ "workspaceId": WORKSPACE_ID, "sessionKey": key, "kind": "idle" }),
            )
        };

        ingest(format!("ws-claude:{WORKSPACE_ID}")).await;
        let stream: uuid::Uuid = sqlx::query_scalar(
            "INSERT INTO work_streams (title, category) VALUES ('Review', 'review') RETURNING id",
        )
        .fetch_one(api.db())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO work_stream_links (stream_id, kind, ref_key, ref) VALUES ($1, 'workspace', $2, $3)",
        )
        .bind(stream)
        .bind(json!(["workspace", WORKSPACE_ID]).to_string())
        .bind(json!({ "kind": "workspace", "workspaceId": WORKSPACE_ID }))
        .execute(api.db())
        .await
        .unwrap();
        ingest(format!("ws:{WORKSPACE_ID}/t2/p1")).await;

        let by_key: std::collections::HashMap<String, String> = pending_items(&api)
            .await
            .iter()
            .map(|r| {
                (
                    r["sessionKey"].as_str().unwrap().into(),
                    r["category"].as_str().unwrap().into(),
                )
            })
            .collect();
        assert_eq!(by_key[&format!("ws-claude:{WORKSPACE_ID}")], "build");
        assert_eq!(by_key[&format!("ws:{WORKSPACE_ID}/t2/p1")], "review");
    }

    #[tokio::test]
    async fn rejects_the_ingest_endpoint_without_the_attention_token() {
        let api = Api::new().await;
        let body =
            json!({ "workspaceId": WORKSPACE_ID, "sessionKey": "ws-claude:x", "kind": "idle" });
        let (no_auth, _) = post(&api, "/ingest/attention", &vec![], &body).await;
        assert_eq!(no_auth, StatusCode::UNAUTHORIZED);
        // A device token must not be accepted here: that's the point of the scope.
        let device = vec![("authorization".to_string(), format!("Bearer {}", api.token))];
        let (wrong, _) = post(&api, "/ingest/attention", &device, &body).await;
        assert_eq!(wrong, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn an_item_names_only_a_workspace_its_terminal_belongs_to() {
        let api = Api::new().await;
        let other = uuid::Uuid::new_v4();
        for key in [
            format!("ws-claude:{other}"),
            format!("ws:{other}/t1/p1"),
            "plain".into(),
        ] {
            let body = json!({ "workspaceId": WORKSPACE_ID, "sessionKey": key, "kind": "idle" });
            assert_eq!(raise(&api, body).await, StatusCode::FORBIDDEN, "{key}");
        }
        assert!(pending_items(&api).await.is_empty());
        seed_workspace(&api, "WS").await;
        let body = json!({
            "workspaceId": WORKSPACE_ID,
            "sessionKey": format!("ws-claude:{WORKSPACE_ID}"),
            "kind": "idle",
        });
        assert_eq!(raise(&api, body).await, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn never_lets_the_ingest_token_reach_the_read_and_mutate_routes() {
        let api = Api::new().await;
        let token = api.state.session_tokens.attention.clone();
        assert_eq!(
            api.call_as(Some(&token), "GET", "/api/attention", None)
                .await
                .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            api.call_as(
                Some(&token),
                "POST",
                "/api/attention/clear",
                Some(json!({ "workspaceId": WORKSPACE_ID, "status": "read" }))
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            api.call_as(
                Some(&token),
                "PATCH",
                &format!("/api/attention/{WORKSPACE_ID}"),
                Some(json!({ "status": "read" }))
            )
            .await
            .0,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn rejects_a_workspace_id_that_isnt_a_uuid_rather_than_failing_at_the_database() {
        let api = Api::new().await;
        let status = raise(
            &api,
            json!({ "workspaceId": "not-a-uuid", "sessionKey": "ws:x/t1/p1", "kind": "idle" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn points_an_item_at_the_terminal_session_that_raised_it() {
        let api = Api::new().await;
        seed_workspace(&api, "Fix the API").await;
        let key = format!("ws:{WORKSPACE_ID}/t2/p1");
        raise(
            &api,
            json!({ "workspaceId": WORKSPACE_ID, "sessionKey": key, "kind": "permission" }),
        )
        .await;
        let rows = pending_items(&api).await;
        assert_eq!(rows[0]["sessionKey"], key.as_str());
        assert_eq!(
            rows[0]["navTarget"],
            json!({ "type": "terminal", "sessionKey": key, "workspaceId": WORKSPACE_ID })
        );
    }

    #[tokio::test]
    async fn accepts_a_session_outside_any_workspace() {
        let api = Api::new().await;
        let status = raise(
            &api,
            json!({ "sessionKey": "tab:terminal/t1/p1", "kind": "idle" }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let rows = pending_items(&api).await;
        assert_eq!(rows[0]["workspaceId"], Value::Null);
        assert_eq!(
            rows[0]["navTarget"],
            json!({ "type": "terminal", "sessionKey": "tab:terminal/t1/p1" })
        );
    }

    #[tokio::test]
    async fn answers_503_while_the_database_is_down() {
        let api = Api::without_db().await;
        let status = raise(
            &api,
            json!({ "sessionKey": "tab:terminal/t1/p1", "kind": "idle" }),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    // ---- permission requests ----

    fn hook_input() -> Value {
        json!({
            "session_id": "s1",
            "cwd": "/nonexistent/for/test",
            "tool_name": "Bash",
            "tool_input": { "command": "rm -rf build", "description": "Clean the build output" },
        })
    }

    async fn waiting_requests(api: &Api) -> Vec<Value> {
        let (_, rows) = api
            .get(&format!(
                "/api/attention/permissions?sessionKey={}",
                session_key()
            ))
            .await;
        rows.as_array().unwrap().clone()
    }

    struct Asked {
        response: JoinHandle<(StatusCode, String)>,
        id: String,
    }

    /// Starts a hook's request, then waits until the app can see it.
    async fn ask(api: &Api, input: Value) -> Asked {
        let before = waiting_requests(api).await.len();
        let response = tokio::spawn(post(
            api,
            "/ingest/permission",
            &permission_auth(api),
            &input,
        ));
        for _ in 0..400 {
            let waiting = waiting_requests(api).await;
            if waiting.len() > before {
                let id = waiting.last().unwrap()["id"].as_str().unwrap().to_string();
                return Asked { response, id };
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the request never became visible");
    }

    /// The item is raised beside the request rather than before it.
    async fn until_item_raised(api: &Api) {
        for _ in 0..400 {
            if !pending_items(api).await.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn decide(api: &Api, id: &str, decision: Value) -> StatusCode {
        api.call(
            "POST",
            &format!("/api/attention/permissions/{id}"),
            Some(decision),
        )
        .await
        .0
    }

    fn reply_json(reply: &(StatusCode, String)) -> Value {
        serde_json::from_str(&reply.1).unwrap()
    }

    #[tokio::test]
    async fn shows_what_is_being_asked_and_answers_the_hook_with_an_approval() {
        let api = Api::new().await;
        seed_workspace(&api, "Fix the API").await;
        let asked = ask(&api, hook_input()).await;

        let (_, all) = api.get("/api/attention/permissions").await;
        assert_eq!(all[0]["toolName"], "Bash");
        assert_eq!(all[0]["toolInput"], hook_input()["tool_input"]);
        assert_eq!(all[0]["workspaceName"], "Fix the API");
        assert_eq!(all[0]["purpose"], Value::Null);

        until_item_raised(&api).await;
        let items = pending_items(&api).await;
        assert_eq!(items[0]["kind"], "permission");
        assert_eq!(items[0]["title"], "Fix the API");
        assert_eq!(items[0]["body"], "Bash: rm -rf build");

        assert_eq!(
            decide(&api, &asked.id, json!({ "behavior": "allow" })).await,
            StatusCode::OK
        );
        let reply = asked.response.await.unwrap();
        assert_eq!(
            reply_json(&reply),
            json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": { "behavior": "allow" } } })
        );
        assert!(pending_items(&api).await.is_empty());
    }

    #[tokio::test]
    async fn shows_the_purpose_a_call_to_a_yarvis_tool_gives() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(
            &api,
            json!({
                "session_id": "s1",
                "cwd": "/nonexistent/for/test",
                "tool_name": "mcp__yarvis__link_pull_request",
                "tool_input": { "repo": "yarvis", "number": 12, "purpose": "Show the new PR in Yarvis" },
            }),
        )
        .await;
        let waiting = waiting_requests(&api).await;
        assert_eq!(waiting[0]["purpose"], "Show the new PR in Yarvis");
        decide(&api, &asked.id, json!({ "behavior": "deny" })).await;
        asked.response.await.unwrap();
    }

    #[tokio::test]
    async fn passes_a_denials_message_on_to_claude() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(&api, hook_input()).await;
        decide(
            &api,
            &asked.id,
            json!({ "behavior": "deny", "message": "Use the clean script instead" }),
        )
        .await;
        assert_eq!(
            reply_json(&asked.response.await.unwrap()),
            json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": { "behavior": "deny", "message": "Use the clean script instead" } } })
        );
    }

    fn question_input() -> Value {
        let mut input = hook_input();
        input["tool_name"] = json!("AskUserQuestion");
        input["tool_input"] = json!({
            "questions": [
                { "question": "Which database?", "header": "Database", "options": [{ "label": "Postgres" }, { "label": "SQLite" }], "multiSelect": false },
                { "question": "Anything else?", "options": [{ "label": "No" }, { "label": "Yes" }] },
            ],
        });
        input
    }

    fn answers() -> Value {
        json!({ "Which database?": "Postgres", "Anything else?": "Keep it local" })
    }

    #[tokio::test]
    async fn shows_the_first_question_as_the_items_summary() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let _asked = ask(&api, question_input()).await;
        until_item_raised(&api).await;
        assert_eq!(
            pending_items(&api).await[0]["body"],
            "AskUserQuestion: Which database?"
        );
    }

    #[tokio::test]
    async fn answers_the_hook_with_the_questions_and_the_users_answers() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(&api, question_input()).await;
        assert_eq!(
            decide(
                &api,
                &asked.id,
                json!({ "behavior": "answer", "answers": answers() })
            )
            .await,
            StatusCode::OK
        );
        let mut updated = question_input()["tool_input"].clone();
        updated["answers"] = answers();
        assert_eq!(
            reply_json(&asked.response.await.unwrap()),
            json!({ "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": { "behavior": "allow", "updatedInput": updated } } })
        );
        assert!(pending_items(&api).await.is_empty());
    }

    #[tokio::test]
    async fn clears_the_idle_item_claude_code_raised_while_the_question_waited() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(&api, question_input()).await;
        until_item_raised(&api).await;
        raise(
            &api,
            json!({ "workspaceId": WORKSPACE_ID, "sessionKey": session_key(), "kind": "idle" }),
        )
        .await;
        assert_eq!(pending_kinds(&api).await, vec!["idle", "permission"]);

        decide(
            &api,
            &asked.id,
            json!({ "behavior": "answer", "answers": answers() }),
        )
        .await;
        asked.response.await.unwrap();
        assert!(pending_items(&api).await.is_empty());
    }

    #[tokio::test]
    async fn answers_a_question_longer_than_a_typical_one() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let question = format!("Does this plan look right?\n{}", "- a step\n".repeat(200));
        let mut input = question_input();
        input["tool_input"] = json!({ "questions": [{ "question": question, "options": [{ "label": "Yes" }, { "label": "No" }] }] });
        let asked = ask(&api, input).await;
        let status = decide(
            &api,
            &asked.id,
            json!({ "behavior": "answer", "answers": { question.clone(): "Yes" } }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let reply = reply_json(&asked.response.await.unwrap());
        assert_eq!(
            reply["hookSpecificOutput"]["decision"]["updatedInput"]["answers"],
            json!({ question: "Yes" })
        );
    }

    #[tokio::test]
    async fn refuses_answers_that_dont_cover_exactly_the_prompts_questions() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(&api, question_input()).await;
        let missing = json!({ "Which database?": "Postgres" });
        let mut extra = answers();
        extra["Something else?"] = json!("x");
        for answers in [missing, extra] {
            assert_eq!(
                decide(
                    &api,
                    &asked.id,
                    json!({ "behavior": "answer", "answers": answers })
                )
                .await,
                StatusCode::BAD_REQUEST
            );
        }
        assert_eq!(waiting_requests(&api).await.len(), 1);
    }

    #[tokio::test]
    async fn refuses_answers_for_a_prompt_that_isnt_a_question() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(&api, hook_input()).await;
        let status = decide(
            &api,
            &asked.id,
            json!({ "behavior": "answer", "answers": { "rm -rf build": "yes" } }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn reports_an_answer_to_a_prompt_thats_gone() {
        let api = Api::new().await;
        let id = uuid::Uuid::new_v4().to_string();
        let status = decide(
            &api,
            &id,
            json!({ "behavior": "answer", "answers": answers() }),
        )
        .await;
        assert_eq!(status, StatusCode::GONE);
    }

    // ---- settled in the terminal ----

    async fn settle(api: &Api, body: Value, headers: &Headers) -> StatusCode {
        post(api, "/ingest/permission/settled", headers, &body)
            .await
            .0
    }

    #[tokio::test]
    async fn drops_the_request_for_a_call_that_ran_and_clears_its_item() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(&api, hook_input()).await;
        until_item_raised(&api).await;
        let status = settle(
            &api,
            json!({ "hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_input": hook_input()["tool_input"] }),
            &permission_auth(&api),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(asked.response.await.unwrap().0, StatusCode::NO_CONTENT);
        assert!(waiting_requests(&api).await.is_empty());
        assert!(pending_items(&api).await.is_empty());
    }

    #[tokio::test]
    async fn keeps_a_request_whose_call_hasnt_run() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let _asked = ask(&api, hook_input()).await;
        settle(
            &api,
            json!({ "hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_input": { "command": "bun test" } }),
            &permission_auth(&api),
        )
        .await;
        assert_eq!(waiting_requests(&api).await.len(), 1);
    }

    #[tokio::test]
    async fn matches_a_question_that_ran_with_its_answers_added() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let tool_input =
            json!({ "questions": [{ "question": "Which?", "options": [{ "label": "A" }] }] });
        let mut input = hook_input();
        input["tool_name"] = json!("AskUserQuestion");
        input["tool_input"] = tool_input.clone();
        let _asked = ask(&api, input).await;
        let mut ran = tool_input;
        ran["answers"] = json!({ "Which?": "A" });
        settle(
            &api,
            json!({ "hook_event_name": "PostToolUse", "tool_name": "AskUserQuestion", "tool_input": ran }),
            &permission_auth(&api),
        )
        .await;
        assert!(waiting_requests(&api).await.is_empty());
    }

    #[tokio::test]
    async fn drops_only_the_older_of_two_identical_requests_for_one_call() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let first = ask(&api, hook_input()).await;
        let second = ask(&api, hook_input()).await;
        settle(
            &api,
            json!({ "hook_event_name": "PostToolUse", "tool_name": "Bash", "tool_input": hook_input()["tool_input"] }),
            &permission_auth(&api),
        )
        .await;
        assert_eq!(first.response.await.unwrap().0, StatusCode::NO_CONTENT);
        let ids: Vec<Value> = waiting_requests(&api)
            .await
            .iter()
            .map(|r| r["id"].clone())
            .collect();
        assert_eq!(ids, vec![json!(second.id)]);
    }

    #[tokio::test]
    async fn leaves_a_request_for_another_tool_with_the_same_input() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let _asked = ask(&api, hook_input()).await;
        settle(
            &api,
            json!({ "hook_event_name": "PostToolUse", "tool_name": "Shell", "tool_input": hook_input()["tool_input"] }),
            &permission_auth(&api),
        )
        .await;
        assert_eq!(waiting_requests(&api).await.len(), 1);
    }

    #[tokio::test]
    async fn ignores_events_that_say_nothing_about_a_prompt() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let _asked = ask(&api, hook_input()).await;
        let auth = permission_auth(&api);
        assert_eq!(
            settle(&api, json!({ "hook_event_name": "PostToolUse" }), &auth).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            settle(&api, json!({ "hook_event_name": "Notification" }), &auth).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(waiting_requests(&api).await.len(), 1);
    }

    #[tokio::test]
    async fn drops_every_request_from_the_session_on_stop_and_user_prompt_submit() {
        for event in ["Stop", "UserPromptSubmit"] {
            let api = Api::new().await;
            seed_workspace(&api, "WS").await;
            let first = ask(&api, hook_input()).await;
            let mut other = hook_input();
            other["tool_input"] = json!({ "command": "bun test" });
            let second = ask(&api, other).await;
            until_item_raised(&api).await;
            settle(
                &api,
                json!({ "hook_event_name": event }),
                &permission_auth(&api),
            )
            .await;
            assert_eq!(
                first.response.await.unwrap().0,
                StatusCode::NO_CONTENT,
                "{event}"
            );
            assert_eq!(
                second.response.await.unwrap().0,
                StatusCode::NO_CONTENT,
                "{event}"
            );
            assert!(waiting_requests(&api).await.is_empty(), "{event}");
            assert!(pending_items(&api).await.is_empty(), "{event}");
        }
    }

    #[tokio::test]
    async fn leaves_another_terminals_prompts_alone() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let _asked = ask(&api, hook_input()).await;
        let other = permission_auth_for(&api, &format!("ws:{WORKSPACE_ID}/t9/p1"));
        settle(&api, json!({ "hook_event_name": "Stop" }), &other).await;
        assert_eq!(waiting_requests(&api).await.len(), 1);
    }

    #[tokio::test]
    async fn refuses_a_terminal_settling_another_terminals_prompts() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let _asked = ask(&api, hook_input()).await;
        let mut forged = permission_auth(&api);
        forged.last_mut().unwrap().1 = "forged".into();
        assert_eq!(
            settle(&api, json!({ "hook_event_name": "Stop" }), &forged).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(waiting_requests(&api).await.len(), 1);
    }

    #[tokio::test]
    async fn refuses_settling_with_a_session_token_that_doesnt_prove_its_session() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let _asked = ask(&api, hook_input()).await;
        let tokens = &api.state.session_tokens;
        let bad: [(&str, Option<String>); 6] = [
            (
                "minted for another terminal",
                Some(token_for(
                    &format!("ws:{WORKSPACE_ID}/t9/p1"),
                    &tokens.signing_key,
                )),
            ),
            (
                "signed with the ingest token",
                Some(token_for(&session_key(), &tokens.attention)),
            ),
            ("the ingest token itself", Some(tokens.attention.clone())),
            ("the signing key itself", Some(tokens.signing_key.clone())),
            ("not a token at all", Some("not-hex".into())),
            ("missing", None),
        ];
        for (label, token) in bad {
            let mut headers: Headers = permission_auth(&api)
                .into_iter()
                .filter(|(name, _)| name != "x-yarvis-session-token")
                .collect();
            if let Some(token) = token {
                headers.push(("x-yarvis-session-token".into(), token));
            }
            assert_eq!(
                settle(&api, json!({ "hook_event_name": "Stop" }), &headers).await,
                StatusCode::FORBIDDEN,
                "{label}"
            );
            assert_eq!(waiting_requests(&api).await.len(), 1, "{label}");
        }
    }

    /// Each ingest handler checks the attention token itself, so every route is
    /// checked here.
    #[tokio::test]
    async fn refuses_every_token_but_the_attention_token_on_every_ingest_route() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let tokens = &api.state.session_tokens;
        let wrong = [
            ("a device token", api.token.clone()),
            ("the signing key", tokens.signing_key.clone()),
            ("the MCP token", tokens.mcp.clone()),
            ("the browser token", tokens.browser.clone()),
        ];
        let routes = [
            "/ingest/attention",
            "/ingest/permission",
            "/ingest/permission/settled",
            "/ingest/agent-session",
            "/ingest/activity",
            "/ingest/channel/reply",
        ];
        for (label, bearer) in wrong {
            let mut headers = permission_auth(&api);
            headers[0].1 = format!("Bearer {bearer}");
            for path in routes {
                let (status, _) = post(&api, path, &headers, &hook_input()).await;
                assert_eq!(status, StatusCode::UNAUTHORIZED, "{label} on {path}");
            }
        }
        assert!(waiting_requests(&api).await.is_empty());
        assert!(pending_items(&api).await.is_empty());
    }

    /// The `/ingest` fallback is a handler that checks no token itself, so
    /// only the prefix-wide guard can refuse it: a route that forgets the
    /// extractor is still behind the attention token.
    #[tokio::test]
    async fn guards_the_whole_prefix_even_where_a_handler_checks_no_token() {
        let api = Api::new().await;
        let device = vec![("authorization".into(), format!("Bearer {}", api.token))];
        for headers in [Vec::new(), device] {
            let (status, _) = post(&api, "/ingest/no-such-route", &headers, &json!({})).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
        let (status, _) = post(
            &api,
            "/ingest/no-such-route",
            &ingest_auth(&api),
            &json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn leaves_a_sessions_prompts_to_its_terminal_once_it_holds_too_many() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let mut held = Vec::new();
        for _ in 0..8 {
            held.push(ask(&api, hook_input()).await);
        }
        let (status, _) = post(
            &api,
            "/ingest/permission",
            &permission_auth(&api),
            &hook_input(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(waiting_requests(&api).await.len(), 8);
    }

    #[tokio::test]
    async fn hands_the_prompt_back_to_the_terminal_with_an_empty_reply_and_keeps_the_item() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(&api, hook_input()).await;
        decide(&api, &asked.id, json!({ "behavior": "terminal" })).await;
        let reply = asked.response.await.unwrap();
        assert_eq!(reply, (StatusCode::NO_CONTENT, String::new()));
        assert_eq!(pending_items(&api).await.len(), 1);
    }

    #[tokio::test]
    async fn drops_the_request_and_resolves_the_item_when_the_hook_goes_away() {
        // What happens when the prompt is answered in the terminal: Claude
        // Code kills the hook, which closes its connection.
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(&api, hook_input()).await;
        until_item_raised(&api).await;
        asked.response.abort();
        for _ in 0..400 {
            if pending_items(&api).await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(waiting_requests(&api).await.is_empty());
        assert!(pending_items(&api).await.is_empty());
    }

    #[tokio::test]
    async fn keeps_the_item_until_every_request_from_the_session_is_answered() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let first = ask(&api, hook_input()).await;
        let mut other = hook_input();
        other["tool_input"] = json!({ "command": "bun test" });
        let second = ask(&api, other).await;
        until_item_raised(&api).await;

        decide(&api, &first.id, json!({ "behavior": "allow" })).await;
        first.response.await.unwrap();
        assert_eq!(pending_items(&api).await.len(), 1);
        let ids: Vec<Value> = waiting_requests(&api)
            .await
            .iter()
            .map(|r| r["id"].clone())
            .collect();
        assert_eq!(ids, vec![json!(second.id)]);

        decide(&api, &second.id, json!({ "behavior": "allow" })).await;
        second.response.await.unwrap();
        assert!(pending_items(&api).await.is_empty());
    }

    // Every terminal holds the ingest token; the session token is what ties a
    // request to the terminal it claims to come from.
    #[tokio::test]
    async fn refuses_a_prompt_whose_session_token_doesnt_prove_its_session() {
        let api = Api::new().await;
        let tokens = &api.state.session_tokens;
        let bad: [(&str, Option<String>); 4] = [
            (
                "minted for another terminal",
                Some(token_for(
                    &format!("ws:{WORKSPACE_ID}/t9/p1"),
                    &tokens.signing_key,
                )),
            ),
            (
                "signed with the ingest token",
                Some(token_for(&session_key(), &tokens.attention)),
            ),
            ("not a token at all", Some("not-hex".into())),
            ("missing", None),
        ];
        for (label, token) in bad {
            let mut headers: Headers = permission_auth(&api)
                .into_iter()
                .filter(|(name, _)| name != "x-yarvis-session-token")
                .collect();
            if let Some(token) = token {
                headers.push(("x-yarvis-session-token".into(), token));
            }
            let (status, _) = post(&api, "/ingest/permission", &headers, &hook_input()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{label}");
            assert!(waiting_requests(&api).await.is_empty(), "{label}");
        }
    }

    #[tokio::test]
    async fn the_idle_item_stays_while_another_prompt_from_the_session_still_waits() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let first = ask(&api, hook_input()).await;
        let mut other = hook_input();
        other["tool_input"] = json!({ "command": "bun test" });
        let second = ask(&api, other).await;
        until_item_raised(&api).await;
        raise(
            &api,
            json!({ "workspaceId": WORKSPACE_ID, "sessionKey": session_key(), "kind": "idle" }),
        )
        .await;

        decide(&api, &first.id, json!({ "behavior": "allow" })).await;
        first.response.await.unwrap();
        assert_eq!(pending_kinds(&api).await, vec!["idle", "permission"]);

        decide(&api, &second.id, json!({ "behavior": "allow" })).await;
        second.response.await.unwrap();
        assert!(pending_kinds(&api).await.is_empty());
    }

    #[tokio::test]
    async fn the_idle_item_stays_when_the_prompt_is_handed_back_to_the_terminal() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(&api, hook_input()).await;
        until_item_raised(&api).await;
        raise(
            &api,
            json!({ "workspaceId": WORKSPACE_ID, "sessionKey": session_key(), "kind": "idle" }),
        )
        .await;
        decide(&api, &asked.id, json!({ "behavior": "terminal" })).await;
        asked.response.await.unwrap();
        assert_eq!(pending_kinds(&api).await, vec!["idle", "permission"]);
    }

    #[tokio::test]
    async fn leaves_another_sessions_idle_item_alone() {
        let api = Api::new().await;
        seed_workspace(&api, "WS").await;
        let asked = ask(&api, hook_input()).await;
        until_item_raised(&api).await;
        raise(&api, json!({ "workspaceId": WORKSPACE_ID, "sessionKey": format!("ws:{WORKSPACE_ID}/t2/p1"), "kind": "idle" })).await;
        decide(&api, &asked.id, json!({ "behavior": "allow" })).await;
        asked.response.await.unwrap();
        assert_eq!(pending_kinds(&api).await, vec!["idle"]);
    }

    #[tokio::test]
    async fn refuses_a_decision_for_a_request_that_is_no_longer_waiting() {
        let api = Api::new().await;
        let status = decide(
            &api,
            "00000000-0000-0000-0000-000000000000",
            json!({ "behavior": "allow" }),
        )
        .await;
        assert_eq!(status, StatusCode::GONE);
    }

    #[tokio::test]
    async fn needs_the_scoped_token_to_ask_and_a_device_to_answer() {
        let api = Api::new().await;
        let mut device = permission_auth(&api);
        device[0].1 = format!("Bearer {}", api.token);
        let (asked, _) = post(&api, "/ingest/permission", &device, &hook_input()).await;
        assert_eq!(asked, StatusCode::UNAUTHORIZED);

        // A session holding the attention token must not be able to approve itself.
        let token = api.state.session_tokens.attention.clone();
        let (answered, _) = api
            .call_as(
                Some(&token),
                "POST",
                "/api/attention/permissions/x",
                Some(json!({ "behavior": "allow" })),
            )
            .await;
        assert_eq!(answered, StatusCode::UNAUTHORIZED);
    }

    // ---- context from the session's transcript ----

    /// A Claude home holding one transcript, `s1`, for a session in `cwd`.
    fn claude_home(cwd: &str) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let project: String = cwd
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let dir = home.path().join("projects").join(project);
        std::fs::create_dir_all(&dir).unwrap();
        let lines = [
            json!({ "type": "user", "message": { "role": "user", "content": "rebuild the client" } }),
            json!({ "type": "assistant", "message": { "role": "assistant", "content": [{ "type": "text", "text": "Clearing build first." }] } }),
        ];
        let text: Vec<String> = lines.iter().map(Value::to_string).collect();
        std::fs::write(dir.join("s1.jsonl"), text.join("\n")).unwrap();
        home
    }

    const CWD: &str = "/Users/me/ws/fix-the-api";

    #[tokio::test]
    async fn shows_what_claude_said_before_asking_and_the_users_last_prompt() {
        let home = claude_home(CWD);
        let api = Api::new().await.with_claude_home(home.path());
        seed_workspace(&api, "WS").await;
        let mut input = hook_input();
        input["cwd"] = json!(CWD);
        let _asked = ask(&api, input).await;
        let waiting = waiting_requests(&api).await;
        assert_eq!(waiting[0]["lastReply"], "Clearing build first.");
        assert_eq!(waiting[0]["lastPrompt"], "rebuild the client");
    }

    #[tokio::test]
    async fn reads_nothing_for_a_session_id_that_tries_to_leave_the_transcripts_folder() {
        let home = claude_home(CWD);
        let api = Api::new().await.with_claude_home(home.path());
        seed_workspace(&api, "WS").await;
        let mut input = hook_input();
        input["cwd"] = json!(CWD);
        input["session_id"] = json!("../../../../etc/passwd");
        let _asked = ask(&api, input).await;
        let waiting = waiting_requests(&api).await;
        assert_eq!(waiting[0]["lastReply"], Value::Null);
        assert_eq!(waiting[0]["lastPrompt"], Value::Null);
    }
}
