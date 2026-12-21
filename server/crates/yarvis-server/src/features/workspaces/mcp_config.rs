//! Generates the `.mcp.json` that points a Yarvis-launched Claude Code session
//! at the server's own MCP endpoint, so the session can read and write Yarvis
//! memory and work through the workspace's review comments.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::claude_settings::{read_json_object, write_json_file};
use crate::features::channel::protocol::{CHANNEL_RELAY_ARG, CHANNEL_SERVER_NAME};
pub use crate::features::mcp_server::{MCP_SERVER_NAME, WORKSPACE_HEADER};

/// The port and the scoped MCP token are read from the session's environment
/// (set when the PTY is spawned), never written to disk: the token grants
/// read and write access to the user's memory. The workspace id is no secret,
/// so a session started from any shell in the workspace still reaches its
/// review comments.
///
/// The port stays a variable too, since it changes on every server restart. The
/// defaults let a Claude Code started outside a Yarvis terminal parse the file:
/// it gets a refused connection on port 0.
fn yarvis_server_entry(workspace_id: &str) -> Value {
    json!({
        "type": "http",
        "url": "http://127.0.0.1:${YARVIS_SERVER_PORT:-0}/mcp",
        "headers": {
            "Authorization": "Bearer ${YARVIS_MCP_TOKEN:-}",
            WORKSPACE_HEADER: workspace_id,
            // Tells `ask_user` which terminal a question comes from, and the
            // token proves it.
            "X-Yarvis-Session-Key": "${YARVIS_SESSION_KEY:-}",
            "X-Yarvis-Session-Token": "${YARVIS_SESSION_TOKEN:-}",
        },
    })
}

/// How Claude Code starts the channel relay: a program and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelayCommand {
    pub command: PathBuf,
    pub args: Vec<String>,
}

/// The relay is this same binary run with `channel-relay`.
pub fn current_relay_command() -> std::io::Result<RelayCommand> {
    Ok(RelayCommand {
        command: std::env::current_exe()?,
        args: vec![CHANNEL_RELAY_ARG.to_string()],
    })
}

/// The channel relay's entry. Its environment is listed rather than inherited
/// because Claude Code doesn't promise to pass its own environment to a stdio
/// server. The values are the per-PTY ones the session hooks use, expanded by
/// Claude Code at launch, so nothing secret is written to disk.
fn channel_relay_entry(relay: &RelayCommand) -> Value {
    json!({
        "command": relay.command,
        "args": relay.args,
        "env": {
            "YARVIS_SERVER_PORT": "${YARVIS_SERVER_PORT:-}",
            "YARVIS_ATTENTION_TOKEN": "${YARVIS_ATTENTION_TOKEN:-}",
            "YARVIS_SESSION_KEY": "${YARVIS_SESSION_KEY:-}",
            "YARVIS_SESSION_TOKEN": "${YARVIS_SESSION_TOKEN:-}",
            // The relay compares its session's command line with the agent
            // command, and this override wins over the stored one.
            "YARVIS_CLAUDE_COMMAND": "${YARVIS_CLAUDE_COMMAND:-}",
        },
    })
}

/// `Some` adds the relay; only while channel messaging is on, so a workspace
/// without it has no relay to approve or run.
pub type ChannelRelay<'a> = Option<&'a RelayCommand>;

/// Merges our server entries into any existing `.mcp.json`. The user's other
/// servers and unrelated top-level keys are kept; our entries are recomputed
/// every time, so a re-provision refreshes them rather than stacking.
pub fn build_mcp_config(
    workspace_id: &str,
    existing: &Map<String, Value>,
    relay: ChannelRelay<'_>,
) -> Map<String, Value> {
    let mut servers = existing
        .get("mcpServers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    servers.remove(CHANNEL_SERVER_NAME);
    servers.insert(MCP_SERVER_NAME.into(), yarvis_server_entry(workspace_id));
    if let Some(relay) = relay {
        servers.insert(CHANNEL_SERVER_NAME.into(), channel_relay_entry(relay));
    }
    let mut config = existing.clone();
    config.insert("mcpServers".into(), Value::Object(servers));
    config
}

/// (Re)writes `.mcp.json` at the workspace root. Both launch flows start
/// Claude with cwd = the workspace root, so a project-scoped file here covers
/// them. Best-effort: a corrupt existing file is overwritten and any failure
/// is logged, never fatal to provisioning.
pub fn write_mcp_config(root_path: &Path, workspace_id: &str, relay: ChannelRelay<'_>) {
    let file = root_path.join(".mcp.json");
    let existing = read_json_object(&file, ".mcp.json");
    if let Err(e) = write_json_file(&file, &build_mcp_config(workspace_id, &existing, relay)) {
        tracing::error!("[workspaces] failed to write .mcp.json: {e}");
    }
}

/// Whether `config` holds one of our entries as an earlier release wrote it:
/// a `yarvis` URL, or a channel relay that doesn't start `relay`.
fn has_stale_entry(
    config: &Map<String, Value>,
    workspace_id: &str,
    relay: ChannelRelay<'_>,
) -> bool {
    let servers = config.get("mcpServers");
    let stale_url = servers
        .and_then(|servers| servers.get(MCP_SERVER_NAME))
        .is_some_and(|entry| entry.get("url") != yarvis_server_entry(workspace_id).get("url"));
    let relay_entry = servers.and_then(|servers| servers.get(CHANNEL_SERVER_NAME));
    let stale_relay = match (relay_entry, relay) {
        (Some(entry), Some(relay)) => {
            let current = channel_relay_entry(relay);
            entry.get("command") != current.get("command")
                || entry.get("args") != current.get("args")
        }
        // Channel messaging is off, so the relay goes.
        (Some(_), None) => true,
        (None, _) => false,
    };
    stale_url || stale_relay
}

/// Rewrites the workspace's `.mcp.json` when one of our entries is stale, so
/// the next session reads a current one. Returns whether the file was
/// rewritten.
pub fn refresh_mcp_config(root_path: &Path, workspace_id: &str, relay: ChannelRelay<'_>) -> bool {
    let file = root_path.join(".mcp.json");
    if !file.is_file() {
        return false;
    }
    let existing = read_json_object(&file, ".mcp.json");
    let stale = has_stale_entry(&existing, workspace_id, relay);
    if stale {
        write_mcp_config(root_path, workspace_id, relay);
    }
    stale
}
