//! The MCP endpoint Yarvis serves to Claude Code sessions, behind its own scoped token.
//! Ported from `sidecar/src/mcpServer/`.

pub mod state;

pub use state::State;
