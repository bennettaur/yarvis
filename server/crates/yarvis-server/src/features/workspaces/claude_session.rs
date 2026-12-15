//! Starting, stopping and talking to a workspace's Claude Code session.
//!
//! The session runs in a PTY keyed `ws-claude:<workspaceId>`, independent of
//! any client, so it can be started headlessly (from Telegram, say) and the
//! frontend attaches to the same live terminal later by id. A session can be
//! given an `instruction` to start on, which is how the issue "Start work"
//! sequence hands over its ticket.
//!
//! `remote_control` adds `--remote-control`, making the session drivable from
//! claude.ai/code or the Claude mobile app. It is off unless the launch came
//! from somewhere the user isn't at the machine.

use std::future::Future;

use futures_util::future::join_all;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::agent_sessions::{
    ResumeGrant, STOPPED_END_REASON, end_workspace_agent_sessions, find_resumable_with,
    pid_is_alive, reap_and_list_agent_sessions, record_resume_attempt,
};
use super::claude_settings::{WorkspaceForSettings, write_claude_settings};
use crate::AppState;
use crate::features::channel::send::{channel_messaging_enabled, send_over_channel};
use crate::features::channel::state::ChannelHub;
use crate::features::core::{Core, SpawnAgentSession};
use crate::features::events::{EventType, NewEvent, emit_event};
use crate::features::factory::app_identity::builder_uses_app;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartClaudeSessionInput {
    /// Workspace the session belongs to; forms the PTY session key.
    pub workspace_id: Uuid,
    /// Directory the session works in (a worktree, or the workspace root).
    pub cwd: String,
    /// Session title shown in claude.ai/code and the mobile app.
    pub name: String,
    pub remote_control: bool,
    /// What the session starts on, appended to the launch line as one quoted
    /// argument. `None` for a session the user drives themselves.
    pub instruction: Option<String>,
    /// Id of the agent harness to launch; `None` is the user's default. The
    /// core refuses an id it doesn't have, or one the user hasn't let the
    /// assistant start.
    pub harness: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSessionResult {
    /// PTY session id the frontend attaches to (`ws-claude:<workspaceId>`).
    pub session_key: String,
}

/// How a tool's description refers to the session it starts. The model relays
/// this to the user as fact, so a turn that won't enable Remote Control must
/// not advertise a session the user can drive from their phone.
pub fn session_description(remote_control: bool) -> &'static str {
    if remote_control {
        "a remote-controllable Claude Code session (drivable from claude.ai/code or the Claude mobile app by its name, and visible as a live terminal in the Workspaces tab)"
    } else {
        "a Claude Code session (visible as a live terminal in the Workspaces tab)"
    }
}

/// What a tool reports back after starting a session. Shares its wording with
/// [`session_description`] so the two can't drift apart.
pub fn session_started_message(name: &str, remote_control: bool) -> String {
    if remote_control {
        format!(
            "Started a remote-controllable Claude Code session in workspace \"{name}\". Open it from claude.ai/code or the Claude mobile app by the name \"{name}\", or view it live in the Workspaces tab."
        )
    } else {
        format!(
            "Started a Claude Code session in workspace \"{name}\". View it live in the Workspaces tab. It is not remotely controllable — say so if the user asks to drive it from elsewhere."
        )
    }
}

/// The PTY id of a workspace's agent tab, which the core and the channel both
/// key by.
pub fn agent_tab_session_key(workspace_id: impl std::fmt::Display) -> String {
    format!("ws-claude:{workspace_id}")
}

/// Asks the core to start the session; answers with the key the frontend
/// attaches to.
pub async fn start_claude_session(
    state: &AppState,
    input: StartClaudeSessionInput,
) -> Result<ClaudeSessionResult, String> {
    let workspace_id = input.workspace_id.to_string();
    Core::new(state)
        .spawn_agent_session(SpawnAgentSession {
            workspace_id: workspace_id.clone(),
            cwd: input.cwd,
            name: input.name,
            remote_control: input.remote_control,
            instruction: input.instruction,
            harness: input.harness,
            github_app: builder_uses_app(state, input.workspace_id).await?,
        })
        .await
        .map_err(|e| e.to_string())?;
    Ok(ClaudeSessionResult {
        session_key: agent_tab_session_key(&workspace_id),
    })
}

