//! The Chrome bridge: the extension's native host polls for work and posts answers.
//! Ported from `sidecar/src/browser/`.

pub mod state;

pub use state::BrowserBridge;
