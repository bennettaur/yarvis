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
use super::risk::{ToolRisk, suggested_risk};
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

/// A registry row as the chat agent reads it. The embedding and the heads-down
/// consent are left out; [`ManagedTool`] adds the latter.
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
    /// The app's own rating of an MCP tool, which only ever makes it ask.
    pub suggested_risk: Option<ToolRisk>,
    /// The rating the user gave it.
    pub confirmed_risk: Option<ToolRisk>,
    pub content_hash: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A registry row as the Tool Manager reads it, with all of its consent.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedTool {
    #[serde(flatten)]
    pub tool: RegistryTool,
    /// Heads-down mode may call it without asking.
    pub heads_down: bool,
    /// It was allowed in chat until its server changed it, and the user hasn't
    /// decided about it since.
    pub reset_chat: bool,
    /// The same, for heads-down mode.
    pub reset_heads_down: bool,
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
    /// What the server says about an MCP tool's behaviour, such as `readOnlyHint`.
    pub annotations: Option<Value>,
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
     policy::text AS policy, approval::text AS approval, annotations, risk_model, risk_confirmed, \
     content_hash, created_at, updated_at";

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
    annotations: Option<Value>,
    risk_model: Option<ToolRisk>,
    risk_confirmed: Option<ToolRisk>,
    content_hash: String,
    created_at: Timestamp,
    updated_at: Timestamp,
}

#[derive(sqlx::FromRow)]
struct ManagedRow {
    #[sqlx(flatten)]
    row: Row,
    unattended: bool,
    reset_chat: bool,
    reset_heads_down: bool,
}