/// Best-effort stop of a workspace's Claude session. Its registration is
/// closed first, so a stopped session is never resumed on the next start even
/// when the kill doesn't reach the core. The kill is still attempted when that
/// write fails.
pub async fn stop_claude_session(state: &AppState, workspace_id: Uuid) -> Result<(), String> {
    let key = agent_tab_session_key(workspace_id);
    // The session's replies go with it, so an archived workspace's don't linger.
    state.channel.forget(&key);
    let ended = match state.db.pool() {
        Ok(db) => end_workspace_agent_sessions(db, workspace_id, STOPPED_END_REASON, Some(&key))
            .await
            .map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    let killed = Core::new(state)
        .kill_agent_session(&workspace_id.to_string())
        .await
        .map_err(|e| e.to_string());
    ended.and(killed)
}

/// Relaunches, with `--resume`, the agent-tab session each active workspace
/// had running when the server last went away. Called once at startup: the
/// frontend starts a fresh session when it opens a workspace with none, and
/// the core keeps whichever spawn takes the tab first.
pub async fn resume_agent_sessions(state: &AppState) {
    let Ok(db) = state.db.pool() else {
        return;
    };
    let core = Core::new(state);
    resume_agent_sessions_with(
        db,
        |grant| {
            let core = core.clone();
            let state = state.clone();
            async move {
                let github_app = match Uuid::parse_str(grant.workspace_id()) {
                    Ok(id) => builder_uses_app(&state, id).await?,
                    Err(_) => false,
                };
                core.resume_agent_session(grant, github_app)
                    .await
                    .map_err(|e| e.to_string())
            }
        },
        pid_is_alive,
    )
    .await;
}

/// [`resume_agent_sessions`] with the launch and the liveness check injected.
/// Every launch is sent at once, so a core that stops answering holds startup
/// for one timeout, not one per session.
pub async fn resume_agent_sessions_with<F, Fut>(
    db: &PgPool,
    resume: F,
    is_alive: impl Fn(i32) -> bool,
) where
    F: Fn(ResumeGrant) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let grants = match find_resumable_with(db, is_alive).await {
        Ok(grants) => grants,
        Err(e) => {
            tracing::error!("[workspaces] could not look for agent sessions to resume: {e}");
            return;
        }
    };
    if grants.is_empty() {
        return;
    }
    tracing::info!(
        "[workspaces] found {} agent session(s) cut off by a restart",
        grants.len()
    );
    join_all(
        grants
            .into_iter()
            .map(|grant| resume_one(db, grant, &resume)),
    )
    .await;
}

/// Relaunches one cut-off session and records the attempt. Never fails, so
/// one workspace's failure can't end the sweep while the others still launch.
async fn resume_one<F, Fut>(db: &PgPool, grant: ResumeGrant, resume: &F)
where
    F: Fn(ResumeGrant) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let attempt = grant.attempt();
    let name = grant.workspace_name().to_string();
    let launched = match resume(grant).await {
        Ok(()) => true,
        Err(e) => {
            tracing::error!(
                "[workspaces] could not resume the agent session for {}: {e}",
                attempt.workspace_id
            );
            false
        }
    };
    if let Err(e) = record_resume_attempt(db, &attempt, launched).await {
        tracing::error!(
            "[workspaces] recording the resume of {}: {e}",
            attempt.workspace_id
        );
    }
    if !launched {
        return;
    }
    emit_event(
        db,
        NewEvent {
            source: Some("workspaces"),
            payload: Some(json!({
                "workspaceId": attempt.workspace_id,
                "name": name,
                "resumed": true,
                "remoteControl": false,
            })),
            ..NewEvent::new(EventType::WorkspaceSessionStarted)
        },
    )
    .await;
}

/// The start of the core's refusal when neither a registered pid nor the
/// agent's executable name identifies what holds the prompt.
pub const AGENT_NOT_RECOGNISED_ERROR: &str =
    "the configured agent is not what is reading that session's prompt";
/// The core's refusal when the workspace has no agent tab at all.
pub const NO_AGENT_SESSION_ERROR: &str = "no agent session is running for that workspace";
/// The core's refusal when the agent tab's shell has itself exited. The dead
/// session still holds the tab's id, so a spawn is discarded until it is
/// killed.
pub const AGENT_SESSION_EXITED_ERROR: &str = "the agent session has exited";

