//! Artifacts the assistant writes: documents and diagrams the user can open and edit.
//! Ported from `sidecar/src/artifacts/`.

pub mod state;
pub mod tools;

pub use state::ArtifactsHub;

use axum::Router;

use crate::AppState;

/// `/api/sidecar/api/artifacts`. Registers no routes until the module is ported, so its paths still reach the sidecar.
pub fn router() -> Router<AppState> {
    Router::new()
}
