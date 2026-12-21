//! Headless Claude Code, OpenCode and Pi runs: finding the program, building
//! its environment and sandbox, parsing its streamed output and killing its
//! process group. The caller passes in settings; this crate reads none.

pub mod args;
pub mod claude_cli;
pub mod events;
pub mod locked_builder;
pub mod locked_edit_guard;
pub mod opencode;
pub mod pi;
pub mod plugins;
pub mod pricing;
pub mod process;
pub mod sandboxed_cli;
pub mod stream_json;
pub mod text;

pub use events::{AgentRunEvent, AgentRunFinalStatus, SubagentPhase};
