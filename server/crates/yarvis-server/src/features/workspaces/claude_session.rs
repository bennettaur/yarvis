//! Starting, stopping and talking to a workspace's Claude Code session.
//! Ported from `sidecar/src/workspaces/claudeSession.ts`.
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
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

use super::agent_sessions::{
    ResumeGrant, STOPPED_END_REASON, end_workspace_agent_sessions, find_resumable_with,
    pid_is_alive, reap_and_list_agent_sessions, record_resume_attempt,
};
use crate::AppState;
use crate::features::core::{Core, SpawnAgentSession};
use crate::features::events::{EventType, NewEvent, emit_event};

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
pub fn session_description(remote_control: bool) -> String {
    if remote_control {
        "a remote-controllable Claude Code session (drivable from claude.ai/code or the Claude mobile app by its name, and visible as a live terminal in the Workspaces tab)".into()
    } else {
        "a Claude Code session (visible as a live terminal in the Workspaces tab)".into()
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
pub fn agent_tab_session_key(workspace_id: &str) -> String {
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
    let key = agent_tab_session_key(&workspace_id.to_string());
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
            async move {
                core.resume_agent_session(grant)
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
    let key = agent_tab_session_key(&workspace_id.to_string());
    let sessions = reap_and_list_agent_sessions(db, &[workspace_id], pid_is_alive).await?;
    Ok(sessions
        .get(&workspace_id)
        .into_iter()
        .flatten()
        .filter(|s| s.session_key == key)
        .filter_map(|s| u32::try_from(s.pid).ok())
        .collect())
}
