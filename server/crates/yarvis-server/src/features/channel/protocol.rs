//! What the relay and the server's `/ingest/channel` routes agree on.
//! Ported from `sidecar/src/channel/protocol.ts`.

/// The subcommand that makes `yarvis-server` run the relay instead of the server.
pub const CHANNEL_RELAY_ARG: &str = "channel-relay";

/// The relay's name in `.mcp.json`, and the one the channel flag names.
pub const CHANNEL_SERVER_NAME: &str = "yarvis-channel";

pub const RELAY_ID_HEADER: &str = "x-yarvis-relay-id";
pub const RELAY_PID_HEADER: &str = "x-yarvis-relay-pid";
