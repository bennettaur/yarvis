//! What memories are about: the people, projects, repos and so on they name.
//!
//! Whoever saves a memory names them, so no model call is made here. A name is
//! linked to an entity only when it can mean just one. Otherwise it is left
//! unlinked and the possible ones are returned, for the model to pick from.

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::Deserialize;
use sqlx::{PgConnection, PgPool};
use url::Url;
use uuid::Uuid;
use yarvis_llm::error::redact_secrets;
use yarvis_llm::schema::UuidString;

use super::MemoryError;

/// The most names one memory may give. Any MCP client can save one, and every
/// name takes a few queries while other saves wait.
pub const MAX_ENTITIES: u32 = 30;

/// Keeps a pasted page from being stored as a name.
const MAX_NAME_CHARS: u32 = 200;

/// How many entities with a name like a new one's are offered as possible
/// matches.
const MAX_SIMILAR: i64 = 5;

// Not doc comments, which would become the schema's description. A new type
// also goes in `ALL` and in the tool text that lists the types: `kind` on
// `EntityInput`, `entities` on both `remember` tools and
// `LOOKUP_ENTITY_DESCRIPTION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum EntityType {
    Person,
    Organization,
    Project,
    Repo,
    App,
    Feature,
    Ticket,
    Document,
}

impl EntityType {
    pub const ALL: [Self; 8] = [
        Self::Person,
        Self::Organization,
        Self::Project,
        Self::Repo,
        Self::App,
        Self::Feature,
        Self::Ticket,
        Self::Document,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Organization => "organization",
            Self::Project => "project",
            Self::Repo => "repo",
            Self::App => "app",
            Self::Feature => "feature",
            Self::Ticket => "ticket",
            Self::Document => "document",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.as_str() == value)
    }
}

// One thing a memory names, as the tools take it.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct EntityInput {
    /// Its name as the memory gives it, e.g. Samantha
    #[schemars(length(min = 1, max = MAX_NAME_CHARS))]
    pub name: String,
    /// person; organization: a company or team; project: a piece of work; repo: a code repository; app: an app, website or service; feature: a part of an app or project; ticket; document: a spec, page or design
    #[serde(rename = "type")]
    pub kind: EntityType,
    /// What identifies it, if you know it: a ticket key (ABC-123), a repo as owner/name, or its full link
    #[schemars(length(max = 2000))]
    pub key: Option<String>,
    /// The entity's id, when you know which one is meant from lookup_entity or an earlier result
    #[schemars(with = "Option<UuidString>")]
    pub entity_id: Option<Uuid>,
}

/// What identifies an entity, safe to store: a link without the parts that
/// can hold a secret, or a short key such as `ABC-123` or `owner/name#12`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EntityKey {
    text: String,
    /// The link lost its query or fragment, so two pages can share this key.
    shortened: bool,
}

impl EntityKey {
    /// `None` for anything that isn't a web link or a short key, and for one
    /// that holds a credential.
    fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        let key = if raw.contains("://") {
            let mut url = Url::parse(raw).ok()?;
            if !matches!(url.scheme(), "http" | "https") {
                return None;
            }
            let shortened = url.query().is_some() || url.fragment().is_some();
            url.set_query(None);
            url.set_fragment(None);
            url.set_username("").ok()?;
            url.set_password(None).ok()?;
            Self {
                text: url.as_str().trim_end_matches('/').to_string(),
                shortened,
            }
        } else {
            let is_number = |n: &str| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit());
            let is_ticket = raw.split_once('-').is_some_and(|(project, number)| {
                project.starts_with(|c: char| c.is_ascii_alphabetic())
                    && project
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && is_number(number)
            });
            let (path, number) = raw.split_once('#').unwrap_or((raw, "0"));
            let is_repo = path.matches('/').count() == 1
                && path.starts_with(|c: char| c.is_ascii_alphanumeric())
                && path
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c))
                && is_number(number);
            // A bare number or word would match the same one in another repo.
            if !is_ticket && !is_repo {
                return None;
            }
            Self {
                text: raw.to_string(),
                shortened: false,
            }
        };
        (redact_secrets(&key.text) == key.text).then_some(key)
    }
}

