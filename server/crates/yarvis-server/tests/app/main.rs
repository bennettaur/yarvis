//! Tests for the routes and services ported from the sidecar, one module per
//! sidecar module. One binary for all of them, since each test binary links
//! the whole server.

#[path = "../common/mod.rs"]
mod common;

mod cc;
mod clipboard;
mod events;
mod projects;
mod tasks;
mod todos;
