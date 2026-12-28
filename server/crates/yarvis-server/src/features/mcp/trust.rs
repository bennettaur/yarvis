//! Which MCP servers the user trusts. Only the trust route writes it: nothing
//! that adds or edits a server, no agent tool and no model can.
//!
//! Trust is kept with a hash of how the server was reached when the user gave
//! it, so pointing the same entry somewhere else never carries it over.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::service::{McpServerRow, get_mcp_server, list_mcp_servers};
use crate::AppState;
use crate::error::ApiError;

/// A server as the app shows it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerView {
    #[serde(flatten)]
    pub server: McpServerRow,
    pub trusted: bool,
    /// Sent back to trust the server, so an address changed since isn't trusted unseen.
    pub endpoint_hash: String,
}

/// Identifies what the server's entry connects to: its address or command.
pub fn endpoint_hash(server: &McpServerRow) -> String {
    let endpoint = serde_json::json!([server.transport, server.url, server.command, server.args]);
    Sha256::digest(endpoint.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

async fn trusted_endpoints(db: &PgPool) -> sqlx::Result<HashMap<String, String>> {
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT server_id, endpoint_hash FROM trusted_mcp_servers")
            .fetch_all(db)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, hash)| (id.to_string(), hash))
        .collect())
}

/// Adds the user's trust to each server. None is trusted when it can't be read.
pub async fn with_trust(state: &AppState, servers: Vec<McpServerRow>) -> Vec<McpServerView> {
    let trusted = match state.db.pool() {
        Ok(db) => trusted_endpoints(db).await.unwrap_or_else(|e| {
            tracing::warn!("[mcp] couldn't read which servers are trusted: {e}");
            HashMap::new()
        }),
        Err(_) => HashMap::new(),
    };
    servers
        .into_iter()
        .map(|server| {
            let endpoint_hash = endpoint_hash(&server);
            McpServerView {
                trusted: trusted.get(&server.id) == Some(&endpoint_hash),
                endpoint_hash,
                server,
            }
        })
        .collect()
}

pub async fn view(state: &AppState, server: McpServerRow) -> McpServerView {
    with_trust(state, vec![server]).await.remove(0)
}

/// The servers the user trusts as they are reached now. None when that can't
/// be read, so every tool asks. Another instance can move a server and have it
/// trusted there while this one is still connected to the old address, so a
/// connection has to match too.
pub async fn trusted_server_ids(state: &AppState) -> HashSet<String> {
    let servers = list_mcp_servers(state).await.unwrap_or_else(|e| {
        tracing::warn!("[mcp] couldn't read the servers: {e}");
        Vec::new()
    });
    with_trust(state, servers)
        .await
        .into_iter()
        .filter(|s| s.trusted)
        .filter(|s| {
            let connected = state.mcp.connected_endpoint(&s.server.id);
            connected.is_none_or(|endpoint| endpoint == s.endpoint_hash)
        })
        .map(|s| s.server.id)
        .collect()
}

/// Saves whether the user trusts a server. `seen_endpoint` is the hash they
/// were shown, needed to trust it. `None` when there is no such server.
pub async fn set_server_trust(
    state: &AppState,
    id: &str,
    trusted: bool,
    seen_endpoint: Option<&str>,
) -> Result<Option<McpServerView>, ApiError> {
    let db = state.db.pool()?;
    let Some(server) = get_mcp_server(state, id).await? else {
        return Ok(None);
    };
    if trusted {
        let current = endpoint_hash(&server);
        if seen_endpoint != Some(current.as_str()) {
            return Err(ApiError::conflict(
                "The server's address or command changed since it was shown. Check it and try again.",
            ));
        }
        let server_id = Uuid::parse_str(id)
            .map_err(|_| ApiError::bad_request("the server's id isn't a UUID"))?;
        sqlx::query(
            "INSERT INTO trusted_mcp_servers (server_id, endpoint_hash) VALUES ($1, $2) \
             ON CONFLICT (server_id) DO UPDATE SET endpoint_hash = EXCLUDED.endpoint_hash, \
             trusted_at = now()",
        )
        .bind(server_id)
        .bind(current)
        .execute(db)
        .await?;
    } else {
        forget_server_trust(db, id).await?;
    }
    Ok(Some(view(state, server).await))
}

pub async fn forget_server_trust(db: &PgPool, id: &str) -> sqlx::Result<()> {
    if let Ok(server_id) = Uuid::parse_str(id) {
        sqlx::query("DELETE FROM trusted_mcp_servers WHERE server_id = $1")
            .bind(server_id)
            .execute(db)
            .await?;
    }
    Ok(())
}