/// An entity as the tools describe it.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Entity {
    pub id: Uuid,
    #[sqlx(rename = "type")]
    pub kind: String,
    /// Every name its memories use, longest first.
    pub names: Vec<String>,
    pub keys: Vec<String>,
    /// The newest current memory about it, to tell it from another of the
    /// same name.
    pub example: Option<String>,
}

/// What became of one name in a saved memory.
#[derive(Debug, Clone, PartialEq)]
pub struct NamedEntity {
    pub mention_id: Uuid,
    pub name: String,
    pub kind: EntityType,
    /// A key was given but isn't one that can be stored.
    pub key_ignored: bool,
    /// Why the entity id given wasn't used.
    pub id_ignored: Option<IdIgnored>,
    pub link: EntityLink,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdIgnored {
    Unknown,
    /// The entity exists, but this store may not give it another name by id.
    NewName,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EntityLink {
    Known(Entity),
    /// Nothing had this name. `similar` are ones it might be after all.
    New {
        id: Uuid,
        similar: Vec<Entity>,
    },
    /// Left unlinked: it could be any of these, or none.
    Unclear(Vec<Entity>),
}

/// One name in a memory.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Mention {
    pub id: Uuid,
    pub memory_id: Uuid,
    pub entity_id: Option<Uuid>,
    #[sqlx(rename = "type")]
    pub kind: String,
    pub name: String,
}

/// Entities a lookup found, or ones with names like it when none had it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    pub entities: Vec<Entity>,
    pub similar: Vec<Entity>,
}

#[derive(sqlx::FromRow)]
struct Match {
    entity_id: Uuid,
    /// A memory with the matching name or key gave it the same type.
    same_type: bool,
    has_key: bool,
    /// It matched only by a link that had lost its query or fragment.
    shortened: bool,
}

/// A name a memory already had, and the entity it was linked to.
#[derive(sqlx::FromRow)]
struct LinkedName {
    #[sqlx(rename = "type")]
    kind: String,
    name: String,
    key: Option<String>,
    key_shortened: bool,
    entity_id: Uuid,
}

/// How a name resolved, before the entity is described.
enum Resolved {
    Known(Uuid),
    New,
    Unclear(Vec<Uuid>),
}

/// Reads and writes the entities memories name.
#[derive(Clone)]
pub struct EntityStore {
    pool: PgPool,
    ids_add_names: bool,
}

