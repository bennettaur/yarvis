//! `send_to_workspace_agent`, the one way text is forwarded into a session.
//! These cover it rather than the `send_workspace_instruction` tool around it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use uuid::Uuid;
use yarvis_server::features::channel::state::{ChannelHub, Poll, RelayIdentity};
use yarvis_server::features::workspaces::claude_session::*;
use yarvis_server::features::workspaces::claude_settings::WorkspaceForSettings;

use crate::common::features::Api;

const AGENT_PID: u32 = 4242;

struct Ctx {
    api: Api,
    settings: WorkspaceForSettings,
    _root: tempfile::TempDir,
}

impl Ctx {
    async fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        Self {
            api: Api::new().await,
            settings: WorkspaceForSettings {
                id: Uuid::new_v4().to_string(),
                root_path: PathBuf::from(root.path()),
                repos: Vec::new(),
                denied_tools: Vec::new(),
                code_in_container: false,
                shaping: false,
            },
            _root: root,
        }
    }

    fn key(&self) -> String {
        format!("ws-claude:{}", self.settings.id)
    }

    /// A relay polling for this workspace's agent tab, its parent `pid`.
    fn listening(&self, hub: &ChannelHub, pid: u32) -> Poll {
        let relay = RelayIdentity {
            relay_id: Uuid::new_v4().to_string(),
            pid,
        };
        hub.next(&self.key(), &relay).unwrap()
    }

    async fn send(
        &self,
        channel: Option<&ChannelHub>,
        instruction: &str,
        pids: &[u32],
        typed_only: bool,
        outcome: Result<(), String>,
    ) -> (AgentSendResult, Vec<Vec<u32>>) {
        let typed = Arc::new(Mutex::new(Vec::new()));
        let seen = typed.clone();
        let result = send_to_workspace_agent_with(
            Some(self.api.db()),
            channel,
            AgentWorkspace {
                settings: &self.settings,
                name: "ws",
            },
            instruction,
            SendToAgentOptions {
                agent_pids: pids,
                typed_only,
                event_source: "test",
                event_payload: Map::new(),
            },
            |pids| async move {
                seen.lock().unwrap().push(pids);
                outcome
            },
        )
        .await;
        let typed = typed.lock().unwrap().clone();
        (result, typed)
    }

    async fn sent_events(&self) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT payload FROM events WHERE type = 'workspace.instruction_sent'
               AND payload->>'workspaceId' = $1",
        )
        .bind(&self.settings.id)
        .fetch_all(self.api.db())
        .await
        .unwrap()
    }

    fn settings_written(&self) -> bool {
        self.settings
            .root_path
            .join(".claude/settings.json")
            .exists()
    }
}

#[tokio::test]
async fn hands_the_instruction_to_the_session_with_the_registered_pids() {
    let c = Ctx::new().await;
    let (result, typed) = c.send(None, "commit", &[AGENT_PID], false, Ok(())).await;
    assert_eq!(result, AgentSendResult::Typed);
    assert_eq!(result.to_json(), json!({ "delivered": true, "via": "pty" }));
    assert_eq!(typed, vec![vec![AGENT_PID]]);
}

#[tokio::test]
async fn sends_over_the_channel_when_the_session_listens_there() {
    let c = Ctx::new().await;
    let hub = ChannelHub::default();
    let poll = c.listening(&hub, AGENT_PID);
    let (result, typed) = c
        .send(
            Some(&hub),
            "what did you change?",
            &[AGENT_PID],
            false,
            Ok(()),
        )
        .await;

    let AgentSendResult::Channel { message_id } = &result else {
        panic!("not sent over the channel: {result:?}");
    };
    let delivered = poll.wait().await;
    assert_eq!(delivered.len(), 1);
    assert_eq!(&delivered[0].id, message_id);
    assert_eq!(delivered[0].text, "what did you change?");
    assert!(typed.is_empty());

    // The event records how it went and how long it was, never the text.
    let events = c.sent_events().await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["via"], "channel");
    assert_eq!(events[0]["chars"], "what did you change?".len());
    assert!(!events[0].to_string().contains("what did you change?"));
}

