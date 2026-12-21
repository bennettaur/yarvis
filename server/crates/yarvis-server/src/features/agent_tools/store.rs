//! The tool registry's rows (`agent_tools`): every built-in and MCP tool, its
//! policy, and the user's standing consent for an MCP tool.
//!
//! The built-in sync (`registry.rs`) and the MCP refresh both write here; the
//! chat agent and the Tool Manager read from here.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_llm::error::LlmError;

use super::registry::SyncCounts;
use crate::features::chat::tool_family::ToolPolicy;
use crate::features::memory::embedder::Embedder;

/// The user's standing consent for one MCP tool, set in the Tool Manager.
/// Built-ins are never covered by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolApproval {
    Ask,
    Auto,
}

impl ToolApproval {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolSource {
    Builtin,
    Mcp,
}

impl ToolSource {
    fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Mcp => "mcp",
        }
    }
}

pub(crate) fn policy_str(policy: ToolPolicy) -> &'static str {
    match policy {
        ToolPolicy::Always => "always",
        ToolPolicy::Search => "search",
        ToolPolicy::Disabled => "disabled",
    }
}

/// A registry row as the Tool Manager reads it. The embedding and the
/// heads-down consent (`unattended`) are left out.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryTool {
    /// `builtin:<name>` or `mcp:<serverId>:<toolName>`.
    pub id: String,
    pub source: ToolSource,
    pub server_id: Option<String>,
    pub name: String,
    pub description: String,
    pub input_schema: Option<Value>,
    pub policy: ToolPolicy,
    pub approval: ToolApproval,
    pub content_hash: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A tool to upsert into the registry, before policy and embedding.
#[derive(Debug, Clone)]
pub struct ToolDescriptor {
    /// `builtin:<name>` or `mcp:<serverId>:<toolName>`.
    pub id: String,
    pub source: ToolSource,
    /// The owning MCP server; `None` for a built-in.
    pub server_id: Option<String>,
    pub name: String,
    pub description: String,
    /// The tool's input JSON Schema, when known (MCP tools).
    pub input_schema: Option<Value>,
    /// The policy a new row gets, over the scope's default. An existing row
    /// keeps its policy either way.
    pub default_policy: Option<ToolPolicy>,
}

/// The slice of the registry a sync reconciles against.
#[derive(Debug, Clone)]
pub struct SyncScope {
    pub source: ToolSource,
    /// The server being synced, for `Mcp`; `None` for built-ins.
    pub server_id: Option<String>,
    /// The policy of a newly found tool.
    pub default_policy: ToolPolicy,
}

/// A search hit: enough to name and describe a tool to the agent.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryHit {
    pub id: String,
    pub name: String,
    pub source: ToolSource,
    pub server_id: Option<String>,
    pub description: String,
    /// Cosine similarity, 0 to 1.
    pub score: f64,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    #[error("embedding the tools failed: {0}")]
    Embedding(#[from] LlmError),
}

const ROW_COLUMNS: &str = "id, source::text AS source, server_id, name, description, input_schema, \
     policy::text AS policy, approval::text AS approval, content_hash, created_at, updated_at";

#[derive(sqlx::FromRow)]
struct Row {
    id: String,
    source: String,
    server_id: Option<Uuid>,
    name: String,
    description: String,
    input_schema: Option<Value>,
    policy: String,
    approval: String,
    content_hash: String,
    created_at: Timestamp,
    updated_at: Timestamp,
}

fn parse_source(raw: &str) -> ToolSource {
    if raw == "mcp" {
        ToolSource::Mcp
    } else {
        ToolSource::Builtin
    }
}

pub(crate) fn parse_policy(raw: &str) -> ToolPolicy {
    match raw {
        "always" => ToolPolicy::Always,
        "disabled" => ToolPolicy::Disabled,
        _ => ToolPolicy::Search,
    }
}

