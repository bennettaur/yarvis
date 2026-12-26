//! Heads-down mode: unattended passes that move the user's work along.

pub mod attention;
pub mod auto_approve;
pub mod comment_veto;
pub mod config;
pub mod control;
pub mod conversation;
pub mod decision_memory;
pub mod hub;
pub mod r#loop;
pub mod merge_feedback;
pub mod pass;
pub mod pass_record;
pub mod pass_tools;
pub mod policy;
pub mod prompt;
#[cfg(any(test, feature = "testing"))]
pub mod replay;
pub mod reply_approvals;
pub mod routes;
pub mod routines;
pub mod scorecard;
pub mod service;
pub mod state;
pub mod tools;
pub mod wake;

pub use state::State;