impl EntityStore {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            ids_add_names: true,
        }
    }

    /// An entity id then links only a name the entity already has. A wrong name
    /// added by id would also match every later memory that uses it.
    pub fn without_new_names_by_id(mut self) -> Self {
        self.ids_add_names = false;
        self
    }

    /// Records what a memory names, in place of anything recorded for it
    /// before.
    pub async fn set_for_memory(
        &self,
        memory_id: Uuid,
        inputs: Vec<EntityInput>,
    ) -> Result<Vec<NamedEntity>, MemoryError> {
        let mut tx = self.pool.begin().await?;
        lock(&mut tx).await?;
        let previous: Vec<LinkedName> = sqlx::query_as(
            "WITH gone AS (DELETE FROM memory_entities WHERE memory_id = $1 RETURNING *) \
             SELECT type, name, key, key_shortened, entity_id FROM gone \
             WHERE entity_id IS NOT NULL",
        )
        .bind(memory_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut seen = HashSet::new();
        let mut named = Vec::new();
        for input in inputs.into_iter().take(MAX_ENTITIES as usize) {
            let Some(name) = storable_name(&input.name) else {
                continue;
            };
            let given_key = input.key.as_deref().filter(|k| !k.trim().is_empty());
            let mut key = match given_key {
                Some(key) => EntityKey::parse(key),
                // A document can be named by its link alone.
                None => key_in_name(&input.name),
            };
            let key_ignored = given_key.is_some() && key.is_none();
            let shortened = [&key, &key_in_name(&input.name)]
                .into_iter()
                .flatten()
                .any(|k| k.shortened);
            if !seen.insert((
                input.kind.as_str(),
                if holds_link(&name) {
                    name.clone()
                } else {
                    name.to_lowercase()
                },
                key.as_ref().map(|k| k.text.clone()),
                input.entity_id,
                // Two pages can be the same once their links are shortened.
                shortened.then(|| (input.name.clone(), input.key.clone())),
            )) {
                continue;
            }
            let mut same = previous.iter().filter(|p| {
                let same_name = if holds_link(&name) {
                    // A shortened link can be another page's, and links can
                    // differ only by case. A name that is only a link is known
                    // to be whole when it is its own key.
                    let is_whole = !p.key_shortened
                        && (p.name.contains(' ') || p.key.as_ref() == Some(&p.name));
                    p.name == name && !shortened && is_whole
                } else {
                    same_text(&p.name, &name)
                };
                p.kind == input.kind.as_str() && same_name
            });
            let kept = same.next().filter(|_| {
                same.next().is_none() && given_key.is_none() && input.entity_id.is_none()
            });
            let mut id_ignored = None;
            let resolved = match kept {
                // Matching the name again could undo what link_entity settled.
                Some(kept) => {
                    key = key.or_else(|| {
                        kept.key.clone().map(|text| EntityKey {
                            text,
                            shortened: kept.key_shortened,
                        })
                    });
                    Resolved::Known(kept.entity_id)
                }
                None => match input.entity_id {
                    Some(id) => {
                        let (resolved, ignored) =
                            resolve_id(&mut tx, &name, id, self.ids_add_names).await?;
                        id_ignored = ignored;
                        resolved
                    }
                    None => resolve(&mut tx, &name, input.kind, key.as_ref(), key_ignored).await?,
                },
            };
            let (entity_id, link) = match resolved {
                Resolved::Known(id) => {
                    let mut known = describe(&mut tx, &[id], Some(memory_id)).await?;
                    let entity = known.pop().ok_or(sqlx::Error::RowNotFound)?;
                    (Some(id), EntityLink::Known(entity))
                }
                Resolved::New => {
                    let similar = similar_ids(&mut tx, &name, Some(input.kind)).await?;
                    let similar = describe(&mut tx, &similar, Some(memory_id)).await?;
                    let id = create(&mut tx, input.kind.as_str()).await?;
                    (Some(id), EntityLink::New { id, similar })
                }
                Resolved::Unclear(ids) => {
                    let candidates = describe(&mut tx, &ids, Some(memory_id)).await?;
                    (None, EntityLink::Unclear(candidates))
                }
            };
            let mention_id: Uuid = sqlx::query_scalar(
                "INSERT INTO memory_entities \
                 (memory_id, entity_id, type, name, key, key_shortened) \
                 VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
            )
            .bind(memory_id)
            .bind(entity_id)
            .bind(input.kind.as_str())
            .bind(&name)
            .bind(key.as_ref().map(|k| k.text.as_str()))
            .bind(key.as_ref().is_some_and(|k| k.shortened))
            .fetch_one(&mut *tx)
            .await?;
            named.push(NamedEntity {
                mention_id,
                name,
                kind: input.kind,
                key_ignored,
                id_ignored,
                link,
            });
        }
        let previous: Vec<Uuid> = previous.iter().map(|p| p.entity_id).collect();
        delete_unmentioned(&mut tx, &previous).await?;
        tx.commit().await?;
        Ok(named)
    }

    /// Links a name in a memory to `entity`, or to a new entity when that is
    /// `None`. Returns the entity, or `None` when either id is unknown.
    pub async fn link(
        &self,
        mention_id: Uuid,
        entity: Option<Uuid>,
    ) -> Result<Option<Entity>, MemoryError> {
        let mut tx = self.pool.begin().await?;
        lock(&mut tx).await?;
        let mention: Option<Mention> = sqlx::query_as(
            "SELECT id, memory_id, entity_id, type, name FROM memory_entities WHERE id = $1",
        )
        .bind(mention_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(mention) = mention else {
            return Ok(None);
        };
        let target = match entity {
            Some(id) if exists(&mut tx, id).await? => id,
            Some(_) => return Ok(None),
            None => create(&mut tx, &mention.kind).await?,
        };
        // Corrections copy the name, so every version of the memory moves with
        // it. One left behind would keep the name matching the wrong entity.
        sqlx::query(
            "WITH RECURSIVE versions AS (\
             SELECT id, superseded_by_id FROM memories WHERE id = $1 UNION \
             SELECT m.id, m.superseded_by_id FROM memories m JOIN versions v \
             ON m.superseded_by_id = v.id OR m.id = v.superseded_by_id) \
             UPDATE memory_entities SET entity_id = $2 \
             WHERE id = $3 OR (memory_id IN (SELECT id FROM versions) AND type = $4 \
             AND lower(name) = lower($5) AND entity_id IS NOT DISTINCT FROM $6 \
             AND key IS NOT DISTINCT FROM (SELECT key FROM memory_entities WHERE id = $3))",
        )
        .bind(mention.memory_id)
        .bind(target)
        .bind(mention.id)
        .bind(&mention.kind)
        .bind(&mention.name)
        .bind(mention.entity_id)
        .execute(&mut *tx)
        .await?;
        if let Some(before) = mention.entity_id {
            delete_unmentioned(&mut tx, &[before]).await?;
        }
        let linked = describe(&mut tx, &[target], Some(mention.memory_id)).await?;
        tx.commit().await?;
        Ok(linked.into_iter().next())
    }

    pub async fn get(&self, id: Uuid) -> Result<Found, MemoryError> {
        let mut db = self.pool.acquire().await?;
        Ok(Found {
            entities: describe(&mut db, &[id], None).await?,
            similar: Vec::new(),
        })
    }

    /// Every entity with this name, key or link, of any type.
    pub async fn find(&self, text: &str) -> Result<Found, MemoryError> {
        let mut db = self.pool.acquire().await?;
        let name = clean_name(text).unwrap_or_default();
        let mut ids = match EntityKey::parse(text) {
            Some(key) => key_matches(&mut db, &key, None).await?,
            None => Vec::new(),
        };
        ids.extend(name_matches(&mut db, &name, None).await?);
        let ids: Vec<Uuid> = ids.iter().map(|m| m.entity_id).collect();
        let entities = describe(&mut db, &ids, None).await?;
        let similar = if entities.is_empty() && !name.is_empty() {
            let similar = similar_ids(&mut db, &name, None).await?;
            describe(&mut db, &similar, None).await?
        } else {
            Vec::new()
        };
        Ok(Found { entities, similar })
    }

    /// Everything these memories name.
    pub async fn mentions_in(&self, memories: &[Uuid]) -> Result<Vec<Mention>, MemoryError> {
        Ok(sqlx::query_as(
            "SELECT id, memory_id, entity_id, type, name FROM memory_entities \
             WHERE memory_id = ANY($1) ORDER BY name, id",
        )
        .bind(memories)
        .fetch_all(&self.pool)
        .await?)
    }
}

/// Copies what one memory names to the memory that corrects it.
pub(super) async fn copy_mentions(
    db: &mut PgConnection,
    from: Uuid,
    to: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO memory_entities (memory_id, entity_id, type, name, key, key_shortened) \
         SELECT $2, entity_id, type, name, key, key_shortened \
         FROM memory_entities WHERE memory_id = $1",
    )
    .bind(from)
    .bind(to)
    .execute(db)
    .await?;
    Ok(())
}

