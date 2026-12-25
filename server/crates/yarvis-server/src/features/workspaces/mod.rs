//! Workspaces: repos checked out side by side, their agent sessions and PRs.

pub mod activity;
pub mod agent_busy;
pub mod agent_session_ingest;
pub mod agent_sessions;
pub mod brief;
pub mod claude_assets;
pub mod claude_session;
pub mod claude_settings;
pub mod disk;
pub mod env_file;
pub mod env_template;
pub mod extra_worktree;
pub mod files;
pub mod harnesses;
pub mod integrity;
pub mod live_sessions;
pub mod mcp_config;
pub mod playbooks;
pub mod poller;
pub mod prs;
pub mod review_comments;
pub mod routes;
pub mod sandbox_paths;
pub mod service;
pub mod session_headers;
pub mod session_routes;
pub mod stack;
pub mod state;
pub mod symlink_scan;
pub mod ticket_draft;
pub mod tools;
pub mod tracker;
pub mod workspace_folder;
pub mod worktrees;

pub use state::State;