/// Characters the core turns into spaces before it checks an instruction's
/// first character (`pty::guards::is_unsafe_name_char`), plus whitespace.
fn is_leading_ignored(c: char) -> bool {
    c.is_whitespace()
        || c.is_control()
        || matches!(c,
            '\u{2028}' | '\u{2029}' | '\u{200e}' | '\u{200f}'
            | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// True when the core would refuse `text` as opening with a command prefix:
/// `!` is bash mode, `/` a slash command, `#` a memory write and `@` a file
/// mention.
pub fn opens_with_command_prefix(text: &str) -> bool {
    matches!(
        text.trim_start_matches(is_leading_ignored).chars().next(),
        Some('!' | '#' | '/' | '@')
    )
}

/// Pids of the Claude sessions registered in a workspace's agent tab, oldest
/// first.
pub async fn agent_tab_pids(db: &PgPool, workspace_id: Uuid) -> sqlx::Result<Vec<u32>> {
    let key = agent_tab_session_key(workspace_id);
    let sessions = reap_and_list_agent_sessions(db, &[workspace_id], pid_is_alive).await?;
    Ok(sessions
        .get(&workspace_id)
        .into_iter()
        .flatten()
        .filter(|s| s.session_key == key)
        .filter_map(|s| u32::try_from(s.pid).ok())
        .collect())
}

/// Types an instruction at a workspace session's prompt and submits it, so an
/// already-running agent can be given follow-up work without a new session.
///
/// The core refuses to send unless the agent, rather than the bare shell the
/// session was launched from, is reading the prompt, and it strips the control
/// characters that would submit a partial instruction. Both matter because the
/// instruction is composed by a model from text an outside party can
/// influence. `agent_pids` are the pids registered for the agent tab
/// ([`agent_tab_pids`]); the core counts one that leads the PTY's foreground
/// process group as the agent.
pub async fn send_session_instruction(
    state: &AppState,
    workspace_id: Uuid,
    instruction: &str,
    agent_pids: &[u32],
) -> Result<(), String> {
    Core::new(state)
        .send_instruction(&workspace_id.to_string(), instruction, agent_pids)
        .await
        .map_err(|e| e.to_string())
}

/// Types an allowed slash command at a workspace session's prompt. Kept apart
/// from [`send_session_instruction`], which refuses a leading `/`, so the core
/// can check the command against an allowlist only the user edits. `command`
/// is the name without its `/`.
pub async fn send_session_slash_command(
    state: &AppState,
    workspace_id: Uuid,
    command: &str,
    arguments: Option<&str>,
    agent_pids: &[u32],
) -> Result<(), String> {
    Core::new(state)
        .send_slash_command(&workspace_id.to_string(), command, arguments, agent_pids)
        .await
        .map_err(|e| e.to_string())
}

/// Why an instruction didn't reach the agent, read from the core's refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSendFailure {
    /// The workspace has no agent tab; a fresh spawn would take it.
    NoSession,
    /// The tab's shell exited; its dead session still holds the id.
    Exited,
    /// Something other than a recognised agent holds the prompt.
    NotRecognised,
    Error,
}

impl AgentSendFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoSession => "no_session",
            Self::Exited => "exited",
            Self::NotRecognised => "not_recognised",
            Self::Error => "error",
        }
    }

    fn of(error: &str) -> Self {
        if error.contains(NO_AGENT_SESSION_ERROR) {
            Self::NoSession
        } else if error.contains(AGENT_SESSION_EXITED_ERROR) {
            Self::Exited
        } else if error.contains(AGENT_NOT_RECOGNISED_ERROR) {
            Self::NotRecognised
        } else {
            Self::Error
        }
    }
}

/// How a send to a workspace's agent went. Delivered means the agent got the
/// text, never that it acted on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentSendResult {
    /// Typed at the agent tab's prompt.
    Typed,
    /// Handed to the session's channel relay; replies come back under
    /// `message_id`.
    Channel { message_id: String },
    NotDelivered {
        failure: AgentSendFailure,
        error: String,
    },
}

impl AgentSendResult {
    pub fn delivered(&self) -> bool {
        !matches!(self, Self::NotDelivered { .. })
    }

    /// The JSON shape callers read: `{ delivered, via, messageId? }` or
    /// `{ delivered: false, failure, error }`.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Typed => json!({ "delivered": true, "via": "pty" }),
            Self::Channel { message_id } => {
                json!({ "delivered": true, "via": "channel", "messageId": message_id })
            }
            Self::NotDelivered { failure, error } => {
                json!({ "delivered": false, "failure": failure.as_str(), "error": error })
            }
        }
    }
}

