//! Tests for the routes and services ported from the sidecar, one module per
//! sidecar module. One binary for all of them, since each test binary links
//! the whole server.

#[path = "../common/mod.rs"]
mod common;

mod alarms;
mod attention;
mod cc;
mod clipboard;
mod events;
mod google;
mod projects;
mod settings;
mod tasks;
mod todos;
