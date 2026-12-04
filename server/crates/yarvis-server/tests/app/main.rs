//! Tests for the routes and services ported from the sidecar, one module per
//! sidecar module. One binary for all of them, since each test binary links
//! the whole server.

#[path = "../common/mod.rs"]
mod common;

mod alarms;
mod attention;
mod cc;
mod clipboard;
mod custom_providers;
mod events;
mod google;
mod memory;
mod omni;
mod projects;
mod provider_context;
mod settings;
mod tasks;
mod todos;
mod voice;
