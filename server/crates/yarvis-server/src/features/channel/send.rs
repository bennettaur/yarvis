//! When a message may go over the channel instead of being typed.
//! Ported from `sidecar/src/channel/send.ts`.

use super::protocol::CHANNEL_SERVER_NAME;
use super::state::{ChannelHub, ChannelMessage};
use crate::AppState;

const DEV_CHANNELS_FLAG: &str = "--dangerously-load-development-channels";

/// True when an agent command launches sessions that listen to the relay.
/// Claude Code runs the relay either way, since it is in `.mcp.json`, but only
/// delivers its events with this flag.
pub fn agent_command_loads_channel(command: Option<&str>) -> bool {
    let parts: Vec<&str> = command
        .unwrap_or("")
        .split_whitespace()
        .flat_map(|part| part.split('='))
        .collect();
    parts.contains(&DEV_CHANNELS_FLAG)
        && parts.contains(&format!("server:{CHANNEL_SERVER_NAME}").as_str())
}

/// True when a process's command line (`ps -o args=`) begins with the agent
/// command, word for word, and that command loads the channel.
/// - Only the command's own words count. `ps` joins argv with spaces, so a
///   flag inside a later argument, such as the workspace name the core passes
///   to `--remote-control` (which can come from an issue title), would
///   otherwise read as real.
/// - The program matches by file name as argv[0], or as argv[1] when another
///   program runs it, as an interpreter runs a script. Which program that is
///   isn't checked: the pid must also be one the SessionStart hook registered.
/// - An agent command with quoting or env assignments never matches, so its
///   sessions are typed into instead.
pub fn launched_from_channel_command(process_args: &str, agent_command: &str) -> bool {
    if !agent_command_loads_channel(Some(agent_command)) {
        return false;
    }
    let file_name = |word: &str| word.rsplit('/').next().unwrap_or("").to_string();
    let mut command = agent_command.split_whitespace();
    let program = command.next().unwrap_or("");
    let command_args: Vec<&str> = command.collect();
    let args: Vec<&str> = process_args.split_whitespace().collect();
    let Some(start) = args
        .iter()
        .take(2)
        .position(|arg| file_name(arg) == file_name(program))
    else {
        return false;
    };
    command_args
        .iter()
        .enumerate()
        .all(|(i, arg)| args.get(start + 1 + i) == Some(arg))
}

/// Whether channel messaging is switched on in Settings. The user's switch
/// (`channelMessaging`), which nothing an agent can reach writes, so the
/// assistant can't turn it on for itself. Unset means off.
pub fn channel_messaging_enabled(state: &AppState) -> bool {
    state.settings.snapshot().channel_messaging == Some(true)
}

/// Hands `text` to the session's relay. `None` when nothing that would deliver
/// it is listening, so the caller types into the PTY instead. Two things must
/// hold:
/// - a relay is live for that terminal. A relay only polls after checking
///   that its Claude Code was launched with the channel flag, since a message
///   to a session without it is dropped;
/// - its parent is a Claude Code the workspace's SessionStart hook registered.
///
/// The relay reports its own pid, and the server can't check it. Any process
/// in the terminal holds the session token, so while no relay owns the
/// channel, one could claim a registered pid and take its messages. That
/// process already runs as the user and could type at the prompt instead, and
/// what it replies is read as untrusted text.
pub fn send_over_channel(
    hub: &ChannelHub,
    session_key: &str,
    text: &str,
    agent_pids: &[u32],
) -> Option<ChannelMessage> {
    let listener = hub.listener(session_key)?;
    if !agent_pids.contains(&listener.pid) {
        return None;
    }
    hub.send(session_key, text)
}