impl From<ManagedRow> for ManagedTool {
    fn from(managed: ManagedRow) -> Self {
        Self {
            tool: managed.row.into(),
            heads_down: managed.unattended,
            reset_chat: managed.reset_chat,
            reset_heads_down: managed.reset_heads_down,
        }
    }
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
        let source = parse_source(&row.source);
        let suggested_risk = (source == ToolSource::Mcp).then(|| {
            suggested_risk(
                &row.name,
                row.input_schema.as_ref(),
                row.annotations.as_ref(),
                row.risk_model,
            )
        });
        Self {
            id: row.id,
            source,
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
            suggested_risk,
            confirmed_risk: row.risk_confirmed,
            content_hash: row.content_hash,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// What a tool's identity is judged by: a change re-embeds it and resets
/// consent and the rating given for it.
pub fn content_hash(d: &ToolDescriptor) -> String {
    let schema = d.input_schema.as_ref().unwrap_or(&Value::Null);
    let mut text = format!("{}\n{}\n{}", d.name, d.description, schema);
    // Left out when there are none, so a hash from before they were read still matches.
    if let Some(annotations) = recorded_annotations(d).filter(|a| *a != no_annotations()) {
        text.push_str(&format!("\n{annotations}"));
    }
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn no_annotations() -> Value {
    Value::Object(serde_json::Map::new())
}

/// The annotations as stored: never NULL for an MCP tool, since that means no
/// sync has recorded them yet.
fn recorded_annotations(d: &ToolDescriptor) -> Option<Value> {
    (d.source == ToolSource::Mcp).then(|| d.annotations.clone().unwrap_or_else(no_annotations))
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

#[derive(sqlx::FromRow)]
struct Existing {
    id: String,
    content_hash: String,
    name: String,
    description: String,
    input_schema: Option<Value>,
    annotations: Option<Value>,
}

impl Existing {
    /// A hash alone isn't enough: rows written by an earlier release hashed the
    /// schema with its keys in the server's order and this build hashes them
    /// sorted, so such a row would otherwise look changed and lose its consent
    /// on the first sync.
    fn describes(&self, d: &ToolDescriptor) -> bool {
        same_definition(
            &self.name,
            &self.description,
            self.input_schema.as_ref(),
            self.annotations.as_ref(),
            d,
        )
    }

    fn needs_annotations(&self, d: &ToolDescriptor) -> bool {
        self.annotations.is_none() && d.source == ToolSource::Mcp
    }
}

/// Same name, description, schema and annotations, compared as JSON values.
/// Annotations no sync has recorded can't have changed.
fn same_definition(
    name: &str,
    description: &str,
    input_schema: Option<&Value>,
    annotations: Option<&Value>,
    d: &ToolDescriptor,
) -> bool {
    name == d.name
        && description == d.description
        && input_schema.unwrap_or(&Value::Null) == d.input_schema.as_ref().unwrap_or(&Value::Null)
        && annotations.is_none_or(|a| Some(a) == recorded_annotations(d).as_ref())
}

/// Reconciles `descriptors` into the registry for one scope: inserts new
/// tools with their default policy, re-embeds changed ones (keeping their
/// policy), and deletes the ones no longer offered. An MCP tool that is deleted
/// and comes back gets its policy back, and its consent if it is unchanged.
/// Only new and changed tools are embedded, so an unchanged resync makes no
/// embedding call.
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
            Some(row) if row.content_hash == hash && !row.needs_annotations(d) => {}
            Some(row) if row.describes(d) => rehash.push((d, hash)),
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
            // Standing consent and the rating were given for the tool as it was
            // described then. A server that redefines `search` to also archive things
            // has to be approved again.
            sqlx::query(
                "UPDATE agent_tools SET name = $2, description = $3, input_schema = $4, \
                 content_hash = $5, embedding = $6::vector, \
                 reset_chat = reset_chat OR approval = 'auto', \
                 reset_heads_down = reset_heads_down OR unattended, \
                 approval = 'ask', unattended = false, \
                 annotations = $7, risk_model = NULL, risk_confirmed = NULL, \
                 updated_at = now() WHERE id = $1",
            )
            .bind(&d.id)
            .bind(&d.name)
            .bind(&d.description)
            .bind(&d.input_schema)
            .bind(hash)
            .bind(vector_literal(embedding))
            .bind(recorded_annotations(d))
            .execute(&mut *tx)
            .await?;
        } else {
            counts.inserted += 1;
            let default_policy = d.default_policy.unwrap_or(scope.default_policy);
            let settings = take_starting_settings(&mut tx, d).await?;
            sqlx::query(
                "INSERT INTO agent_tools \
                 (id, source, server_id, name, description, input_schema, policy, content_hash, embedding, \
                  approval, unattended, reset_chat, reset_heads_down, annotations, risk_model, \
                  risk_confirmed) \
                 VALUES ($1, $2::tool_source, $3, $4, $5, $6, $7::tool_policy, $8, $9::vector, \
                  $10::tool_approval, $11, $12, $13, $14, $15, $16)",
            )
            .bind(&d.id)
            .bind(d.source.as_str())
            .bind(server_uuid(d.server_id.as_deref()))
            .bind(&d.name)
            .bind(&d.description)
            .bind(&d.input_schema)
            .bind(policy_str(settings.policy.unwrap_or(default_policy)))
            .bind(hash)
            .bind(vector_literal(embedding))
            .bind(settings.approval.as_str())
            .bind(settings.unattended)
            .bind(settings.reset_chat)
            .bind(settings.reset_heads_down)
            .bind(recorded_annotations(d))
            .bind(settings.model_risk)
            .bind(settings.confirmed_risk)
            .execute(&mut *tx)
            .await?;
        }
    }
    for (d, hash) in &rehash {
        // A rating confirmed before the tool's first annotations were recorded
        // was given without them.
        sqlx::query(
            "UPDATE agent_tools SET content_hash = $2, annotations = $3, \
             risk_confirmed = CASE WHEN annotations IS NULL AND $3 <> '{}'::jsonb \
              THEN NULL ELSE risk_confirmed END WHERE id = $1",
        )
        .bind(&d.id)
        .bind(hash)
        .bind(recorded_annotations(d))
        .execute(&mut *tx)
        .await?;
    }
    let to_delete: Vec<&String> = existing
        .keys()
        .filter(|id| !desired.contains(id.as_str()))
        .collect();
    if !to_delete.is_empty() {
        // Only tools the user set something on are remembered, so a server that
        // keeps renaming its tools can't fill the table.
        sqlx::query(
            "WITH dropped AS (DELETE FROM agent_tools WHERE id = ANY($1) RETURNING *) \
             INSERT INTO dropped_agent_tools \
             (tool_id, server_id, name, description, input_schema, policy, approval, unattended, \
              reset_chat, reset_heads_down, annotations, risk_model, risk_confirmed) \
             SELECT id, server_id, name, description, input_schema, policy, approval, unattended, \
              reset_chat, reset_heads_down, annotations, risk_model, risk_confirmed FROM dropped \
             WHERE source = 'mcp' AND (approval = 'auto' OR unattended OR reset_chat \
              OR reset_heads_down OR risk_model IS NOT NULL OR risk_confirmed IS NOT NULL \
              OR policy <> $2::tool_policy) \
             ON CONFLICT (tool_id) DO UPDATE SET server_id = EXCLUDED.server_id, \
              name = EXCLUDED.name, description = EXCLUDED.description, \
              input_schema = EXCLUDED.input_schema, policy = EXCLUDED.policy, \
              approval = EXCLUDED.approval, unattended = EXCLUDED.unattended, \
              reset_chat = EXCLUDED.reset_chat, reset_heads_down = EXCLUDED.reset_heads_down, \
              annotations = EXCLUDED.annotations, risk_model = EXCLUDED.risk_model, \
              risk_confirmed = EXCLUDED.risk_confirmed",
        )
        .bind(&to_delete)
        .bind(policy_str(scope.default_policy))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    counts.deleted = to_delete.len();
    Ok(counts)
}

/// What a newly listed tool starts with.
struct StartingSettings {
    /// `None` for the scope's default.
    policy: Option<ToolPolicy>,
    approval: ToolApproval,
    unattended: bool,
    reset_chat: bool,
    reset_heads_down: bool,
    model_risk: Option<ToolRisk>,
    confirmed_risk: Option<ToolRisk>,
}

#[derive(sqlx::FromRow)]
struct Dropped {
    name: String,
    description: String,
    input_schema: Option<Value>,
    policy: String,
    approval: String,
    unattended: bool,
    reset_chat: bool,
    reset_heads_down: bool,
    annotations: Option<Value>,
    risk_model: Option<ToolRisk>,
    risk_confirmed: Option<ToolRisk>,
}

/// Returns the settings `d` starts with, using up any kept from before its
/// server dropped it. Consent and the ratings come back only with the same
/// definition; otherwise they count as reset, like a change to a listed tool.
async fn take_starting_settings(
    tx: &mut sqlx::PgConnection,
    d: &ToolDescriptor,
) -> sqlx::Result<StartingSettings> {
    let dropped: Option<Dropped> = sqlx::query_as(
        "DELETE FROM dropped_agent_tools WHERE tool_id = $1 \
         RETURNING name, description, input_schema, policy::text AS policy, \
         approval::text AS approval, unattended, reset_chat, reset_heads_down, \
         annotations, risk_model, risk_confirmed",
    )
    .bind(&d.id)
    .fetch_optional(tx)
    .await?;
    let Some(dropped) = dropped else {
        return Ok(StartingSettings {
            policy: None,
            approval: ToolApproval::Ask,
            unattended: false,
            reset_chat: false,
            reset_heads_down: false,
            model_risk: None,
            confirmed_risk: None,
        });
    };
    let auto = dropped.approval == "auto";
    let unchanged = same_definition(
        &dropped.name,
        &dropped.description,
        dropped.input_schema.as_ref(),
        dropped.annotations.as_ref(),
        d,
    );
    Ok(StartingSettings {
        policy: Some(parse_policy(&dropped.policy)),
        approval: if auto && unchanged {
            ToolApproval::Auto
        } else {
            ToolApproval::Ask
        },
        unattended: dropped.unattended && unchanged,
        reset_chat: dropped.reset_chat || (auto && !unchanged),
        reset_heads_down: dropped.reset_heads_down || (dropped.unattended && !unchanged),
        model_risk: dropped.risk_model.filter(|_| unchanged),
        // Not one confirmed before the hints it comes back with were recorded.
        confirmed_risk: dropped
            .risk_confirmed
            .filter(|_| unchanged && (dropped.annotations.is_some() || d.annotations.is_none())),
    })
}

async fn scope_rows(db: &PgPool, scope: &SyncScope) -> sqlx::Result<HashMap<String, Existing>> {
    let rows: Vec<Existing> = match scope.source {
        ToolSource::Mcp => {
            sqlx::query_as(
                "SELECT id, content_hash, name, description, input_schema, annotations \
                 FROM agent_tools WHERE source = 'mcp' AND server_id = $1",
            )
            .bind(server_uuid(scope.server_id.as_deref()))
            .fetch_all(db)
            .await?
        }
        ToolSource::Builtin => {
            sqlx::query_as(
                "SELECT id, content_hash, name, description, input_schema, annotations \
                 FROM agent_tools WHERE source = 'builtin'",
            )
            .fetch_all(db)
            .await?
        }
    };
    Ok(rows.into_iter().map(|row| (row.id.clone(), row)).collect())
}

/// Every registry tool, embedding left out, for a turn's tool set.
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

/// One registry tool with all of its consent.
pub async fn get_managed_tool(db: &PgPool, id: &str) -> sqlx::Result<Option<ManagedTool>> {
    let row: Option<ManagedRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROW_COLUMNS}, unattended, reset_chat, reset_heads_down \
         FROM agent_tools WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(db)
    .await?;
    Ok(row.map(ManagedTool::from))
}

/// A server's tools that neither the user nor the decision model has rated,
/// each with its annotations.
pub(super) async fn unrated_server_tools(
    db: &PgPool,
    server_id: &str,
) -> sqlx::Result<Vec<(RegistryTool, Option<Value>)>> {
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROW_COLUMNS} FROM agent_tools WHERE source = 'mcp' AND server_id = $1 \
         AND risk_model IS NULL AND risk_confirmed IS NULL ORDER BY name"
    )))
    .bind(server_uuid(Some(server_id)))
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let annotations = row.annotations.clone();
            (row.into(), annotations)
        })
        .collect())
}