/// Deletes a memory, what it and the versions it corrected named, and any
/// entity no other memory names.
pub(super) async fn delete_memory(db: &mut PgConnection, id: Uuid) -> Result<bool, sqlx::Error> {
    lock(db).await?;
    let entities: Vec<Uuid> = sqlx::query_scalar(
        "WITH RECURSIVE versions AS (SELECT $1::uuid AS id UNION \
         SELECT m.id FROM memories m JOIN versions v ON m.superseded_by_id = v.id), \
         gone AS (DELETE FROM memory_entities WHERE memory_id IN (SELECT id FROM versions) \
         RETURNING entity_id) \
         SELECT DISTINCT entity_id FROM gone WHERE entity_id IS NOT NULL",
    )
    .bind(id)
    .fetch_all(&mut *db)
    .await?;
    let result = sqlx::query("DELETE FROM memories WHERE id = $1")
        .bind(id)
        .execute(&mut *db)
        .await?;
    delete_unmentioned(db, &entities).await?;
    Ok(result.rows_affected() > 0)
}

/// Held to the end of the transaction, so two memories saved at once can't
/// both create an entity for the same new name. Taken before any row lock on
/// a memory, or two transactions could wait on each other.
pub(super) async fn lock(db: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('memory-entities'))")
        .execute(db)
        .await?;
    Ok(())
}

