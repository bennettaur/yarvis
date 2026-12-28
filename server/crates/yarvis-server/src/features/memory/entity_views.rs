//! What the chat and MCP tools return about entities. Stored names, keys and
//! memory text are all fenced, since any of them can hold text someone else
//! wrote. A name the caller has just sent comes back as it is.

use std::collections::HashSet;

use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::MemoryError;
use super::entities::{
    Entity, EntityInput, EntityLink, EntityStore, Found, IdIgnored, Mention, NamedEntity,
    search_terms, storable_name,
};
use super::store::{MemoryListOptions, MemoryRecord, MemoryStore};
use crate::features::fencing::{fence, new_nonce, untrusted_warning};
use crate::features::mcp_server::handler::MCP_SOURCE;

/// The most memories `lookup_entity` returns for each entity unless asked for
/// more.
pub const DEFAULT_LOOKUP_LIMIT: i64 = 10;

pub const LOOKUP_ENTITY_DESCRIPTION: &str = "Find what is known about one person, organization, project, repo, app, feature, ticket or document. Returns every entity with that name, key or link, each with its newest memories and what else those name (namedWith). Two people with the same name come back apart, so check which is meant. With no exact match, similar lists close names. unlinkedMemories hold the name but aren't linked, so they may be about something else; their mentions are the names left unclear. Use recall for a question rather than a name.";

pub const LOOKUP_NEEDS_A_NAME: &str = "give a name or an entityId";

fn entity_view(entity: &Entity, nonce: &str, tag: &str) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("entityId".into(), json!(entity.id));
    out.insert("type".into(), json!(entity.kind));
    out.insert(
        "names".into(),
        json!(fence(&entity.names.join("\n"), nonce, tag)),
    );
    if !entity.keys.is_empty() {
        out.insert(
            "keys".into(),
            json!(fence(&entity.keys.join("\n"), nonce, tag)),
        );
    }
    out
}

fn with_example(entity: &Entity, nonce: &str, tag: &str) -> Value {
    let mut out = entity_view(entity, nonce, tag);
    if let Some(example) = &entity.example {
        out.insert("example".into(), json!(fence(example, nonce, tag)));
    }
    Value::Object(out)
}

fn with_examples(entities: &[Entity], nonce: &str, tag: &str) -> Value {
    entities
        .iter()
        .map(|e| with_example(e, nonce, tag))
        .collect()
}

fn named_view(named: &NamedEntity, nonce: &str, tag: &str) -> Value {
    let mut out = json!({
        "mentionId": named.mention_id,
        "name": named.name,
        "type": named.kind.as_str(),
    });
    match &named.link {
        EntityLink::Known(entity) => {
            out["status"] = json!("linked");
            out["entity"] = with_example(entity, nonce, tag);
        }
        EntityLink::New { id, similar } => {
            out["status"] = json!("new");
            out["entityId"] = json!(id);
            if !similar.is_empty() {
                out["similar"] = with_examples(similar, nonce, tag);
            }
        }
        EntityLink::Unclear(candidates) => {
            out["status"] = json!("unclear");
            out["candidates"] = with_examples(candidates, nonce, tag);
        }
    }
    if named.key_ignored {
        out["keyIgnored"] =
            json!("not stored: use a ticket key, owner/name or a web link with no secret in it");
    }
    if let Some(why) = named.id_ignored {
        out["entityIdIgnored"] = json!(match why {
            IdIgnored::Unknown => "there is no entity with that id",
            IdIgnored::NewName =>
                "the memory is saved, so don't save it again. The name was left unlinked, since that entity doesn't have it. The user can link it in Yarvis chat",
        });
    }
    out
}

/// Records what a saved memory names, and adds what became of each name to the
/// tool's result. The memory is already stored, so a failure is reported
/// rather than returned.
pub async fn save_entities(
    store: &EntityStore,
    memory_id: Uuid,
    inputs: Option<Vec<EntityInput>>,
    tag: &str,
    out: &mut Value,
) {
    let Some(inputs) = inputs else {
        return;
    };
    let left_out = inputs
        .iter()
        .filter(|i| storable_name(&i.name).is_none())
        .count();
    if left_out > 0 {
        out["entitiesLeftOut"] = json!(format!(
            "{left_out} not stored: a name can't be empty, too long, or hold a credential or a link with a login, query or fragment. Give such a link as the key instead"
        ));
    }
    match store.set_for_memory(memory_id, inputs).await {
        Ok(named) if named.is_empty() => {}
        Ok(named) => {
            let nonce = new_nonce();
            out["entities"] = named.iter().map(|n| named_view(n, &nonce, tag)).collect();
            out["warning"] = json!(untrusted_warning(&nonce, tag));
        }
        Err(e) => {
            tracing::error!("[memory] couldn't record what memory {memory_id} names: {e}");
            out["entitiesError"] = json!("the memory was saved, but not what it names");
        }
    }
}