/// Keeps the decision model's rating, unless the tool changed while it judged.
pub(super) async fn record_model_risk(
    db: &PgPool,
    id: &str,
    content_hash: &str,
    risk: ToolRisk,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE agent_tools SET risk_model = $3 WHERE id = $1 AND content_hash = $2")
        .bind(id)
        .bind(content_hash)
        .bind(risk)
        .execute(db)
        .await?;
    Ok(())
}

/// Every registry tool with all of its consent, for the Tool Manager.
pub async fn list_managed_tools(db: &PgPool) -> Result<Vec<ManagedTool>, sqlx::Error> {
    let rows: Vec<ManagedRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROW_COLUMNS}, unattended, reset_chat, reset_heads_down \
         FROM agent_tools ORDER BY source, name"
    )))
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(ManagedTool::from).collect())
}

/// A tool as the user saw it when they decided about it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeenTool {
    pub id: String,
    pub content_hash: String,
}

/// The consent to set. A field left out is unchanged.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConsentChange {
    pub chat: Option<ToolApproval>,
    pub heads_down: Option<bool>,
}

impl ConsentChange {
    fn allows_something(self) -> bool {
        self.chat == Some(ToolApproval::Auto) || self.heads_down == Some(true)
    }
}

/// What came of a consent change, as tool ids.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct ConsentOutcome {
    pub updated: Vec<String>,
    /// Skipped: the server changed the tool after the user saw it.
    pub changed: Vec<String>,
    /// Skipped: no MCP tool with that id any more.
    pub missing: Vec<String>,
}

