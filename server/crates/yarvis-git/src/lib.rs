//! Runs git and gh for the server. Every command gets the hardened
//! environment, and a clone or worktree whose git data holds a symlink is
//! refused before git runs on it. Reads no settings and no database.

pub mod diff;
pub mod exec;
pub mod repo;
pub mod runner;
pub mod symlink_scan;

pub use diff::*;
pub use repo::*;
pub use runner::{
    CappedGitFuture, FakeGitRunner, GIT_BASE_ENV, GhRunner, GitError, GitFuture, GitRunOptions,
    GitRunResult, GitRunner, HardenedGitRunner, NETWORK_TIMEOUT, default_git_runner, git,
    git_pinned, git_pinned_bytes, git_pinned_capped, hardened_git_env, refused_result, remote_ref,
};
pub use symlink_scan::{SymlinkFinding, SymlinkHandler, set_symlink_handler, symlink_refusal};
