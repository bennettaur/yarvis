//! Tests for the channel relay. Ported from `sidecar/src/channel/hub.test.ts`
//! and `routes.test.ts`.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use tower::ServiceExt;
use uuid::Uuid;
use yarvis_server::features::channel::send::{
    agent_command_loads_channel, launched_from_channel_command, send_over_channel,
};
use yarvis_server::features::channel::state::{ChannelHub, ChannelMessage, RelayIdentity};
use yarvis_server::features::session_router;

use crate::common::features::Api;

const KEY: &str = "ws-claude:11111111-1111-4111-8111-111111111111";
const CHANNEL_COMMAND: &str =
    "claude --permission-mode auto --dangerously-load-development-channels server:yarvis-channel";

fn relay(pid: u32) -> RelayIdentity {
    RelayIdentity {
        relay_id: Uuid::new_v4().to_string(),
        pid,
    }
}

/// A hub on a clock the test moves, starting at 1,000,000 ms.
fn clocked() -> (ChannelHub, Arc<AtomicI64>) {
    let now = Arc::new(AtomicI64::new(1_000_000));
    let clock = now.clone();
    (
        ChannelHub::with_clock(move || clock.load(Ordering::SeqCst)),
        now,
    )
}

fn advance(now: &AtomicI64, ms: i64) {
    now.fetch_add(ms, Ordering::SeqCst);
}

/// Starts a poll and ends it at once, leaving the relay as the channel's owner.
fn poll_once(hub: &ChannelHub, who: &RelayIdentity) -> Vec<ChannelMessage> {
    hub.next(KEY, who).unwrap().cancel()
}

// ---- ChannelHub ----

#[test]
fn refuses_a_message_when_no_relay_has_polled_so_the_caller_falls_back() {
    let hub = ChannelHub::default();
    assert!(hub.listener(KEY).is_none());
    assert!(hub.send(KEY, "hello").is_none());
}

#[tokio::test]
async fn hands_a_message_straight_to_a_poll_that_is_waiting() {
    let hub = ChannelHub::default();
    let who = relay(4242);
    let poll = hub.next(KEY, &who).unwrap();
    assert_eq!(hub.listener(KEY), Some(who));
    let sent = hub.send(KEY, "summarize your progress").unwrap();
    assert_eq!(poll.wait().await, vec![sent]);
}

#[tokio::test]
async fn queues_a_message_sent_between_polls_for_the_owners_next_one() {
    let (hub, now) = clocked();
    let who = relay(4242);
    assert!(poll_once(&hub, &who).is_empty());
    advance(&now, 1_000);
    let sent = hub.send(KEY, "push the branch").unwrap();
    assert_eq!(hub.next(KEY, &who).unwrap().wait().await, vec![sent]);
}

#[test]
fn stops_counting_a_relay_as_live_a_few_seconds_after_its_last_poll() {
    let (hub, now) = clocked();
    poll_once(&hub, &relay(4242));
    advance(&now, 10_000);
    assert!(hub.listener(KEY).is_none());
    assert!(hub.send(KEY, "anyone there?").is_none());
}

#[test]
fn counts_a_relay_as_live_until_exactly_five_seconds_after_its_last_poll() {
    let (hub, now) = clocked();
    let who = relay(4242);
    poll_once(&hub, &who);
    advance(&now, 4_999);
    assert_eq!(hub.listener(KEY), Some(who));
    advance(&now, 1);
    assert!(hub.listener(KEY).is_none());
}

#[tokio::test]
async fn delivers_a_queued_message_until_exactly_fifteen_seconds_after_it_was_sent() {
    let (hub, now) = clocked();
    let who = relay(4242);
    poll_once(&hub, &who);
    let kept = hub.send(KEY, "still wanted").unwrap();
    advance(&now, 14_999);
    assert_eq!(hub.next(KEY, &who).unwrap().wait().await, vec![kept]);

    poll_once(&hub, &who);
    hub.send(KEY, "too late").unwrap();
    advance(&now, 15_000);
    assert!(hub.next(KEY, &who).unwrap().cancel().is_empty());
}