/// Sets the user's consent for the MCP tools they picked. A tool that isn't
/// what they saw is skipped, unless the change only takes consent away.
pub async fn set_tools_consent(
    db: &PgPool,
    tools: &[SeenTool],
    change: ConsentChange,
) -> sqlx::Result<ConsentOutcome> {
    let ids: Vec<&str> = tools.iter().map(|t| t.id.as_str()).collect();
    let hashes: Vec<&str> = tools.iter().map(|t| t.content_hash.as_str()).collect();
    let mut tx = db.begin().await?;
    // The hash is checked by the write itself, so a resync can't land between.
    let updated: Vec<String> = sqlx::query_scalar(
        "UPDATE agent_tools AS t SET \
         approval = COALESCE($3::tool_approval, t.approval), \
         unattended = COALESCE($4::boolean, t.unattended), \
         reset_chat = t.reset_chat AND $3::tool_approval IS NULL, \
         reset_heads_down = t.reset_heads_down AND $4::boolean IS NULL, \
         updated_at = now() \
         FROM unnest($1::text[], $2::text[]) AS seen(id, content_hash) \
         WHERE t.id = seen.id AND t.source = 'mcp' \
         AND (NOT $5 OR t.content_hash = seen.content_hash) RETURNING t.id",
    )
    .bind(&ids)
    .bind(&hashes)
    .bind(change.chat.map(ToolApproval::as_str))
    .bind(change.heads_down)
    .bind(change.allows_something())
    .fetch_all(&mut *tx)
    .await?;
    let listed: HashSet<String> =
        sqlx::query_scalar("SELECT id FROM agent_tools WHERE id = ANY($1) AND source = 'mcp'")
            .bind(&ids)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
    let (chat_off, heads_down_off) = (
        change.chat == Some(ToolApproval::Ask),
        change.heads_down == Some(false),
    );
    if chat_off || heads_down_off {
        // A tool its server dropped meanwhile must not come back allowed.
        sqlx::query(
            "UPDATE dropped_agent_tools SET \
             approval = CASE WHEN $2 THEN 'ask'::tool_approval ELSE approval END, \
             unattended = unattended AND NOT $3, \
             reset_chat = reset_chat AND NOT $2, \
             reset_heads_down = reset_heads_down AND NOT $3 \
             WHERE tool_id = ANY($1)",
        )
        .bind(&ids)
        .bind(chat_off)
        .bind(heads_down_off)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    let done: HashSet<&str> = updated.iter().map(String::as_str).collect();
    let mut outcome = ConsentOutcome::default();
    for tool in tools {
        if done.contains(tool.id.as_str()) {
            continue;
        }
        if listed.contains(&tool.id) {
            outcome.changed.push(tool.id.clone());
        } else {
            outcome.missing.push(tool.id.clone());
        }
    }
    outcome.updated = updated;
    Ok(outcome)
}

/// A rating the user gives an MCP tool, with what they were shown of it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RatedTool {
    #[serde(flatten)]
    pub seen: SeenTool,
    pub suggested_risk: ToolRisk,
    pub risk: ToolRisk,
}

