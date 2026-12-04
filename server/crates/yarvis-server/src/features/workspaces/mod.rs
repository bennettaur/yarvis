//! Workspaces: repos checked out side by side, their agent sessions and PRs.
//! Ported from `sidecar/src/workspaces/`.

pub mod agent_sessions;
pub mod state;

pub use state::State;