#[tokio::test]
async fn types_while_channel_messaging_is_off() {
    let c = Ctx::new().await;
    let hub = ChannelHub::default();
    let _poll = c.listening(&hub, AGENT_PID);
    let (result, typed) = c
        .send(None, "keep going", &[AGENT_PID], false, Ok(()))
        .await;
    assert_eq!(result, AgentSendResult::Typed);
    assert_eq!(typed.len(), 1);
    assert_eq!(c.sent_events().await[0]["via"], "pty");
}

#[tokio::test]
async fn types_when_the_listening_relays_parent_isnt_a_registered_agent() {
    let c = Ctx::new().await;
    let hub = ChannelHub::default();
    let _poll = c.listening(&hub, 999);
    let (result, typed) = c
        .send(Some(&hub), "keep going", &[AGENT_PID], false, Ok(()))
        .await;
    assert_eq!(result, AgentSendResult::Typed);
    assert_eq!(typed.len(), 1);
}

#[tokio::test]
async fn never_sends_text_a_prompt_reads_as_a_command_over_the_channel() {
    let c = Ctx::new().await;
    let hub = ChannelHub::default();
    let _poll = c.listening(&hub, AGENT_PID);
    for text in ["/compact", "  !rm -rf", "\u{202e}#remember", "@secrets"] {
        let (result, typed) = c.send(Some(&hub), text, &[AGENT_PID], false, Ok(())).await;
        assert_eq!(result, AgentSendResult::Typed, "{text:?}");
        assert_eq!(typed.len(), 1, "{text:?}");
    }
}

#[tokio::test]
async fn types_plain_text_when_asked_to_even_with_a_channel_listening() {
    let c = Ctx::new().await;
    let hub = ChannelHub::default();
    let _poll = c.listening(&hub, AGENT_PID);
    let (result, typed) = c
        .send(Some(&hub), "keep going", &[AGENT_PID], true, Ok(()))
        .await;
    assert_eq!(result, AgentSendResult::Typed);
    assert_eq!(typed, vec![vec![AGENT_PID]]);
}

#[tokio::test]
async fn reads_why_the_core_refused_from_its_message() {
    let c = Ctx::new().await;
    for (error, failure) in [
        (NO_AGENT_SESSION_ERROR, AgentSendFailure::NoSession),
        (AGENT_SESSION_EXITED_ERROR, AgentSendFailure::Exited),
        (AGENT_NOT_RECOGNISED_ERROR, AgentSendFailure::NotRecognised),
        ("instruction is empty", AgentSendFailure::Error),
    ] {
        let (result, _) = c
            .send(
                None,
                "commit",
                &[AGENT_PID],
                false,
                Err(format!("refused: {error}")),
            )
            .await;
        assert_eq!(
            result,
            AgentSendResult::NotDelivered {
                failure,
                error: format!("refused: {error}"),
            }
        );
        assert_eq!(result.to_json()["failure"], failure.as_str());
    }
    // Nothing was delivered, so nothing is logged as sent.
    assert!(c.sent_events().await.is_empty());
}

#[tokio::test]
async fn writes_the_registration_hooks_when_no_session_has_registered_itself() {
    let c = Ctx::new().await;
    c.send(
        None,
        "commit",
        &[],
        false,
        Err(AGENT_NOT_RECOGNISED_ERROR.into()),
    )
    .await;
    let settings: Value = serde_json::from_str(
        &std::fs::read_to_string(c.settings.root_path.join(".claude/settings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        settings["hooks"]["SessionStart"].as_array().unwrap().len(),
        1
    );
}

#[tokio::test]
async fn leaves_the_settings_alone_for_other_refusals_or_a_registered_session() {
    let c = Ctx::new().await;
    c.send(
        None,
        "commit",
        &[],
        false,
        Err("instruction is empty".into()),
    )
    .await;
    assert!(!c.settings_written());
    c.send(
        None,
        "commit",
        &[AGENT_PID],
        false,
        Err(AGENT_NOT_RECOGNISED_ERROR.into()),
    )
    .await;
    assert!(!c.settings_written());
}