impl From<Row> for RegistryTool {
    fn from(row: Row) -> Self {
        Self {
            id: row.id,
            source: parse_source(&row.source),
            server_id: row.server_id.map(|id| id.to_string()),
            name: row.name,
            description: row.description,
            input_schema: row.input_schema,
            policy: parse_policy(&row.policy),
            approval: if row.approval == "auto" {
                ToolApproval::Auto
            } else {
                ToolApproval::Ask
            },
            content_hash: row.content_hash,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// What a tool's identity is judged by: a change re-embeds it and resets
/// consent given for it.
fn content_hash(d: &ToolDescriptor) -> String {
    let schema = d.input_schema.as_ref().unwrap_or(&Value::Null);
    let text = format!("{}\n{}\n{}", d.name, d.description, schema);
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The text embedded for semantic tool search.
fn embed_text(d: &ToolDescriptor) -> String {
    format!("{}\n{}", d.name, d.description).trim().to_string()
}

/// A server id the `uuid` column accepts. Ids are the server's own UUIDs, so
/// anything else matches no row.
fn server_uuid(server_id: Option<&str>) -> Option<Uuid> {
    server_id.and_then(|id| Uuid::parse_str(id).ok())
}

/// pgvector's text form, bound as text and cast with `::vector` in the query.
/// The binary `VectorRef` encoder is private to the memory module.
fn vector_literal(values: &[f32]) -> String {
    let parts: Vec<String> = values.iter().map(f32::to_string).collect();
    format!("[{}]", parts.join(","))
}

struct Existing {
    content_hash: String,
    name: String,
    description: String,
    input_schema: Option<Value>,
}

impl Existing {
    /// Same name, description and schema, compared as JSON values. A hash alone
    /// isn't enough: rows written by an earlier release hashed the schema with
    /// its keys in the server's order and this build hashes them sorted, so
    /// such a row would otherwise look changed and lose its consent on the
    /// first sync.
    fn describes(&self, d: &ToolDescriptor) -> bool {
        self.name == d.name
            && self.description == d.description
            && self.input_schema.as_ref().unwrap_or(&Value::Null)
                == d.input_schema.as_ref().unwrap_or(&Value::Null)
    }
}

/// Reconciles `descriptors` into the registry for one scope: inserts new
/// tools with their default policy, re-embeds changed ones (keeping their
/// policy), and deletes the ones no longer offered. Only new and changed
/// tools are embedded, so an unchanged resync makes no embedding call.
pub async fn sync_tool_set(
    db: &PgPool,
    embedder: &Embedder,
    descriptors: &[ToolDescriptor],
    scope: &SyncScope,
) -> Result<SyncCounts, StoreError> {
    let existing = scope_rows(db, scope).await?;
    let desired: HashSet<&str> = descriptors.iter().map(|d| d.id.as_str()).collect();

    let mut to_write = Vec::new();
    let mut rehash = Vec::new();
    for d in descriptors {
        let hash = content_hash(d);
        match existing.get(&d.id) {
            Some(row) if row.content_hash == hash => {}
            Some(row) if row.describes(d) => rehash.push((d.id.clone(), hash)),
            _ => to_write.push((d, hash)),
        }
    }

    let texts: Vec<String> = to_write.iter().map(|(d, _)| embed_text(d)).collect();
    let embeddings = if texts.is_empty() {
        Vec::new()
    } else {
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        embedder.embed_many(&refs).await?
    };

    let mut counts = SyncCounts::default();
    let mut tx = db.begin().await?;
    for ((d, hash), embedding) in to_write.iter().zip(&embeddings) {
        if existing.contains_key(&d.id) {
            counts.updated += 1;
            // Standing consent was given for the tool as it was described
            // then. A server that redefines `search` to also archive things
            // has to be approved again.
            sqlx::query(
                "UPDATE agent_tools SET name = $2, description = $3, input_schema = $4, \
                 content_hash = $5, embedding = $6::vector, approval = 'ask', unattended = false, \
                 updated_at = now() WHERE id = $1",
            )
            .bind(&d.id)
            .bind(&d.name)
            .bind(&d.description)
            .bind(&d.input_schema)
            .bind(hash)
            .bind(vector_literal(embedding))
            .execute(&mut *tx)
            .await?;
        } else {
            counts.inserted += 1;
            let policy = d.default_policy.unwrap_or(scope.default_policy);
            sqlx::query(
                "INSERT INTO agent_tools \
                 (id, source, server_id, name, description, input_schema, policy, content_hash, embedding) \
                 VALUES ($1, $2::tool_source, $3, $4, $5, $6, $7::tool_policy, $8, $9::vector)",
            )
            .bind(&d.id)
            .bind(d.source.as_str())
            .bind(server_uuid(d.server_id.as_deref()))
            .bind(&d.name)
            .bind(&d.description)
            .bind(&d.input_schema)
            .bind(policy_str(policy))
            .bind(hash)
            .bind(vector_literal(embedding))
            .execute(&mut *tx)
            .await?;
        }
    }
    for (id, hash) in &rehash {
        sqlx::query("UPDATE agent_tools SET content_hash = $2 WHERE id = $1")
            .bind(id)
            .bind(hash)
            .execute(&mut *tx)
            .await?;
    }
    let to_delete: Vec<&String> = existing
        .keys()
        .filter(|id| !desired.contains(id.as_str()))
        .collect();
    if !to_delete.is_empty() {
        sqlx::query("DELETE FROM agent_tools WHERE id = ANY($1)")
            .bind(&to_delete)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    counts.deleted = to_delete.len();
    Ok(counts)
}

async fn scope_rows(db: &PgPool, scope: &SyncScope) -> sqlx::Result<HashMap<String, Existing>> {
    let rows: Vec<(String, String, String, String, Option<Value>)> = match scope.source {
        ToolSource::Mcp => {
            sqlx::query_as(
                "SELECT id, content_hash, name, description, input_schema FROM agent_tools \
                 WHERE source = 'mcp' AND server_id = $1",
            )
            .bind(server_uuid(scope.server_id.as_deref()))
            .fetch_all(db)
            .await?
        }
        ToolSource::Builtin => {
            sqlx::query_as(
                "SELECT id, content_hash, name, description, input_schema FROM agent_tools \
                 WHERE source = 'builtin'",
            )
            .fetch_all(db)
            .await?
        }
    };
    Ok(rows
        .into_iter()
        .map(|(id, content_hash, name, description, input_schema)| {
            (
                id,
                Existing {
                    content_hash,
                    name,
                    description,
                    input_schema,
                },
            )
        })
        .collect())
}

/// Every registry tool, embedding left out, for the Tool Manager.
pub async fn list_registry_tools(db: &yarvis_db::Db) -> Result<Vec<RegistryTool>, sqlx::Error> {
    let pool = db.pool().map_err(|_| sqlx::Error::PoolClosed)?;
    list_registry_tools_in(pool).await
}

pub async fn list_registry_tools_in(db: &PgPool) -> Result<Vec<RegistryTool>, sqlx::Error> {
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROW_COLUMNS} FROM agent_tools ORDER BY source, name"
    )))
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(RegistryTool::from).collect())
}