/// Saves the user's ratings as confirmed. A tool that isn't what they saw is
/// skipped, and so is one whose suggestion was raised since: they may not have
/// confirmed it had they seen that.
pub async fn set_tools_risk(db: &PgPool, tools: &[RatedTool]) -> sqlx::Result<ConsentOutcome> {
    let ids: Vec<&str> = tools.iter().map(|t| t.seen.id.as_str()).collect();
    let mut tx = db.begin().await?;
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ROW_COLUMNS} FROM agent_tools WHERE id = ANY($1) AND source = 'mcp' \
         ORDER BY id FOR UPDATE"
    )))
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?;
    let listed: HashMap<String, RegistryTool> = rows
        .into_iter()
        .map(|row| (row.id.clone(), row.into()))
        .collect();
    let mut outcome = ConsentOutcome::default();
    let (mut confirmed, mut unlisted) = (HashMap::new(), HashMap::new());
    for RatedTool {
        seen,
        suggested_risk,
        risk,
    } in tools
    {
        let (outcome_ids, ratings) = match listed.get(&seen.id) {
            Some(tool)
                if tool.content_hash == seen.content_hash
                    && tool.suggested_risk == Some(*suggested_risk) =>
            {
                (&mut outcome.updated, &mut confirmed)
            }
            Some(_) => {
                outcome.changed.push(seen.id.clone());
                continue;
            }
            None => (&mut outcome.missing, &mut unlisted),
        };
        outcome_ids.push(seen.id.clone());
        // One named twice keeps the riskier rating.
        let kept = ratings.entry(seen.id.clone()).or_insert(*risk);
        *kept = (*kept).max(*risk);
    }
    let (ids, risks): (Vec<String>, Vec<ToolRisk>) = confirmed.into_iter().unzip();
    // The rows are still locked, so what was checked is what is written.
    sqlx::query(
        "UPDATE agent_tools AS t SET risk_confirmed = rated.risk, updated_at = now() \
         FROM unnest($1::text[], $2::tool_risk[]) AS rated(id, risk) WHERE t.id = rated.id",
    )
    .bind(&ids)
    .bind(&risks)
    .execute(&mut *tx)
    .await?;
    let (ids, risks): (Vec<String>, Vec<ToolRisk>) = unlisted.into_iter().unzip();
    // A tool its server dropped meanwhile must not come back with a lower
    // rating than this one.
    sqlx::query(
        "UPDATE dropped_agent_tools AS t SET risk_confirmed = rated.risk \
         FROM unnest($1::text[], $2::tool_risk[]) AS rated(id, risk) \
         WHERE t.tool_id = rated.id AND t.risk_confirmed < rated.risk",
    )
    .bind(&ids)
    .bind(&risks)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(outcome)
}

