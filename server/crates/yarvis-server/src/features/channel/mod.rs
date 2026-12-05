//! The channel relay: messages to a Claude Code session as channel events, not keystrokes.
//! Ported from `sidecar/src/channel/`.

pub mod protocol;
pub mod relay;
pub mod routes;
pub mod send;
pub mod state;

pub use routes::router;
pub use send::channel_messaging_enabled;
pub use state::ChannelHub;
