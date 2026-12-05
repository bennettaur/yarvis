//! Issues across GitHub, JIRA and Azure Boards.
//! Ported from `sidecar/src/issues/`.

pub mod clients;
pub mod close;
pub mod routes;
pub mod service;
pub mod status_names;
pub mod tools;
pub mod types;
pub mod validation;

pub use routes::router;
