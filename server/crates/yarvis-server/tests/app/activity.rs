//! Tests for the activity feed: the hook ingest and the live stream.

use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures_util::StreamExt;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::sync::broadcast::Receiver;
use tower::ServiceExt;
use yarvis_server::app;
use yarvis_server::features::activity::sessions::WorkKind;
use yarvis_server::features::activity::{ActivityEvent, ActivityOrigin, ActivityType};
use yarvis_server::features::attention::permissions::{NewPermissionRequest, PermissionDecision};
use yarvis_server::features::session_router;

use crate::common::features::Api;

const WORKSPACE_ID: &str = "11111111-1111-1111-1111-111111111111";

fn session_key(workspace_id: &str) -> String {
    format!("ws-claude:{workspace_id}")
}

fn session_token(api: &Api, key: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(api.state.session_tokens.signing_key.as_bytes()).unwrap();
    mac.update(format!("session:{key}").as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Post {
    key: String,
    token: String,
    workspace_id: String,
    bearer: Option<String>,
}

impl Post {
    fn new(api: &Api, workspace_id: &str) -> Self {
        let key = session_key(workspace_id);
        Self {
            token: session_token(api, &key),
            key,
            workspace_id: workspace_id.into(),
            bearer: Some(api.state.session_tokens.attention.clone()),
        }
    }
}

async fn ingest_with(api: &Api, post: Post, body: &Value) -> StatusCode {
    let mut request = Request::builder()
        .method("POST")
        .uri(format!(
            "/ingest/activity?workspaceId={}",
            post.workspace_id
        ))
        .header("content-type", "application/json")
        .header("x-yarvis-session-key", post.key)
        .header("x-yarvis-session-token", post.token);
    if let Some(bearer) = post.bearer {
        request = request.header("authorization", format!("Bearer {bearer}"));
    }
    session_router(&api.state)
        .with_state(api.state.clone())
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap()
        .status()
}

async fn ingest(api: &Api, body: &Value) -> StatusCode {
    ingest_with(api, Post::new(api, WORKSPACE_ID), body).await
}

fn pre_tool_use() -> Value {
    json!({
        "hook_event_name": "PreToolUse",
        "session_id": "d8cb83ea-8ef9-42b0-95b2-bf4602c282bc",
        "tool_name": "Read",
        "tool_input": { "file_path": "/repo/README.md" },
    })
}

fn seen(rx: &mut Receiver<ActivityEvent>) -> Vec<ActivityEvent> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

mod activity_ingest {
    use super::*;

    #[tokio::test]
    async fn publishes_a_sessions_hook_as_a_claude_event() {
        let api = Api::without_db().await;
        let mut rx = api.state.activity.subscribe();
        assert_eq!(ingest(&api, &pre_tool_use()).await, StatusCode::NO_CONTENT);
        assert_eq!(
            seen(&mut rx),
            vec![ActivityEvent {
                origin: ActivityOrigin::Claude,
                kind: ActivityType::Read,
                source: "claude:d8cb".into(),
                label: "Read README.md".into(),
            }]
        );
    }

    #[tokio::test]
    async fn refuses_the_ingest_token_alone() {
        let api = Api::without_db().await;
        let mut post = Post::new(&api, WORKSPACE_ID);
        post.bearer = Some(api.token.clone());
        assert_eq!(
            ingest_with(&api, post, &pre_tool_use()).await,
            StatusCode::UNAUTHORIZED
        );
        let mut post = Post::new(&api, WORKSPACE_ID);
        post.bearer = None;
        assert_eq!(
            ingest_with(&api, post, &pre_tool_use()).await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn refuses_a_session_token_minted_for_another_terminal() {
        let api = Api::without_db().await;
        let mut rx = api.state.activity.subscribe();
        let mut post = Post::new(&api, WORKSPACE_ID);
        post.token = session_token(&api, "ws-claude:other");
        assert_eq!(
            ingest_with(&api, post, &pre_tool_use()).await,
            StatusCode::FORBIDDEN
        );
        assert!(seen(&mut rx).is_empty());
    }

    #[tokio::test]
    async fn refuses_a_session_reporting_for_another_workspace() {
        let api = Api::without_db().await;
        let mut post = Post::new(&api, WORKSPACE_ID);
        post.workspace_id = "22222222-2222-2222-2222-222222222222".into();
        assert_eq!(
            ingest_with(&api, post, &pre_tool_use()).await,
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn refuses_a_malformed_hook_and_publishes_nothing() {
        let api = Api::without_db().await;
        let mut rx = api.state.activity.subscribe();
        assert_eq!(
            ingest(&api, &json!({ "nope": true })).await,
            StatusCode::BAD_REQUEST
        );
        assert!(seen(&mut rx).is_empty());
    }

    #[tokio::test]
    async fn accepts_a_hook_the_page_doesnt_draw_without_publishing_it() {
        let api = Api::without_db().await;
        let mut rx = api.state.activity.subscribe();
        let status = ingest(&api, &json!({ "hook_event_name": "SessionEnd" })).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(seen(&mut rx).is_empty());
    }

    #[tokio::test]
    async fn keeps_what_the_session_is_doing_while_no_page_is_watching() {
        let api = Api::without_db().await;
        assert_eq!(ingest(&api, &pre_tool_use()).await, StatusCode::NO_CONTENT);
        let seen = api
            .state
            .activity
            .sessions
            .snapshot(
                &session_key(WORKSPACE_ID),
                "d8cb83ea-8ef9-42b0-95b2-bf4602c282bc",
            )
            .unwrap();
        assert_eq!(seen.last_action.as_deref(), Some("Read README.md"));
    }

    fn bash_request(session_key: &str) -> NewPermissionRequest {
        NewPermissionRequest {
            session_key: session_key.into(),
            workspace_id: None,
            workspace_name: None,
            tool_name: "Bash".into(),
            tool_input: serde_json::Map::new(),
            cwd: None,
            permission_mode: None,
            last_reply: None,
            last_prompt: None,
        }
    }

    #[tokio::test]
    async fn an_idle_notification_ends_the_turn_unless_a_permission_prompt_is_open() {
        let api = Api::without_db().await;
        let key = session_key(WORKSPACE_ID);
        let session = "d8cb83ea-8ef9-42b0-95b2-bf4602c282bc";
        let work = || {
            let sessions = &api.state.activity.sessions;
            sessions.snapshot(&key, session).unwrap().work
        };
        let idle = json!({
            "hook_event_name": "Notification",
            "session_id": session,
            "notification_type": "idle_prompt",
        });
        ingest(&api, &pre_tool_use()).await;

        let store = &api.state.attention_permissions;
        let request = bash_request(&key);
        let parked = store.park(request.clone()).unwrap();
        ingest(&api, &idle).await;
        assert_eq!(work(), Some(WorkKind::Research));
        // A Stop is the turn's real end, whatever is still held.
        ingest(
            &api,
            &json!({ "hook_event_name": "Stop", "session_id": session }),
        )
        .await;
        assert_eq!(work(), Some(WorkKind::Idle));

        let allow = PermissionDecision::Allow {
            updated_input: None,
        };
        assert!(store.decide(&parked.info.id, allow));
        ingest(&api, &pre_tool_use()).await;
        let handed_back = store.park(request).unwrap();
        assert!(store.decide(&handed_back.info.id, PermissionDecision::Terminal));
        ingest(&api, &idle).await;
        assert_eq!(work(), Some(WorkKind::Research));

        store.settle(&key, Some(("Bash", &serde_json::Map::new())));
        ingest(&api, &idle).await;
        assert_eq!(work(), Some(WorkKind::Idle));
    }

    #[tokio::test]
    async fn a_failed_turn_forgets_prompts_handed_back_but_not_held_ones() {
        let api = Api::without_db().await;
        let key = session_key(WORKSPACE_ID);
        let store = &api.state.attention_permissions;
        let request = bash_request(&key);
        let handed_back = store.park(request.clone()).unwrap();
        assert!(store.decide(&handed_back.info.id, PermissionDecision::Terminal));
        let mut failure = json!({
            "hook_event_name": "StopFailure",
            "session_id": "d8cb83ea-8ef9-42b0-95b2-bf4602c282bc",
            "agent_id": "sub-1",
        });
        ingest(&api, &failure).await;
        assert!(store.waiting_sessions().contains(&key), "a subagent's");
        failure.as_object_mut().unwrap().remove("agent_id");
        ingest(&api, &failure).await;
        assert!(!store.waiting_sessions().contains(&key));
        let _held = store.park(request).unwrap();
        ingest(&api, &failure).await;
        assert!(store.has_pending(&key));
    }
}

mod activity_stream {
    use super::*;

    #[tokio::test]
    async fn opens_with_a_ping_forwards_published_events_and_stops_listening_once_closed() {
        let api = Api::without_db().await;
        let request = Request::builder()
            .uri("/api/sidecar/api/activity/stream")
            .header("host", "localhost")
            .header("authorization", format!("Bearer {}", api.token))
            .body(Body::empty())
            .unwrap();
        let response = app(api.state.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let mut body = response.into_body().into_data_stream();
        let mut next = async || {
            let chunk = tokio::time::timeout(Duration::from_secs(5), body.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            String::from_utf8(chunk.to_vec()).unwrap()
        };

        assert!(next().await.contains(r#""type":"ping""#));
        let event = ActivityEvent {
            origin: ActivityOrigin::Yarvis,
            kind: ActivityType::Done,
            source: "chat".into(),
            label: "turn complete".into(),
        };
        api.state.activity.publish(event.clone());
        let frame = next().await;
        assert!(frame.contains(&json!({ "type": "event", "event": event }).to_string()));
        assert!(api.state.activity.has_subscribers());

        drop(body);
        // Publishers skip all work once nobody is subscribed, so a leaked
        // listener would cost forever.
        assert!(!api.state.activity.has_subscribers());
    }
}

mod activity_ingest_mounted_in_the_app {
    use super::*;

    #[tokio::test]
    async fn names_a_sessions_node_after_its_workspace() {
        let api = Api::new().await;
        sqlx::query(
            "INSERT INTO workspaces (id, name, slug, status, root_path)
             VALUES ($1::uuid, 'visualizer', 'visualizer', 'active', '/tmp/ws')",
        )
        .bind(WORKSPACE_ID)
        .execute(api.db())
        .await
        .unwrap();
        let mut rx = api.state.activity.subscribe();
        assert_eq!(ingest(&api, &pre_tool_use()).await, StatusCode::NO_CONTENT);
        let sources: Vec<String> = seen(&mut rx).into_iter().map(|e| e.source).collect();
        assert_eq!(sources, vec!["visualizer:d8cb"]);
    }

    #[tokio::test]
    async fn falls_back_to_a_generic_name_for_a_workspace_it_cant_find() {
        let api = Api::new().await;
        let mut rx = api.state.activity.subscribe();
        let post = Post::new(&api, "33333333-3333-3333-3333-333333333333");
        assert_eq!(
            ingest_with(&api, post, &pre_tool_use()).await,
            StatusCode::NO_CONTENT
        );
        let sources: Vec<String> = seen(&mut rx).into_iter().map(|e| e.source).collect();
        assert_eq!(sources, vec!["claude:d8cb"]);
    }
}
