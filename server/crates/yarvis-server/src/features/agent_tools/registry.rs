//! What the registry knows about the built-ins, read from the same families
//! a turn assembles, so a built-in can't be offered without being registered.
//!
//! The active tool set for a step is computed from registry policy, so a
//! built-in the registry didn't know about would be assembled into the turn
//! and never offered to the model. The meta tools (`search_tools`,
//! `mount_tools`, `unmount_tools`) are not here: they are always present and
//! not user-configurable.

use std::collections::HashMap;
use std::sync::OnceLock;

pub use super::store::{RegistryHit, ToolDescriptor};
use super::store::{StoreError, SyncScope, ToolSource, search_registry_among, sync_tool_set};
use crate::AppState;
use crate::features::chat::builtin_tools::builtin_tool_families;
use crate::features::chat::tool_family::{ToolDeps, ToolFamily, ToolPolicy};
use crate::features::memory::embedder::{Embedder, choose_embedder};

/// What a sync changed, for the startup log line.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SyncCounts {
    pub inserted: usize,
    pub updated: usize,
    pub deleted: usize,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentToolsError {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error("{0}")]
    Embedding(String),
}

impl From<StoreError> for AgentToolsError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Db(e) => Self::Db(e),
            StoreError::Embedding(e) => Self::Embedding(e.to_string()),
        }
    }
}

/// The family that delegates to specialists. No unattended run may delegate,
/// so it never seeds a tool list built from the always-on families.
const DELEGATION_FAMILY: &str = "delegation";

fn metadata_families(state: &AppState) -> Vec<ToolFamily> {
    builtin_tool_families(&ToolDeps::for_metadata(state))
}

/// The registry's descriptors for `families`. A tool's description is the
/// one embedded for search; the schema stays with the tool itself, since
/// built-ins run from the family, never from the registry row.
pub fn descriptors_for(families: &[ToolFamily]) -> Vec<ToolDescriptor> {
    families
        .iter()
        .flat_map(|family| {
            family.tools.iter().map(move |t| {
                let spec = t.tool.spec();
                ToolDescriptor {
                    id: builtin_id_for_name(&spec.name),
                    source: ToolSource::Builtin,
                    server_id: None,
                    name: spec.name.clone(),
                    description: spec.description.clone().unwrap_or_default(),
                    input_schema: None,
                    annotations: None,
                    default_policy: Some(family.policy),
                }
            })
        })
        .collect()
}

/// Each built-in's registry id with its family's name, the category
/// `search_tools` and `mount_tools` group it under.
pub fn categories_for(families: &[ToolFamily]) -> HashMap<String, String> {
    families
        .iter()
        .flat_map(|family| {
            family.tools.iter().map(move |t| {
                (
                    builtin_id_for_name(&t.tool.spec().name),
                    family.name.to_string(),
                )
            })
        })
        .collect()
}

/// [`categories_for`] over every built-in. Fixed for a build, so it is
/// computed once.
pub fn builtin_categories(state: &AppState) -> &'static HashMap<String, String> {
    static CATEGORIES: OnceLock<HashMap<String, String>> = OnceLock::new();
    CATEGORIES.get_or_init(|| categories_for(&metadata_families(state)))
}

pub fn builtin_descriptors(state: &AppState) -> Vec<ToolDescriptor> {
    descriptors_for(&metadata_families(state))
}

/// The built-ins in the always-on families, `delegation` left out. For a
/// scheduled job that names no specialist: it starts from the surface a turn
/// already has, not from every built-in there is, and still filters for
/// what needs an explicit grant.
pub fn always_on_builtin_tool_names(state: &AppState) -> Vec<String> {
    always_on_names(&metadata_families(state))
}

pub fn always_on_names(families: &[ToolFamily]) -> Vec<String> {
    families
        .iter()
        .filter(|f| f.policy == ToolPolicy::Always && f.name != DELEGATION_FAMILY)
        .flat_map(|f| f.tools.iter().map(|t| t.tool.spec().name.clone()))
        .collect()
}

/// A built-in's registry id from the name an agent definition file writes.
pub fn builtin_id_for_name(name: &str) -> String {
    format!("builtin:{name}")
}

pub fn name_for_builtin_id(id: &str) -> &str {
    id.strip_prefix("builtin:").unwrap_or(id)
}

/// Registry ids of every built-in, the set `sync_builtins` writes. Fixed for
/// a build, so it is computed once.
pub fn builtin_tool_ids(state: &AppState) -> &'static [String] {
    static IDS: OnceLock<Vec<String>> = OnceLock::new();
    IDS.get_or_init(|| {
        descriptors_for(&metadata_families(state))
            .into_iter()
            .map(|d| d.id)
            .collect()
    })
}

/// Upserts the built-ins, each seeded with its family's policy. Existing rows
/// keep the policy the user set. Runs at startup and before the Tool Manager
/// first reads the registry.
pub async fn sync_builtins(state: &AppState) -> Result<SyncCounts, AgentToolsError> {
    let db = state
        .db
        .pool()
        .map_err(|e| AgentToolsError::Db(sqlx::Error::Configuration(e.to_string().into())))?;
    let embedder = choose_embedder(state)
        .await
        .map_err(|e| AgentToolsError::Embedding(e.to_string()))?;
    Ok(sync_families(db, &embedder, &metadata_families(state)).await?)
}

/// The `search`-policy tools closest to `query`, best first, only those in
/// `only_ids` when given. What the agent's `search_tools` reads.
pub async fn search_registry(
    state: &AppState,
    query: &str,
    only_ids: Option<&[String]>,
    limit: usize,
) -> Result<Vec<RegistryHit>, AgentToolsError> {
    let db = state
        .db
        .pool()
        .map_err(|e| AgentToolsError::Db(sqlx::Error::Configuration(e.to_string().into())))?;
    let embedder = choose_embedder(state)
        .await
        .map_err(|e| AgentToolsError::Embedding(e.to_string()))?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    Ok(search_registry_among(db, &embedder, query, only_ids, Some(limit)).await?)
}

/// [`sync_builtins`] over the given families, for a test that brings its own.
pub async fn sync_families(
    db: &sqlx::PgPool,
    embedder: &Embedder,
    families: &[ToolFamily],
) -> Result<SyncCounts, StoreError> {
    let scope = SyncScope {
        source: ToolSource::Builtin,
        server_id: None,
        // A family's own policy decides; this covers none.
        default_policy: ToolPolicy::Search,
    };
    sync_tool_set(db, embedder, &descriptors_for(families), &scope).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_a_builtin_id() {
        assert_eq!(name_for_builtin_id("builtin:create_todo"), "create_todo");
        assert_eq!(builtin_id_for_name("create_todo"), "builtin:create_todo");
    }
}
