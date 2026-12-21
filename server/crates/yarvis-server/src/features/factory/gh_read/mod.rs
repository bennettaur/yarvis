//! `gh` through Yarvis: a factory builder reads its PR, checks, CI logs and
//! issue through the server, which makes each call with the run's read-only
//! installation token. The builder never holds a GitHub token.

pub mod args;
pub mod client;
pub mod route;
