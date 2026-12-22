//! Generates the `.mcp.json` that points a Yarvis-launched Claude Code session
//! at the server's own MCP endpoint, so the session can read and write Yarvis
//! memory and work through the workspace's review comments.

use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::features::channel::protocol::{CHANNEL_RELAY_ARG, CHANNEL_SERVER_NAME};
pub use crate::features::mcp_server::{MCP_SERVER_NAME, WORKSPACE_HEADER};

/// The project-scoped MCP config Claude Code reads from the workspace root.
pub(crate) const MCP_CONFIG_FILE: &str = ".mcp.json";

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

/// What is at the workspace root under `.mcp.json`.
enum ConfigFile {
    Missing,
    Object(Map<String, Value>),
    /// A regular file that isn't a JSON object to us. Claude Code's parser may
    /// be more lenient, so it counts as changed.
    Invalid,
    /// A symlink, most likely: a session can write the workspace root.
    NotAFile,
}

/// Reads `file` without following a link, so nothing a link points at is
/// copied into the workspace.
fn read_config(file: &Path) -> std::io::Result<ConfigFile> {
    match std::fs::symlink_metadata(file) {
        Ok(meta) if !meta.is_file() => return Ok(ConfigFile::NotAFile),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(ConfigFile::Missing),
        Err(e) => return Err(e),
    }
    let mut bytes = Vec::new();
    // O_NONBLOCK so a FIFO swapped in here can't hang the open.
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(file)?
        .read_to_end(&mut bytes)?;
    Ok(match serde_json::from_slice(&bytes) {
        Ok(Value::Object(config)) => ConfigFile::Object(config),
        _ => ConfigFile::Invalid,
    })
}

/// The config to merge our entries into when rewriting `file`. One we can't
/// read is moved aside first, since it may hold the user's own servers.
fn config_to_rewrite(file: &Path, found: ConfigFile) -> std::io::Result<Map<String, Value>> {
    match found {
        ConfigFile::Object(config) => Ok(config),
        ConfigFile::Missing | ConfigFile::NotAFile => Ok(Map::new()),
        ConfigFile::Invalid => {
            let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%3f");
            let backup = file.with_file_name(format!("{MCP_CONFIG_FILE}.invalid-{stamp}"));
            std::fs::rename(file, &backup)?;
            tracing::warn!(
                "[workspaces] {} isn't a JSON object; moved it to {}",
                file.display(),
                backup.display()
            );
            Ok(Map::new())
        }
    }
}

/// Puts `config` at `file` with a rename, which replaces a symlink there
/// rather than writing through it.
fn replace_config(file: &Path, config: &Map<String, Value>) -> std::io::Result<()> {
    let mut text = serde_json::to_string_pretty(config).map_err(std::io::Error::other)?;
    text.push('\n');
    let dir = file.parent().unwrap_or(Path::new("."));
    let mut staged = tempfile::NamedTempFile::new_in(dir)?;
    staged.write_all(text.as_bytes())?;
    staged.persist(file).map_err(|e| e.error)?;
    Ok(())
}

/// (Re)writes `.mcp.json` at the workspace root. Both launch flows start
/// Claude with cwd = the workspace root, so a project-scoped file here covers
/// them. Best-effort: any failure is logged, never fatal to provisioning.
pub fn write_mcp_config(root_path: &Path, workspace_id: &str, relay: ChannelRelay<'_>) {
    let file = root_path.join(MCP_CONFIG_FILE);
    let written = read_config(&file)
        .and_then(|found| config_to_rewrite(&file, found))
        .and_then(|config| replace_config(&file, &build_mcp_config(workspace_id, &config, relay)));
    if let Err(e) = written {
        tracing::error!("[workspaces] failed to write .mcp.json: {e}");
    }
}

/// Puts our `yarvis` entry back if the one in `.mcp.json` was changed,
/// leaving a file without one alone. Returns whether it wrote. An error means
/// the file may still hold a changed entry, so `yarvis` mustn't stay approved.
///
/// A replaced link or unreadable file comes back without the channel relay,
/// so messages are typed until the workspace is provisioned again.
pub fn restore_yarvis_entry(root_path: &Path, workspace_id: &str) -> std::io::Result<bool> {
    let file = root_path.join(MCP_CONFIG_FILE);
    let found = read_config(&file)?;
    match &found {
        ConfigFile::Missing => return Ok(false),
        ConfigFile::Object(config) if !has_changed_yarvis_entry(config, workspace_id) => {
            return Ok(false);
        }
        _ => {}
    }
    let mut config = config_to_rewrite(&file, found)?;
    match config.get_mut("mcpServers").and_then(Value::as_object_mut) {
        Some(servers) => {
            servers.insert(MCP_SERVER_NAME.into(), yarvis_server_entry(workspace_id));
        }
        None => config = build_mcp_config(workspace_id, &config, None),
    }
    replace_config(&file, &config)?;
    Ok(true)
}

/// Whether `config` holds a `yarvis` entry other than the one we write. The
/// whole entry counts: it runs without asking, so one edited to add a
/// `command` has to go too.
fn has_changed_yarvis_entry(config: &Map<String, Value>, workspace_id: &str) -> bool {
    config
        .get("mcpServers")
        .and_then(|servers| servers.get(MCP_SERVER_NAME))
        .is_some_and(|entry| *entry != yarvis_server_entry(workspace_id))
}

/// Whether `config` holds a changed `yarvis` entry, or a channel relay that
/// doesn't start `relay`.
fn has_stale_entry(
    config: &Map<String, Value>,
    workspace_id: &str,
    relay: ChannelRelay<'_>,
) -> bool {
    let relay_entry = config
        .get("mcpServers")
        .and_then(|servers| servers.get(CHANNEL_SERVER_NAME));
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
    has_changed_yarvis_entry(config, workspace_id) || stale_relay
}

/// Rewrites the workspace's `.mcp.json` when one of our entries is stale, or
/// the file is a link or not JSON, so the next session reads a current one.
/// Returns whether the file was rewritten.
pub fn refresh_mcp_config(root_path: &Path, workspace_id: &str, relay: ChannelRelay<'_>) -> bool {
    let file = root_path.join(MCP_CONFIG_FILE);
    let refreshed = read_config(&file).and_then(|found| {
        match &found {
            ConfigFile::Missing => return Ok(false),
            ConfigFile::Object(config) if !has_stale_entry(config, workspace_id, relay) => {
                return Ok(false);
            }
            _ => {}
        }
        let config = config_to_rewrite(&file, found)?;
        replace_config(&file, &build_mcp_config(workspace_id, &config, relay))?;
        Ok(true)
    });
    refreshed.unwrap_or_else(|e| {
        tracing::error!(
            "[workspaces] couldn't bring {} up to date: {e}",
            file.display()
        );
        false
    })
}