/// An entity just linked to, as `link_entity` returns it.
pub fn linked_view(entity: &Entity, tag: &str) -> Value {
    let nonce = new_nonce();
    json!({
        "entity": with_example(entity, &nonce, tag),
        "warning": untrusted_warning(&nonce, tag),
    })
}

/// What `lookup_entity` returns: each entity with its newest memories and what
/// else those name, then memories that hold the name without being linked.
pub async fn lookup(
    memories: &MemoryStore,
    entities: &EntityStore,
    name: Option<&str>,
    id: Option<Uuid>,
    limit: i64,
    tag: &str,
) -> Result<Value, MemoryError> {
    let found = match (id, name) {
        (Some(id), _) => entities.get(id).await?,
        (None, Some(name)) => entities.find(name).await?,
        (None, None) => Found::default(),
    };
    let nonce = new_nonce();
    let mut views = Vec::new();
    for entity in &found.entities {
        let options = MemoryListOptions {
            about: Some(entity.id),
            limit: Some(limit),
            ..MemoryListOptions::default()
        };
        let total = memories.count(&options).await?;
        let about = memories.list(&options).await?;
        let ids: Vec<Uuid> = about.iter().map(|m| m.id).collect();
        let mentions = entities.mentions_in(&ids).await?;
        let mut view = entity_view(entity, &nonce, tag);
        view.insert("memoryCount".into(), json!(total));
        view.insert(
            "memories".into(),
            about
                .iter()
                .map(|m| {
                    let mut out = memory_view(m, &nonce, tag);
                    out["mentions"] = mention_views(&mentions, m.id, Some(entity.id), &nonce, tag);
                    out
                })
                .collect(),
        );
        view.insert(
            "namedWith".into(),
            named_with(&mentions, entity.id, &nonce, tag),
        );
        views.push(Value::Object(view));
    }

    let ids: Vec<Uuid> = found.entities.iter().map(|e| e.id).collect();
    let names: Vec<String> = found
        .entities
        .iter()
        .flat_map(|e| e.names.iter().chain(&e.keys).cloned())
        .chain(name.map(search_terms).unwrap_or_default())
        .collect();
    let unlinked = memories.unlinked_with_names(&names, &ids, limit).await?;
    let unlinked_ids: Vec<Uuid> = unlinked.iter().map(|m| m.id).collect();
    let mentions = entities.mentions_in(&unlinked_ids).await?;
    let unlinked: Vec<Value> = unlinked
        .iter()
        .map(|m| {
            let mut out = memory_view(m, &nonce, tag);
            out["mentions"] = mention_views(&mentions, m.id, None, &nonce, tag);
            out
        })
        .collect();

    Ok(json!({
        "warning": untrusted_warning(&nonce, tag),
        "entities": views,
        "similar": with_examples(&found.similar, &nonce, tag),
        "unlinkedMemories": unlinked,
    }))
}

/// The names in a memory linked to `entity`, or its unlinked ones for `None`,
/// each with the id `link_entity` takes.
fn mention_views(
    mentions: &[Mention],
    memory: Uuid,
    entity: Option<Uuid>,
    nonce: &str,
    tag: &str,
) -> Value {
    mentions
        .iter()
        .filter(|m| m.memory_id == memory && m.entity_id == entity)
        .map(|m| {
            json!({
                "mentionId": m.id,
                "type": m.kind,
                "name": fence(&m.name, nonce, tag),
            })
        })
        .collect()
}

/// The other entities named in the same memories.
fn named_with(mentions: &[Mention], entity: Uuid, nonce: &str, tag: &str) -> Value {
    let mut seen = HashSet::from([entity]);
    mentions
        .iter()
        .filter_map(|m| {
            let id = m.entity_id.filter(|id| seen.insert(*id))?;
            Some(json!({
                "entityId": id,
                "type": m.kind,
                "name": fence(&m.name, nonce, tag),
            }))
        })
        .collect()
}

fn memory_view(memory: &MemoryRecord, nonce: &str, tag: &str) -> Value {
    let mut out = json!({
        "id": memory.id,
        "kind": memory.kind,
        "createdAt": memory.created_at,
        "validity": memory.validity,
        "validFrom": memory.valid_from,
        "content": fence(&memory.content, nonce, tag),
    });
    if let Some(until) = memory.valid_until {
        out["validUntil"] = json!(until);
    }
    // So a session can weigh what it wrote itself. An ingested document's
    // source is left out, since that is someone else's text.
    let source = memory.metadata.as_ref().and_then(|m| m.get("source"));
    if source.is_some_and(|s| s == MCP_SOURCE) {
        out["source"] = json!(MCP_SOURCE);
    }
    out
}