/// A name on one line. One that is nothing but a web link is stored as its key
/// is. `None` when any other name may hold a secret: cutting that part out
/// could leave two things with one name. Postgres rejects text holding a NUL.
fn clean_name(name: &str) -> Option<String> {
    let name = name.replace('\0', " ");
    if let Some(key) = key_in_name(&name) {
        return Some(key.text);
    }
    let words: Vec<&str> = name.split_whitespace().collect();
    let name = words.join(" ");
    let is_safe = !words.into_iter().any(may_hold_secret) && redact_secrets(&name) == name;
    (is_safe && !name.is_empty()).then_some(name)
}

/// The name as it is stored, or `None` when it is left out.
pub(super) fn storable_name(name: &str) -> Option<String> {
    clean_name(name).filter(|name| name.chars().count() <= MAX_NAME_CHARS as usize)
}

fn holds_link(text: &str) -> bool {
    text.contains("://")
}

/// Whether a word has a part of a link that can hold a secret: a login, a query
/// or a fragment. Links are often typed without `https://`.
fn may_hold_secret(word: &str) -> bool {
    if holds_link(word) {
        return word.contains(['?', '#', '@']);
    }
    // `git@` starts every SSH remote, and is no secret.
    let word = ["mailto:", "git@"]
        .iter()
        .find_map(|prefix| word.strip_prefix(prefix))
        .unwrap_or(word);
    let has_login = word.rsplit_once('@').is_some_and(|(login, rest)| {
        let has_password = login.split_once(':').is_some_and(|(_, p)| !p.is_empty());
        has_password || (!login.is_empty() && rest.contains('/'))
    });
    let has_value = word
        .split_once(['?', '#'])
        .is_some_and(|(_, rest)| rest.contains('='));
    has_login || has_value
}

/// The key in a name that is nothing but a web link.
fn key_in_name(name: &str) -> Option<EntityKey> {
    let name = name.trim();
    if !holds_link(name) || name.contains(char::is_whitespace) {
        return None;
    }
    EntityKey::parse(name)
}

/// What to look for to find a memory that names `text`: as typed, and as a
/// name and a key are stored.
pub(super) fn search_terms(text: &str) -> Vec<String> {
    let mut terms = vec![text.replace('\0', " ")];
    terms.extend(clean_name(text));
    terms.extend(EntityKey::parse(text).map(|k| k.text));
    terms
}

