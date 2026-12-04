//! Azure Boards work items: routes and agent tools.
//! Ported from `sidecar/src/azureBoards/`.

pub mod routes;
pub mod service;
pub mod tools;
pub mod validation;

pub use routes::router;