#[tokio::test]
async fn counts_a_relay_as_live_for_the_whole_of_a_long_poll_past_the_grace_window() {
    let (hub, now) = clocked();
    let who = relay(4242);
    let poll = hub.next(KEY, &who).unwrap();
    advance(&now, 20_000);
    assert_eq!(hub.listener(KEY), Some(who));
    let sent = hub.send(KEY, "how far along are you?").unwrap();
    assert_eq!(poll.wait().await, vec![sent]);
}

#[tokio::test]
async fn doesnt_hold_a_poll_whose_request_already_ended_so_a_send_isnt_lost_to_it() {
    let (hub, now) = clocked();
    let who = relay(4242);
    assert!(hub.next(KEY, &who).unwrap().cancel().is_empty());
    advance(&now, 1_000);
    let sent = hub.send(KEY, "still there?").unwrap();
    assert_eq!(hub.next(KEY, &who).unwrap().wait().await, vec![sent]);
}

#[tokio::test]
async fn refuses_a_second_relay_while_the_first_is_live_so_it_cant_take_the_messages() {
    let hub = ChannelHub::default();
    let poll = hub.next(KEY, &relay(4242)).unwrap();
    assert!(hub.next(KEY, &relay(9999)).is_none());
    let sent = hub.send(KEY, "hi").unwrap();
    assert_eq!(poll.wait().await, vec![sent]);
}

#[test]
fn lets_a_new_relay_take_over_once_the_old_one_has_gone_quiet_without_its_stale_queue() {
    let (hub, now) = clocked();
    poll_once(&hub, &relay(4242));
    hub.send(KEY, "meant for the old session").unwrap();
    advance(&now, 10_000);
    let fresh = relay(5151);
    let poll = hub.next(KEY, &fresh).unwrap();
    assert_eq!(hub.listener(KEY), Some(fresh));
    assert!(poll.cancel().is_empty());
}

#[test]
fn drops_a_queued_message_that_waited_too_long() {
    let (hub, now) = clocked();
    let who = relay(4242);
    poll_once(&hub, &who);
    hub.send(KEY, "old news").unwrap();
    advance(&now, 20_000);
    assert!(hub.next(KEY, &who).unwrap().cancel().is_empty());
}

#[test]
fn falls_back_once_the_queue_between_polls_is_full() {
    let hub = ChannelHub::default();
    poll_once(&hub, &relay(4242));
    for i in 0..20 {
        assert!(hub.send(KEY, &format!("m{i}")).is_some());
    }
    assert!(hub.send(KEY, "one too many").is_none());
}

#[tokio::test]
async fn records_a_reply_only_from_the_owner_and_only_to_a_message_it_was_sent() {
    let hub = ChannelHub::default();
    let who = relay(4242);
    let poll = hub.next(KEY, &who).unwrap();
    let sent = hub.send(KEY, "what changed?").unwrap();
    poll.wait().await;

    let random = Uuid::new_v4().to_string();
    assert!(!hub.record_reply(KEY, &who.relay_id, &random, "unprompted"));
    assert!(!hub.record_reply(KEY, &random, &sent.id, "from an impostor"));
    assert!(hub.record_reply(KEY, &who.relay_id, &sent.id, "the parser"));
    let texts: Vec<_> = hub.replies(KEY, None).into_iter().map(|r| r.text).collect();
    assert_eq!(texts, vec!["the parser"]);
    assert!(hub.replies(KEY, Some(&random)).is_empty());
}

#[tokio::test]
async fn matches_replies_only_to_the_last_50_messages_it_sent() {
    let hub = ChannelHub::default();
    let who = relay(4242);
    let mut ids = Vec::new();
    for i in 0..51 {
        let poll = hub.next(KEY, &who).unwrap();
        ids.push(hub.send(KEY, &format!("m{i}")).unwrap().id);
        poll.wait().await;
    }
    assert!(!hub.record_reply(KEY, &who.relay_id, &ids[0], "too late"));
    assert!(hub.record_reply(KEY, &who.relay_id, &ids[1], "still known"));
    assert!(hub.record_reply(KEY, &who.relay_id, &ids[50], "newest"));
}