fn same_text(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

/// Links a name to the entity the caller named by id. An id that can't be used
/// is never replaced by a guess from the name.
async fn resolve_id(
    db: &mut PgConnection,
    name: &str,
    id: Uuid,
    may_add_name: bool,
) -> Result<(Resolved, Option<IdIgnored>), sqlx::Error> {
    let known = exists(db, id).await?;
    if known && may_add_name {
        return Ok((Resolved::Known(id), None));
    }
    let mut candidates = ids(&name_matches(db, name, None).await?);
    if !known {
        return Ok((Resolved::Unclear(candidates), Some(IdIgnored::Unknown)));
    }
    if candidates.contains(&id) {
        return Ok((Resolved::Known(id), None));
    }
    candidates.push(id);
    Ok((Resolved::Unclear(candidates), Some(IdIgnored::NewName)))
}

/// Decides which entity a name means. A key is checked before the name, and
/// only a match of the same type links by itself.
async fn resolve(
    db: &mut PgConnection,
    name: &str,
    kind: EntityType,
    key: Option<&EntityKey>,
    key_ignored: bool,
) -> Result<Resolved, sqlx::Error> {
    let by_name = name_matches(db, name, Some(kind)).await?;
    if let Some(key) = key {
        let by_key = key_matches(db, key, Some(kind)).await?;
        let same: Vec<&Match> = by_key
            .iter()
            .filter(|m| m.same_type)
            // A shortened link can be another page's too, so the name has to
            // agree. A name that is a link was shortened with it.
            .filter(|m| {
                !(key.shortened || m.shortened)
                    || (!holds_link(name) && by_name.iter().any(|n| n.entity_id == m.entity_id))
            })
            .collect();
        if let [only] = same[..] {
            return Ok(Resolved::Known(only.entity_id));
        }
        if !by_key.is_empty() {
            let mut candidates = ids(&by_key);
            candidates.extend(ids(&by_name));
            return Ok(Resolved::Unclear(candidates));
        }
    }
    let same: Vec<&Match> = by_name.iter().filter(|m| m.same_type).collect();
    Ok(match same[..] {
        // No entity holds the key given, so one that has another key may be a
        // different thing with the same name.
        [only] if !holds_link(name) && !((key.is_some() || key_ignored) && only.has_key) => {
            Resolved::Known(only.entity_id)
        }
        [] if by_name.is_empty() => Resolved::New,
        _ => Resolved::Unclear(ids(&by_name)),
    })
}

fn ids(matches: &[Match]) -> Vec<Uuid> {
    matches.iter().map(|m| m.entity_id).collect()
}

async fn name_matches(
    db: &mut PgConnection,
    name: &str,
    kind: Option<EntityType>,
) -> Result<Vec<Match>, sqlx::Error> {
    sqlx::query_as(
        "SELECT entity_id, bool_or(type IS NOT DISTINCT FROM $2) AS same_type, EXISTS (SELECT FROM memory_entities k \
         WHERE k.entity_id = m.entity_id AND k.key IS NOT NULL) AS has_key, false AS shortened \
         FROM memory_entities m WHERE lower(name) = lower($1) AND entity_id IS NOT NULL \
         GROUP BY entity_id",
    )
    .bind(name)
    .bind(kind.map(EntityType::as_str))
    .fetch_all(db)
    .await
}

/// The case of a link matters, since short links differ only by it.
async fn key_matches(
    db: &mut PgConnection,
    key: &EntityKey,
    kind: Option<EntityType>,
) -> Result<Vec<Match>, sqlx::Error> {
    sqlx::query_as(
        "SELECT entity_id, bool_or(type IS NOT DISTINCT FROM $2) AS same_type, true AS has_key, \
         bool_and(key_shortened) AS shortened FROM memory_entities WHERE lower(key) = lower($1) \
         AND (key = $1 OR strpos(key, '://') = 0) AND entity_id IS NOT NULL GROUP BY entity_id",
    )
    .bind(&key.text)
    .bind(kind.map(EntityType::as_str))
    .fetch_all(db)
    .await
}

/// Entities where one name starts a word of the other, as "Sam" does in
/// "Samantha Lee".
async fn similar_ids(
    db: &mut PgConnection,
    name: &str,
    kind: Option<EntityType>,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT entity_id FROM memory_entities WHERE entity_id IS NOT NULL \
         AND ($2::text IS NULL OR type = $2) \
         AND (strpos(' ' || lower(name), ' ' || lower($1)) > 0 \
         OR strpos(' ' || lower($1), ' ' || lower(name)) > 0) \
         GROUP BY entity_id ORDER BY count(*) DESC, entity_id LIMIT $3",
    )
    .bind(name)
    .bind(kind.map(EntityType::as_str))
    .bind(MAX_SIMILAR)
    .fetch_all(db)
    .await
}

/// `except` is a memory left out of the examples, since the caller has just
/// written it.
async fn describe(
    db: &mut PgConnection,
    ids: &[Uuid],
    except: Option<Uuid>,
) -> Result<Vec<Entity>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "SELECT e.id, e.type, \
         ARRAY(SELECT name FROM memory_entities WHERE entity_id = e.id \
         GROUP BY name ORDER BY length(name) DESC, name) AS names, \
         ARRAY(SELECT DISTINCT key FROM memory_entities WHERE entity_id = e.id \
         AND key IS NOT NULL ORDER BY key) AS keys, \
         (SELECT m.content FROM memories m JOIN memory_entities n ON n.memory_id = m.id \
         WHERE n.entity_id = e.id AND m.superseded_at IS NULL AND m.id IS DISTINCT FROM $2 \
         ORDER BY m.created_at DESC LIMIT 1) AS example \
         FROM entities e WHERE e.id = ANY($1) ORDER BY e.created_at, e.id",
    )
    .bind(ids)
    .bind(except)
    .fetch_all(db)
    .await
}