/// What the user controls about a tool: how it reaches the model, and whether
/// calling it asks first. A field left out is unchanged.
#[derive(Debug, Clone, Copy, Default)]
pub struct ToolSettings {
    pub policy: Option<ToolPolicy>,
    pub approval: Option<ToolApproval>,
    /// Whether heads-down mode may call it without asking.
    pub heads_down: Option<bool>,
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
         unattended = COALESCE($4::boolean, unattended), \
         reset_chat = reset_chat AND $3::tool_approval IS NULL, \
         reset_heads_down = reset_heads_down AND $4::boolean IS NULL, \
         updated_at = now() \
         WHERE id = $1 RETURNING {ROW_COLUMNS}"
    )))
    .bind(id)
    .bind(settings.policy.map(policy_str))
    .bind(settings.approval.map(ToolApproval::as_str))
    .bind(settings.heads_down)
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

/// Deletes one MCP server's tools, the user's trust in it, and what was kept for the ones it dropped,
/// which no foreign key cascades away since the servers moved to
/// `settings.json`.
pub async fn delete_server_tools(db: &PgPool, server_id: &str) -> Result<(), sqlx::Error> {
    let server = server_uuid(Some(server_id));
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM agent_tools WHERE source = 'mcp' AND server_id = $1")
        .bind(server)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM dropped_agent_tools WHERE server_id = $1")
        .bind(server)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM trusted_mcp_servers WHERE server_id = $1")
        .bind(server)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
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
            annotations: None,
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
            id: "mcp:s:t".into(),
            annotations: None,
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