#[tokio::test]
async fn keeps_only_the_latest_50_replies() {
    let hub = ChannelHub::default();
    let who = relay(4242);
    let poll = hub.next(KEY, &who).unwrap();
    let sent = hub.send(KEY, "progress?").unwrap();
    poll.wait().await;
    for i in 0..51 {
        hub.record_reply(KEY, &who.relay_id, &sent.id, &format!("r{i}"));
    }
    let texts: Vec<_> = hub.replies(KEY, None).into_iter().map(|r| r.text).collect();
    assert_eq!(texts.len(), 50);
    assert_eq!(texts[0], "r1");
    assert_eq!(texts[49], "r50");
}

#[tokio::test]
async fn releases_a_waiting_poll_when_it_forgets_the_terminal() {
    let hub = ChannelHub::default();
    let poll = hub.next(KEY, &relay(4242)).unwrap();
    hub.forget(KEY);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), poll.wait())
            .await
            .unwrap()
            .is_empty()
    );
    hub.forget("ws-claude:never-seen");
}

#[tokio::test]
async fn forgets_a_terminal_entirely() {
    let hub = ChannelHub::default();
    let who = relay(4242);
    let poll = hub.next(KEY, &who).unwrap();
    let sent = hub.send(KEY, "x").unwrap();
    poll.wait().await;
    hub.record_reply(KEY, &who.relay_id, &sent.id, "y");
    hub.forget(KEY);
    assert!(hub.listener(KEY).is_none());
    assert!(hub.replies(KEY, None).is_empty());
}

#[tokio::test]
async fn a_dropped_poll_frees_the_terminal_without_swallowing_a_send() {
    // Not in the sidecar's suite: an aborted request in Rust is a dropped
    // future, which must leave no waiter behind for a send to vanish into.
    let hub = ChannelHub::default();
    let who = relay(4242);
    let poll = hub.next(KEY, &who).unwrap();
    let task = tokio::spawn(poll.wait());
    tokio::task::yield_now().await;
    task.abort();
    let _ = task.await;
    let sent = hub.send(KEY, "after the drop").unwrap();
    assert_eq!(hub.next(KEY, &who).unwrap().cancel(), vec![sent]);
}

// ---- channel routes ----

fn token_for(signing_key: &str, key: &str) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(signing_key.as_bytes()).unwrap();
    mac.update(format!("session:{key}").as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn request(
    api: &Api,
    method: &str,
    path: &str,
    who: &RelayIdentity,
    token: Option<String>,
) -> axum::http::request::Builder {
    let token = token.unwrap_or_else(|| token_for(&api.state.session_tokens.signing_key, KEY));
    Request::builder()
        .method(method)
        .uri(format!("/ingest/channel{path}"))
        .header(
            "authorization",
            format!("Bearer {}", api.state.session_tokens.attention),
        )
        .header("x-yarvis-session-key", KEY)
        .header("x-yarvis-session-token", token)
        .header("x-yarvis-relay-id", &who.relay_id)
        .header("x-yarvis-relay-pid", who.pid.to_string())
}

async fn send(api: &Api, req: Request<Body>) -> (StatusCode, Value) {
    let res = session_router(&api.state)
        .with_state(api.state.clone())
        .oneshot(req)
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn until(condition: impl Fn() -> bool, what: &str) {
    for _ in 0..250 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test]
async fn refuses_a_relay_holding_another_terminals_session_token() {
    let api = Api::new().await;
    let other = token_for(
        &api.state.session_tokens.signing_key,
        "ws-claude:22222222-2222-4222-8222-222222222222",
    );
    let req = request(&api, "GET", "/next", &relay(4242), Some(other))
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&api, req).await.0, StatusCode::FORBIDDEN);
    assert!(api.state.channel.listener(KEY).is_none());
}