async fn exists(db: &mut PgConnection, id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT FROM entities WHERE id = $1)")
        .bind(id)
        .fetch_one(db)
        .await
}

async fn create(db: &mut PgConnection, kind: &str) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar("INSERT INTO entities (type) VALUES ($1) RETURNING id")
        .bind(kind)
        .fetch_one(db)
        .await
}

async fn delete_unmentioned(db: &mut PgConnection, ids: &[Uuid]) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM entities e WHERE id = ANY($1) \
         AND NOT EXISTS (SELECT FROM memory_entities WHERE entity_id = e.id)",
    )
    .bind(ids)
    .execute(db)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(raw: &str) -> Option<(String, bool)> {
        EntityKey::parse(raw).map(|k| (k.text, k.shortened))
    }

    #[test]
    fn keeps_a_ticket_key_a_repo_and_a_plain_link() {
        for raw in [
            "ABC-123",
            "MY_APP-7",
            "acme/billing",
            "acme/billing#12",
            "https://acme.com/spec",
        ] {
            assert_eq!(key(raw), Some((raw.into(), false)));
        }
        assert_eq!(
            key(" https://Acme.com/Spec/ "),
            Some(("https://acme.com/Spec".into(), false))
        );
    }

    #[test]
    fn drops_the_parts_of_a_link_that_can_hold_a_secret() {
        assert_eq!(
            key("https://sam:hunter2@figma.com/design/x1?node-id=1&t=s3cret#access_token=abc"),
            Some(("https://figma.com/design/x1".into(), true))
        );
        assert_eq!(
            key("https://t0ken@acme.com/a"),
            Some(("https://acme.com/a".into(), false))
        );
    }

    #[test]
    fn refuses_what_is_neither_a_web_link_nor_a_short_key() {
        for raw in [
            "",
            "the billing spec",
            "postgres://sam:pw@host/db",
            "javascript://alert(1)",
            "figma.com/x?token=abc",
            "sam:pw@acme.com/x",
            "acme.com/x#access",
            "#12",
            "12",
            "billing",
            "acme-billing",
            "2024-10",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            "https://acme.com/ghp_abcdefghijklmnopqrstuvwxyz0123",
            "ghp_abcdefghijklmnopqrstuvwxyz0123",
        ] {
            assert_eq!(key(raw), None, "{raw}");
        }
    }

    #[test]
    fn keeps_a_name_as_written_unless_it_may_hold_a_secret() {
        for name in [
            "C# at acme/billing#12",
            "sam@acme.com",
            "mailto:sam@acme.com",
            "@types/node",
            "git@github.com:acme/billing.git",
            "main.rs#L10",
            "Is 2.0 ready?",
            "docs.acme.com/spec",
            "Spec (https://x.co/s)",
            "https://x.co/wiki/Oklahoma!",
        ] {
            assert_eq!(clean_name(name).as_deref(), Some(name));
        }
        for (raw, cleaned) in [
            (" Samantha\n Lee ", "Samantha Lee"),
            ("https://a:b@x.co/s?t=1", "https://x.co/s"),
        ] {
            assert_eq!(clean_name(raw).as_deref(), Some(cleaned));
        }
        for raw in [
            " ",
            "Spec https://x.co/s?t=1",
            "figma.com/x?token=abc",
            "wiki/plan?t=s3cret",
            "acme.com/x#access_token=abc",
            "sam:hunter2@acme.com",
            "sam@acme.com:hunter2@db.acme.com",
            "t0ken@acme.com/x",
            "bot ghp_abcdefghijklmnopqrstuvwxyz0123",
            "bot Bearer abcdefgh12345678",
            "Ledger postgres://sam:pw@db/ledger",
        ] {
            assert_eq!(clean_name(raw), None, "{raw}");
        }
    }

    #[test]
    fn reads_every_type_by_its_name() {
        for kind in EntityType::ALL {
            assert_eq!(EntityType::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::from_value::<EntityType>(kind.as_str().into()).unwrap(),
                kind
            );
        }
    }
}
