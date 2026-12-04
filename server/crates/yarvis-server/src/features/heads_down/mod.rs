//! Heads-down mode: unattended passes that move the user's work along.
//! Ported from `sidecar/src/headsDown/`.

pub mod attention;
pub mod auto_approve;
pub mod config;
pub mod control;
pub mod hub;
pub mod r#loop;
pub mod merge_feedback;
pub mod pass;
pub mod pass_record;
pub mod pass_tools;
pub mod policy;
pub mod prompt;
pub mod routes;
pub mod routines;
pub mod service;
pub mod state;
pub mod tools;
pub mod wake;

pub use state::State;
