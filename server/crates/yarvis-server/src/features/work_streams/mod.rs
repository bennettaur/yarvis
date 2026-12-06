//! Work streams: what heads-down mode is working on, and watches.
//! Ported from `sidecar/src/workStreams/`.

pub mod quick_task;
pub mod routes;
pub mod service;
pub mod ship;
pub mod tools;
pub mod types;
pub mod watches;

pub use routes::router;
