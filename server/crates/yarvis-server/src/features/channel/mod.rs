//! The channel relay: messages to a Claude Code session as channel events, not keystrokes.
//! Ported from `sidecar/src/channel/`.

pub mod state;

pub use state::ChannelHub;