#[tokio::test]
async fn refuses_a_request_without_the_ingest_token() {
    let api = Api::new().await;
    let req = request(&api, "GET", "/next", &relay(4242), None)
        .header("authorization", "Bearer wrong")
        .body(Body::empty())
        .unwrap();
    let mut req = req;
    req.headers_mut()
        .insert("authorization", "Bearer wrong".parse().unwrap());
    assert_eq!(send(&api, req).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn refuses_a_poll_that_doesnt_say_which_relay_it_is() {
    let api = Api::new().await;
    let mut req = request(&api, "GET", "/next", &relay(4242), None)
        .body(Body::empty())
        .unwrap();
    req.headers_mut().remove("x-yarvis-relay-id");
    assert_eq!(send(&api, req).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn answers_409_to_a_second_relay_while_the_first_owns_the_channel() {
    let api = Api::new().await;
    let first = request(&api, "GET", "/next", &relay(4242), None)
        .body(Body::empty())
        .unwrap();
    let held = tokio::spawn({
        let api_state = api.state.clone();
        async move {
            session_router(&api_state)
                .with_state(api_state)
                .oneshot(first)
                .await
                .unwrap()
        }
    });
    until(
        || api.state.channel.listener(KEY).is_some(),
        "the first poll",
    )
    .await;
    let second = request(&api, "GET", "/next", &relay(9999), None)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&api, second).await.0, StatusCode::CONFLICT);
    held.abort();
}

#[tokio::test]
async fn delivers_a_message_to_its_own_terminals_poll_and_records_the_reply() {
    let api = Api::new().await;
    let who = relay(4242);
    let poll = request(&api, "GET", "/next", &who, None)
        .body(Body::empty())
        .unwrap();
    let state = api.state.clone();
    let poll = tokio::spawn(async move {
        let res = session_router(&state)
            .with_state(state)
            .oneshot(poll)
            .await
            .unwrap();
        let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    });
    until(|| api.state.channel.listener(KEY).is_some(), "the poll").await;
    let sent = api
        .state
        .channel
        .send(KEY, "what are you working on?")
        .unwrap();
    let body = poll.await.unwrap();
    assert_eq!(body["messages"], json!([sent]));

    let post = |body: Value| {
        request(&api, "POST", "/reply", &who, None)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let unprompted = post(json!({ "messageId": Uuid::new_v4(), "text": "unprompted" }));
    assert_eq!(send(&api, unprompted).await.0, StatusCode::NOT_FOUND);
    let empty = post(json!({ "messageId": sent.id, "text": "" }));
    assert_eq!(send(&api, empty).await.0, StatusCode::BAD_REQUEST);
    let reply = post(json!({ "messageId": sent.id, "text": "fixing the flaky test" }));
    assert_eq!(send(&api, reply).await.0, StatusCode::NO_CONTENT);
    let texts: Vec<_> = api
        .state
        .channel
        .replies(KEY, None)
        .into_iter()
        .map(|r| r.text)
        .collect();
    assert_eq!(texts, vec!["fixing the flaky test"]);
}

// ---- launchedFromChannelCommand ----

const FLAG: &str = "--dangerously-load-development-channels server:yarvis-channel";

#[test]
fn matches_a_session_started_from_the_agent_command() {
    assert!(launched_from_channel_command(
        &format!("{CHANNEL_COMMAND} Read .yarvis/brief.md"),
        CHANNEL_COMMAND
    ));
    assert!(launched_from_channel_command(
        &format!("/opt/homebrew/bin/{CHANNEL_COMMAND}"),
        CHANNEL_COMMAND
    ));
    // An npm install runs the program as a script under node.
    assert!(launched_from_channel_command(
        &format!("node /usr/local/lib/node_modules/.bin/{CHANNEL_COMMAND}"),
        CHANNEL_COMMAND
    ));
}

#[test]
fn ignores_the_flag_when_it_only_appears_in_the_opening_prompt() {
    let agent = "claude --permission-mode auto";
    assert!(!launched_from_channel_command(
        &format!("{agent} Fix the bug {FLAG}"),
        agent
    ));
    // Even with the flag configured, the prompt can't stand in for a missing one.
    assert!(!launched_from_channel_command(
        &format!("claude --permission-mode auto Fix it {FLAG}"),
        CHANNEL_COMMAND
    ));
}

#[test]
fn refuses_a_claude_run_by_hand_without_the_configured_words() {
    assert!(!launched_from_channel_command("claude", CHANNEL_COMMAND));
    assert!(!launched_from_channel_command(
        &format!("sh -c claude {FLAG}"),
        &format!("claude {FLAG}")
    ));
}

#[test]
fn accepts_any_agent_program_and_the_flags_equals_form() {
    assert!(launched_from_channel_command(
        &format!("other-agent {FLAG}"),
        &format!("other-agent {FLAG}")
    ));
    // argv[1] counts whatever runs it; the registered pid is the other check.
    assert!(launched_from_channel_command(
        &format!("vim claude {FLAG}"),
        &format!("claude {FLAG}")
    ));
    let joined = "claude --dangerously-load-development-channels=server:yarvis-channel";
    assert!(launched_from_channel_command(
        &format!("{joined} Go on"),
        joined
    ));
}

// ---- channelMessagingEnabled ----

#[tokio::test]
async fn channel_messaging_is_on_only_when_the_setting_is_true() {
    use yarvis_server::features::channel::channel_messaging_enabled;
    let api = Api::new().await;
    assert!(!channel_messaging_enabled(&api.state));
    api.state.settings.set_channel_messaging(true).unwrap();
    assert!(channel_messaging_enabled(&api.state));
    api.state.settings.set_channel_messaging(false).unwrap();
    assert!(!channel_messaging_enabled(&api.state));
}

// ---- agentCommandLoadsChannel ----

#[test]
fn needs_the_development_channels_flag_naming_the_relay() {
    assert!(agent_command_loads_channel(Some(CHANNEL_COMMAND)));
    assert!(agent_command_loads_channel(Some(
        "claude --dangerously-load-development-channels=server:yarvis-channel"
    )));
    assert!(!agent_command_loads_channel(Some(
        "claude --permission-mode auto"
    )));
    assert!(!agent_command_loads_channel(Some(
        "claude --channels server:yarvis-channel"
    )));
    assert!(!agent_command_loads_channel(Some(
        "claude --dangerously-load-development-channels server:other"
    )));
    assert!(!agent_command_loads_channel(Some(
        "claude --dangerously-load-development-channels server:yarvis-channelX"
    )));
    assert!(!agent_command_loads_channel(None));
}

// ---- sendOverChannel ----

#[tokio::test]
async fn sends_when_the_listening_relays_claude_code_is_registered() {
    let hub = ChannelHub::default();
    let poll = hub.next(KEY, &relay(77)).unwrap();
    let sent = send_over_channel(&hub, KEY, "hi", &[12, 77]).unwrap();
    assert_eq!(poll.wait().await, vec![sent]);
}

#[test]
fn leaves_the_message_for_the_pty_when_the_relays_parent_isnt_a_registered_agent() {
    let hub = ChannelHub::default();
    let _poll = hub.next(KEY, &relay(77)).unwrap();
    assert!(send_over_channel(&hub, KEY, "hi", &[12]).is_none());
    assert!(send_over_channel(&hub, KEY, "hi", &[]).is_none());
}

// ---- the relay, in process ----

mod relay_process {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use rmcp::model::{CallToolRequestParams, CustomNotification};
    use rmcp::service::{NotificationContext, RunningService};
    use rmcp::{ClientHandler, RoleClient, ServiceExt};
    use yarvis_server::features::channel::relay::{RelayEnv, relay_env, serve_relay};

    use super::*;

    /// Stands in for Claude Code, keeping the channel events it is sent.
    #[derive(Clone, Default)]
    struct FakeClaude {
        events: Arc<Mutex<Vec<Value>>>,
    }

    impl ClientHandler for FakeClaude {
        async fn on_custom_notification(
            &self,
            notification: CustomNotification,
            _: NotificationContext<RoleClient>,
        ) {
            if notification.method == "notifications/claude/channel" {
                self.events
                    .lock()
                    .unwrap()
                    .push(notification.params.unwrap_or_default());
            }
        }
    }

    /// Serves the session routes on a loopback port, as the relay reaches them.
    async fn serve(api: &Api) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let app = session_router(&api.state).with_state(api.state.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        port
    }

    fn terminal_env(api: &Api, port: u16) -> RelayEnv {
        let env: HashMap<String, String> = [
            ("YARVIS_SIDECAR_PORT", port.to_string()),
            (
                "YARVIS_ATTENTION_TOKEN",
                api.state.session_tokens.attention.clone(),
            ),
            ("YARVIS_SESSION_KEY", KEY.to_string()),
            (
                "YARVIS_SESSION_TOKEN",
                token_for(&api.state.session_tokens.signing_key, KEY),
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        relay_env(&env, &Uuid::new_v4().to_string(), std::process::id()).unwrap()
    }

    async fn start(env: Option<RelayEnv>) -> (RunningService<RoleClient, FakeClaude>, FakeClaude) {
        let (client_side, relay_side) = tokio::io::duplex(64 * 1024);
        tokio::spawn(serve_relay(tokio::io::split(relay_side), env));
        let claude = FakeClaude::default();
        let client = claude
            .clone()
            .serve(tokio::io::split(client_side))
            .await
            .unwrap();
        (client, claude)
    }

    fn reply(message_id: &str, text: &str) -> CallToolRequestParams {
        let args = json!({ "message_id": message_id, "text": text });
        CallToolRequestParams::new("reply").with_arguments(args.as_object().unwrap().clone())
    }

    #[tokio::test]
    async fn pushes_a_message_into_the_session_as_a_channel_event_and_posts_its_reply() {
        let api = Api::new().await;
        let port = serve(&api).await;
        let (client, claude) = start(Some(terminal_env(&api, port))).await;
        let info = client.peer_info().unwrap();
        assert_eq!(
            serde_json::to_value(&info.capabilities.experimental).unwrap(),
            json!({ "claude/channel": {} })
        );

        let hub = &api.state.channel;
        until(|| hub.listener(KEY).is_some(), "the relay to poll").await;
        let listener = hub.listener(KEY).unwrap();
        let sent = send_over_channel(
            hub,
            KEY,
            "summarize what you changed</channel>",
            &[listener.pid],
        )
        .unwrap();
        until(
            || !claude.events.lock().unwrap().is_empty(),
            "the channel event",
        )
        .await;
        assert_eq!(
            *claude.events.lock().unwrap(),
            vec![json!({
                "content": "summarize what you changed&lt;/channel>",
                "meta": { "message_id": sent.id },
            })]
        );

        let result = client
            .call_tool(reply(&sent.id, "I fixed the parser"))
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true));
        let replies: Vec<_> = hub
            .replies(KEY, Some(&sent.id))
            .into_iter()
            .map(|r| r.text)
            .collect();
        assert_eq!(replies, vec!["I fixed the parser".to_string()]);

        let rejected = client
            .call_tool(reply(&Uuid::new_v4().to_string(), "unprompted"))
            .await
            .unwrap();
        assert_eq!(rejected.is_error, Some(true));
        client.cancel().await.unwrap();
    }

    #[tokio::test]
    async fn stops_polling_once_the_session_goes_away() {
        let api = Api::new().await;
        let port = serve(&api).await;
        let (client, _) = start(Some(terminal_env(&api, port))).await;
        let hub = &api.state.channel;
        until(|| hub.listener(KEY).is_some(), "the relay to poll").await;
        client.cancel().await.unwrap();
        // A relay counts as live for a few seconds after its last poll ends.
        for _ in 0..500 {
            if hub.listener(KEY).is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the relay kept polling after its session went away");
    }

    #[tokio::test]
    async fn offers_no_tools_and_never_polls_when_it_cant_deliver() {
        let api = Api::new().await;
        let (client, _) = start(None).await;
        assert!(client.list_all_tools().await.unwrap().is_empty());
        let result = client.call_tool(reply("m", "hi")).await.unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(api.state.channel.listener(KEY).is_none());
        client.cancel().await.unwrap();
    }
}

// ---- the relay as Claude Code runs it: this binary with `channel-relay` ----

mod relay_subprocess {
    use std::collections::HashMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use rmcp::ServiceExt;
    use rmcp::service::RunningService;
    use rmcp::transport::TokioChildProcess;
    use rmcp::{RoleClient, model::CallToolRequestParams};

    use super::*;

    const FLAG_ARGS: [&str; 2] = [
        "--dangerously-load-development-channels",
        "server:yarvis-channel",
    ];

    /// A stand-in for Claude Code: a script named `claude` that runs whatever
    /// follows `--`, so the relay's parent has the command line given before
    /// it. Run by its shebang, it shows in `ps` as `/bin/sh <dir>/claude ...`.
    struct Fixture {
        dir: tempfile::TempDir,
        api: Api,
        port: u16,
    }

    impl Fixture {
        async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let claude = dir.path().join("claude");
            std::fs::write(
                &claude,
                "#!/bin/sh\nwhile [ \"$1\" != \"--\" ]; do shift; done\nshift\n\"$@\"\nexit $?\n",
            )
            .unwrap();
            std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
            let api = Api::new().await;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let app = session_router(&api.state).with_state(api.state.clone());
            tokio::spawn(async move { axum::serve(listener, app).await });
            Self { dir, api, port }
        }

        fn claude(&self) -> PathBuf {
            self.dir.path().join("claude")
        }

        /// A settings file holding `json`. Never the user's real one.
        fn settings(&self, name: &str, json: Value) -> PathBuf {
            let path = self.dir.path().join(name);
            std::fs::write(&path, json.to_string()).unwrap();
            path
        }

        fn settings_on(&self) -> PathBuf {
            self.settings("settings-on.json", json!({ "channelMessaging": true }))
        }

        fn terminal_env(&self, key: &str, agent_command: &str) -> HashMap<String, String> {
            [
                ("YARVIS_CLAUDE_COMMAND", agent_command.to_string()),
                ("YARVIS_SIDECAR_PORT", self.port.to_string()),
                (
                    "YARVIS_ATTENTION_TOKEN",
                    self.api.state.session_tokens.attention.clone(),
                ),
                ("YARVIS_SESSION_KEY", key.to_string()),
                (
                    "YARVIS_SESSION_TOKEN",
                    token_for(&self.api.state.session_tokens.signing_key, key),
                ),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect()
        }

        fn flagged_command() -> String {
            format!("claude {}", FLAG_ARGS.join(" "))
        }
    }

    /// The relay command, run under the fake `claude` with `claude_args` when
    /// given, or straight from this test otherwise.
    fn relay_command(
        claude: Option<(&Path, &[&str])>,
        settings: &Path,
        env: &HashMap<String, String>,
    ) -> tokio::process::Command {
        let relay = env!("CARGO_BIN_EXE_yarvis-server");
        let mut cmd = match claude {
            Some((claude, args)) => {
                let mut cmd = tokio::process::Command::new(claude);
                cmd.args(args).arg("--").arg(relay);
                cmd
            }
            None => tokio::process::Command::new(relay),
        };
        cmd.arg("channel-relay")
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("YARVIS_SETTINGS_PATH", settings)
            .envs(env);
        cmd
    }

    async fn start(cmd: tokio::process::Command) -> RunningService<RoleClient, ()> {
        ().serve(TokioChildProcess::new(cmd).unwrap())
            .await
            .unwrap()
    }

    async fn offers_reply(client: &RunningService<RoleClient, ()>) -> bool {
        client
            .list_all_tools()
            .await
            .unwrap()
            .iter()
            .any(|t| t.name == "reply")
    }

    #[tokio::test]
    async fn polls_for_its_terminal_from_under_a_flagged_claude_and_posts_replies() {
        let f = Fixture::new().await;
        let env = f.terminal_env(KEY, &Fixture::flagged_command());
        let client = start(relay_command(
            Some((&f.claude(), &FLAG_ARGS)),
            &f.settings_on(),
            &env,
        ))
        .await;
        let hub = &f.api.state.channel;
        until(|| hub.listener(KEY).is_some(), "the relay to poll").await;
        // The shell, not this test, is the relay's parent.
        let listener = hub.listener(KEY).unwrap();
        assert_ne!(listener.pid, std::process::id());
        let sent = send_over_channel(hub, KEY, "summarize", &[listener.pid]).unwrap();
        let args = json!({ "message_id": sent.id, "text": "I fixed the parser" });
        let result = client
            .call_tool(
                CallToolRequestParams::new("reply")
                    .with_arguments(args.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_ne!(result.is_error, Some(true));
        assert_eq!(hub.replies(KEY, Some(&sent.id)).len(), 1);
        client.cancel().await.unwrap();
    }

    #[tokio::test]
    async fn stays_idle_when_its_parents_command_line_doesnt_carry_the_flag() {
        let f = Fixture::new().await;
        let key = "ws-claude:22222222-2222-4222-8222-222222222222";
        // Launched straight from this test, whose command line has no flag.
        let env = f.terminal_env(key, &Fixture::flagged_command());
        let client = start(relay_command(None, &f.settings_on(), &env)).await;
        assert!(!offers_reply(&client).await);
        assert!(f.api.state.channel.listener(key).is_none());
        client.cancel().await.unwrap();
    }

    #[tokio::test]
    async fn stays_idle_when_the_flag_only_appears_in_text_after_the_agent_command() {
        let f = Fixture::new().await;
        let key = "ws-claude:33333333-3333-4333-8333-333333333333";
        let env = f.terminal_env(key, "claude --permission-mode auto");
        let prompt = format!("Fix it {}", FLAG_ARGS.join(" "));
        let client = start(relay_command(
            Some((&f.claude(), &["--permission-mode", "auto", &prompt])),
            &f.settings_on(),
            &env,
        ))
        .await;
        assert!(!offers_reply(&client).await);
        assert!(f.api.state.channel.listener(key).is_none());
        client.cancel().await.unwrap();
    }

    #[tokio::test]
    async fn stays_idle_while_channel_messaging_is_off_in_settings_even_with_the_flag() {
        let f = Fixture::new().await;
        let key = "ws-claude:55555555-5555-4555-8555-555555555555";
        let env = f.terminal_env(key, &Fixture::flagged_command());
        let missing = f.dir.path().join("no-such-settings.json");
        let client = start(relay_command(
            Some((&f.claude(), &FLAG_ARGS)),
            &missing,
            &env,
        ))
        .await;
        assert!(!offers_reply(&client).await);
        assert!(f.api.state.channel.listener(key).is_none());
        client.cancel().await.unwrap();
    }

    #[tokio::test]
    async fn reads_the_agent_command_from_settings_when_the_env_doesnt_override_it() {
        let f = Fixture::new().await;
        let key = "ws-claude:44444444-4444-4444-8444-444444444444";
        let settings = f.settings(
            "settings.json",
            json!({ "channelMessaging": true, "agentCommand": Fixture::flagged_command() }),
        );
        let env = f.terminal_env(key, "");
        let client = start(relay_command(
            Some((&f.claude(), &FLAG_ARGS)),
            &settings,
            &env,
        ))
        .await;
        let hub = &f.api.state.channel;
        until(|| hub.listener(key).is_some(), "the relay to poll").await;
        client.cancel().await.unwrap();
    }

    #[tokio::test]
    async fn exits_when_claude_code_closes_its_stdin_so_it_cant_keep_holding_the_channel() {
        let f = Fixture::new().await;
        let env = f.terminal_env(KEY, &Fixture::flagged_command());
        let mut child = relay_command(None, &f.settings_on(), &env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        drop(child.stdin.take());
        let status = tokio::time::timeout(Duration::from_secs(10), child.wait())
            .await
            .expect("the relay to exit")
            .unwrap();
        assert!(status.success());
    }

    #[tokio::test]
    async fn offers_no_tools_to_a_claude_code_started_outside_a_yarvis_terminal() {
        let f = Fixture::new().await;
        let client = start(relay_command(None, &f.settings_on(), &HashMap::new())).await;
        assert!(client.list_all_tools().await.unwrap().is_empty());
        client.cancel().await.unwrap();
    }
}
