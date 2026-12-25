//! Specialists: the agents chat can delegate to, defined as markdown files.

pub mod catalog;
pub mod create;
pub mod decide;
pub mod decision_records;
pub mod files;
pub mod frontmatter;
mod playground;
pub mod research;
mod routes;
pub mod run;
pub mod state;
pub mod tools;

pub use run::{RunSpecialist, SpecialistRun, run_specialist, run_specialist_definition};
pub use state::State;

use std::collections::HashSet;
use std::sync::Arc;

use axum::Router;

use self::catalog::{
    SpecialistCatalog, SpecialistDefinition, SpecialistKind, SpecialistMatch, find_in, load_catalog,
};
use crate::AppState;
use crate::features::chat::builtin_tools::builtin_tool_families;
use crate::features::chat::tool_family::ToolDeps;

/// `/api/sidecar/api/specialists`.
pub fn router() -> Router<AppState> {
    routes::router()
}

/// `/api/sidecar/api/decision-playground`.
pub fn decision_playground_router() -> Router<AppState> {
    playground::router()
}

/// `/api/sidecar/api/decision-records`.
pub fn decision_records_router() -> Router<AppState> {
    decision_records::router()
}

/// Every built-in tool name, which a definition's `tools:` is checked against.
pub fn known_tools(state: &AppState) -> HashSet<String> {
    builtin_tool_families(&ToolDeps::for_metadata(state))
        .iter()
        .flat_map(|family| family.tools.iter().map(|t| t.tool.spec().name.clone()))
        .collect()
}

/// The loaded catalogue, read from disk on first use.
pub async fn catalog(state: &AppState) -> Arc<SpecialistCatalog> {
    let mut cache = state.agents.cache.lock().await;
    if let Some(catalog) = cache.as_ref() {
        return catalog.clone();
    }
    let loaded = Arc::new(load_catalog(&state.agents.dir, &known_tools(state)).await);
    *cache = Some(loaded.clone());
    loaded
}

/// Re-reads the folder, for after the user edits a file.
pub async fn reload_catalog(state: &AppState) -> Arc<SpecialistCatalog> {
    let mut cache = state.agents.cache.lock().await;
    let loaded = Arc::new(load_catalog(&state.agents.dir, &known_tools(state)).await);
    *cache = Some(loaded.clone());
    loaded
}

pub async fn list_specialists(
    state: &AppState,
    enabled_only: bool,
    kind: Option<SpecialistKind>,
) -> Vec<SpecialistDefinition> {
    catalog(state)
        .await
        .specialists
        .iter()
        .filter(|s| (!enabled_only || s.enabled) && kind.is_none_or(|k| s.kind == k))
        .cloned()
        .collect()
}

/// Resolves a name the way the user would write it, case-insensitively.
pub async fn find_specialist(state: &AppState, name: &str) -> Option<SpecialistDefinition> {
    find_in(&catalog(state).await.specialists, name).cloned()
}

pub async fn search_specialists(state: &AppState, query: &str) -> Vec<SpecialistMatch> {
    catalog::search_specialists(&catalog(state).await.specialists, query, 5)
}