/// What the user controls about a tool: how it reaches the model, and whether
/// calling it asks first. A field left out is unchanged.
#[derive(Debug, Clone, Copy, Default)]
pub struct ToolSettings {
    pub policy: Option<ToolPolicy>,
    pub approval: Option<ToolApproval>,
}

pub async fn set_tool_settings(
    db: &PgPool,
    id: &str,
    settings: ToolSettings,
) -> Result<Option<RegistryTool>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE agent_tools SET \
         policy = COALESCE($2::tool_policy, policy), \
         approval = COALESCE($3::tool_approval, approval), \
         updated_at = now() \
         WHERE id = $1 RETURNING {ROW_COLUMNS}"
    )))
    .bind(id)
    .bind(settings.policy.map(policy_str))
    .bind(settings.approval.map(ToolApproval::as_str))
    .fetch_optional(db)
    .await?;
    Ok(row.map(RegistryTool::from))
}

/// Semantic search over the tools whose policy is `search`: the ones the
/// agent finds and mounts on demand. Similarity is `1 - cosine distance`.
pub async fn search_registry_in(
    db: &PgPool,
    embedder: &Embedder,
    query: &str,
    limit: Option<i64>,
) -> Result<Vec<RegistryHit>, StoreError> {
    search_registry_among(db, embedder, query, None, limit).await
}

/// [`search_registry_in`], ranking only the tools in `only_ids` when given (one
/// category's ids, for `search_tools`).
pub async fn search_registry_among(
    db: &PgPool,
    embedder: &Embedder,
    query: &str,
    only_ids: Option<&[String]>,
    limit: Option<i64>,
) -> Result<Vec<RegistryHit>, StoreError> {
    let vector = embedder.embed_query(query).await?;
    let rows: Vec<(String, String, String, Option<Uuid>, String, f64)> = sqlx::query_as(
        "SELECT id, name, source::text, server_id, description, embedding <=> $1::vector AS distance \
         FROM agent_tools WHERE policy = 'search' AND embedding IS NOT NULL \
         AND ($3::text[] IS NULL OR id = ANY($3)) \
         ORDER BY distance LIMIT $2",
    )
    .bind(vector_literal(&vector))
    .bind(limit.unwrap_or(5))
    .bind(only_ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, name, source, server_id, description, distance)| RegistryHit {
                id,
                name,
                source: parse_source(&source),
                server_id: server_id.map(|id| id.to_string()),
                description,
                score: 1.0 - distance,
            },
        )
        .collect())
}

/// Ids of the tools the user turned off. A narrow read: its callers run per
/// delegated turn, and the full listing pulls every description and schema.
pub async fn list_disabled_tool_ids(db: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM agent_tools WHERE policy = 'disabled'")
        .fetch_all(db)
        .await
}

/// Deletes one MCP server's tools, which no foreign key cascades away since
/// the servers moved to `settings.json`.
pub async fn delete_server_tools(db: &PgPool, server_id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM agent_tools WHERE source = 'mcp' AND server_id = $1")
        .bind(server_uuid(Some(server_id)))
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn descriptor(schema: Option<Value>) -> ToolDescriptor {
        ToolDescriptor {
            id: "mcp:s:t".into(),
            source: ToolSource::Mcp,
            server_id: Some("s".into()),
            name: "t".into(),
            description: "does t".into(),
            input_schema: schema,
            default_policy: None,
        }
    }

    #[test]
    fn a_builtin_hashes_as_the_sidecar_did() {
        // sha256("t\ndoes t\nnull"): built-ins carry no schema, so a hash stored
        // by an earlier release still matches and no row is re-embedded.
        let expected: String = Sha256::digest(b"t\ndoes t\nnull")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(content_hash(&descriptor(None)), expected);
    }

    #[test]
    fn a_row_with_the_same_schema_in_another_key_order_is_unchanged() {
        let existing = Existing {
            content_hash: "sidecar-hash".into(),
            name: "t".into(),
            description: "does t".into(),
            input_schema: Some(json!({ "type": "object", "properties": { "b": {}, "a": {} } })),
        };
        let same = descriptor(Some(
            json!({ "properties": { "a": {}, "b": {} }, "type": "object" }),
        ));
        assert!(existing.describes(&same));
        let changed = descriptor(Some(json!({ "type": "object", "properties": { "a": {} } })));
        assert!(!existing.describes(&changed));
    }
}