/// The workspace a send goes to: its settings view, so the registration hooks
/// can be written, and its name for the event log.
pub struct AgentWorkspace<'a> {
    pub settings: &'a WorkspaceForSettings,
    pub name: &'a str,
}

pub struct SendToAgentOptions<'a> {
    /// From [`agent_tab_pids`], which the caller has usually read already.
    pub agent_pids: &'a [u32],
    /// Skips the channel, for text that has to be typed (a slash command).
    pub typed_only: bool,
    pub event_source: &'a str,
    /// Added to the `workspace.instruction_sent` event's payload.
    pub event_payload: Map<String, Value>,
}

/// Gives an instruction to a workspace's agent and records that it did, shared
/// by every caller that forwards text into a session so they all keep the same
/// rules. It goes over the session's channel when one is listening and the
/// user switched channel messaging on, where it arrives as its own turn and
/// can't land in a dialog or a half-typed prompt, and is typed at the agent
/// tab otherwise.
pub async fn send_to_workspace_agent(
    state: &AppState,
    workspace: AgentWorkspace<'_>,
    instruction: &str,
    opts: SendToAgentOptions<'_>,
) -> AgentSendResult {
    let channel = channel_messaging_enabled(state).then_some(&state.channel);
    let workspace_id = workspace.settings.id.clone();
    send_to_workspace_agent_with(
        state.db.pool().ok(),
        channel,
        workspace,
        instruction,
        opts,
        |pids| async move {
            let id = Uuid::parse_str(&workspace_id).map_err(|e| e.to_string())?;
            send_session_instruction(state, id, instruction, &pids).await
        },
    )
    .await
}

/// [`send_to_workspace_agent`] with the channel and the typed send injected.
/// `channel` is `None` while channel messaging is off.
///
/// The event logs the instruction's length, not its text: it can be composed
/// from data an outside party influenced, and the event log is read back into
/// later prompts.
///
/// On the typed path, when the core can't tell what holds the prompt and
/// nothing has registered, the agent most likely predates the workspace's
/// registration hooks; writing them now means a restarted session registers.
pub async fn send_to_workspace_agent_with<F, Fut>(
    db: Option<&PgPool>,
    channel: Option<&ChannelHub>,
    workspace: AgentWorkspace<'_>,
    instruction: &str,
    opts: SendToAgentOptions<'_>,
    send: F,
) -> AgentSendResult
where
    F: FnOnce(Vec<u32>) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    // Text the prompt would read as a command stays on the typed path, where
    // the core refuses it, so a channel message can't carry a command the
    // typed path would refuse.
    let must_be_typed = opts.typed_only || opens_with_command_prefix(instruction);
    let session_key = agent_tab_session_key(&workspace.settings.id);
    let over_channel = channel
        .filter(|_| !must_be_typed)
        .and_then(|hub| send_over_channel(hub, &session_key, instruction, opts.agent_pids));

    let result = match over_channel {
        Some(message) => AgentSendResult::Channel {
            message_id: message.id,
        },
        None => match send(opts.agent_pids.to_vec()).await {
            Ok(()) => AgentSendResult::Typed,
            Err(error) => {
                let failure = AgentSendFailure::of(&error);
                if failure == AgentSendFailure::NotRecognised && opts.agent_pids.is_empty() {
                    write_claude_settings(workspace.settings);
                }
                return AgentSendResult::NotDelivered { failure, error };
            }
        },
    };

    if let Some(db) = db {
        let mut payload = Map::new();
        payload.insert("workspaceId".into(), json!(workspace.settings.id));
        payload.insert("name".into(), json!(workspace.name));
        payload.insert("chars".into(), json!(instruction.encode_utf16().count()));
        payload.insert(
            "via".into(),
            json!(match result {
                AgentSendResult::Channel { .. } => "channel",
                _ => "pty",
            }),
        );
        payload.extend(opts.event_payload);
        emit_event(
            db,
            NewEvent {
                source: Some(opts.event_source),
                payload: Some(Value::Object(payload)),
                ..NewEvent::new(EventType::WorkspaceInstructionSent)
            },
        )
        .await;
    }
    result
}
