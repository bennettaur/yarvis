//! Freeform memories in Postgres, found by pgvector similarity and, for
//! recall, by the words in them.

use std::sync::Arc;

use chrono::{DateTime, SubsecRound, Utc};
use serde::Serialize;
use serde_json::{Map, Value};
use sqlx::{PgPool, Postgres, QueryBuilder};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::debug::{DebugScope, memory_debug, preview};
use super::embedder::{Embedder, EmbedderIdentity};
use super::entities::{self, copy_mentions, delete_memory};
use super::ranking::{MemoryScoreInput, score_memory};
use super::validity::{Validity, validity_at};
use super::{MemoryError, MemoryKind, utf16_len};

/// A memory as the routes return it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRecord {
    pub id: Uuid,
    pub content: String,
    pub kind: MemoryKind,
    pub source_ref: Option<Value>,
    pub metadata: Option<Value>,
    pub created_at: Timestamp,
    pub superseded_at: Option<Timestamp>,
    pub valid_from: Timestamp,
    pub valid_until: Option<Timestamp>,
    pub confirmed_at: Timestamp,
    pub confirm_count: i32,
    /// Whether the claim holds now, or at the `as_of` a search asked about.
    pub validity: Validity,
    /// Search only: what results are ordered by, similarity and word match
    /// scaled by strength and validity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// Search only: cosine similarity to the query, 0–1.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub similarity: Option<f64>,
    /// Search only: share of the query's words the memory holds, 0–1, with
    /// rare words counting for more. Unset when it holds none, or when the
    /// search didn't look for words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub word_match: Option<f64>,
    /// Search only: how much weight the memory keeps after going unconfirmed
    /// (`ranking.rs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strength: Option<f64>,
}

/// The columns every read selects. The embedding is deliberately not among
/// them: it is 6 KiB a row and nothing returns it. A macro so queries can
/// `concat!` it into static SQL.
macro_rules! record_columns {
    () => {
        "id, content, kind, source_ref, metadata, created_at, superseded_at, valid_from, \
         valid_until, confirmed_at, confirm_count"
    };
}

#[derive(sqlx::FromRow)]
struct MemoryRow {
    id: Uuid,
    content: String,
    kind: String,
    source_ref: Option<Value>,
    metadata: Option<Value>,
    created_at: DateTime<Utc>,
    superseded_at: Option<DateTime<Utc>>,
    valid_from: DateTime<Utc>,
    valid_until: Option<DateTime<Utc>>,
    confirmed_at: DateTime<Utc>,
    confirm_count: i32,
}

#[derive(sqlx::FromRow)]
struct SearchRow {
    #[sqlx(flatten)]
    row: MemoryRow,
    distance: Option<f64>,
    #[sqlx(default)]
    word_match: Option<f64>,
}

impl MemoryRow {
    /// `valid_at` is the instant the record's validity is judged against.
    fn into_record(self, valid_at: DateTime<Utc>) -> Result<MemoryRecord, MemoryError> {
        let kind = MemoryKind::parse(&self.kind)
            .ok_or_else(|| MemoryError::UnknownKind(self.kind.clone()))?;
        Ok(MemoryRecord {
            id: self.id,
            content: self.content,
            kind,
            source_ref: self.source_ref,
            metadata: self.metadata,
            created_at: Timestamp(self.created_at),
            superseded_at: self.superseded_at.map(Timestamp),
            valid_from: Timestamp(self.valid_from),
            valid_until: self.valid_until.map(Timestamp),
            confirmed_at: Timestamp(self.confirmed_at),
            confirm_count: self.confirm_count,
            validity: validity_at(self.valid_from, self.valid_until, valid_at),
            score: None,
            similarity: None,
            word_match: None,
            strength: None,
        })
    }
}

/// Filters for browsing stored memories (the management UI, recaps).
#[derive(Debug, Clone, Default)]
pub struct MemoryListOptions {
    /// Match any of these kinds. Empty matches every kind.
    pub kinds: Vec<MemoryKind>,
    /// Only memories created at or after this instant.
    pub since: Option<DateTime<Utc>>,
    /// Only memories created at or before this instant. The limit applies in
    /// the query, so a caller filtering an upper bound afterwards would get
    /// the newest rows and then discard them.
    pub until: Option<DateTime<Utc>>,
    /// Apply `since` and `until` to when the claim starts holding instead.
    pub by_valid_from: bool,
    /// Defaults to 100.
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    /// Include memories the user has since corrected.
    pub include_superseded: bool,
    /// Only memories that name this entity.
    pub about: Option<Uuid>,
}

/// How a search picks memories, and which it leaves out.
#[derive(Debug, Clone, Default)]
pub struct MemorySearchOptions {
    pub kinds: Vec<MemoryKind>,
    /// Include superseded memories. Off by default, because a corrected fact
    /// resurfacing in recall is what superseding is meant to prevent.
    pub include_superseded: bool,
    /// Only memories whose claim held at this instant, using the validity
    /// windows as they stand today, so a correction made since still applies.
    /// A superseded memory counts up to where its replacement took over, so
    /// this overrides `include_superseded`. Superseded rows are outside the
    /// HNSW index, so such a search scans every row; that is acceptable only
    /// because it is rare.
    pub as_of: Option<DateTime<Utc>>,
    /// Rank every row that passes the filters instead of the HNSW index's
    /// candidates. The index applies a `kind` filter after choosing its
    /// candidates, so when the planner misjudges how selective the filter is
    /// a search for a rare kind can come back short. Only for kinds small
    /// enough to scan.
    pub exact: bool,
    /// Also find memories by the query's words, and rank those higher. For
    /// recall. Off by default, because decision precedents and replacement
    /// checks compare similarities with fixed thresholds and need the nearest
    /// memories only.
    pub match_words: bool,
}

/// What a write records beyond the text itself.
#[derive(Debug, Clone, Default)]
pub struct MemoryWrite {
    /// Defaults to `fact`.
    pub kind: Option<MemoryKind>,
    pub source_ref: Option<Value>,
    pub metadata: Option<Map<String, Value>>,
    /// When the claim starts holding. Defaults to now.
    pub valid_from: Option<DateTime<Utc>>,
    /// When the claim needs re-checking. Unset means it holds until corrected.
    pub valid_until: Option<DateTime<Utc>>,
    /// The text the memory is found by, when that differs from what it says.
    /// A decision is found by its situation and question, while its content
    /// also records the answer. Kept in metadata so a re-embed uses it too.
    pub search_text: Option<String>,
}

/// One item of a batched insert.
#[derive(Debug, Clone, Default)]
pub struct MemoryInput {
    pub content: String,
    pub write: MemoryWrite,
}

/// Fields an edit may change. A content change re-embeds. Metadata is not
/// editable: it holds provenance the writer set (an ingested chunk's source
/// and position, the embedder identity), which a wholesale replace would drop.
#[derive(Debug, Clone, Default)]
pub struct MemoryPatch {
    pub content: Option<String>,
    pub kind: Option<MemoryKind>,
}

/// One group of stored memories sharing an embedder identity, as stored
/// (any JSON, or none).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredEmbedderGroup {
    pub embedder: Option<Value>,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedderHealth {
    pub active: EmbedderIdentity,
    pub stored: Vec<StoredEmbedderGroup>,
    /// Stored memories not produced by the active embedder.
    pub mismatched_count: i64,
    /// Every stored memory matches the active embedder.
    pub ok: bool,
}

/// A search reads this many times `limit` nearest neighbours before
/// re-ranking, because decay and expiry can lift a somewhat weaker match over
/// a stronger one. Four is a guess at how far down that reaches.
const CANDIDATE_MULTIPLIER: i64 = 4;

/// The most candidates worth reading: pgvector's default `hnsw.ef_search`,
/// the most rows an HNSW index scan returns.
const MAX_CANDIDATES: i64 = 40;

/// The text a stored memory was embedded from, in SQL: its `searchText` if it
/// has one, else its content.
macro_rules! embedded_text_sql {
    () => {
        "CASE WHEN jsonb_typeof(metadata->'searchText') = 'string' \
         THEN metadata->>'searchText' ELSE content END"
    };
}

/// A memory's words, in SQL. It must stay the same as the expression in
/// `memories_words_idx`, or Postgres can't use the index.
macro_rules! indexed_words_sql {
    () => {
        "to_tsvector('simple', translate(left(content, 100000), '/<', '  '))"
    };
}

pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Reads and writes memories. Writes that embed take the [`Embedder`], so
/// browsing never has to pick one.
#[derive(Clone)]
pub struct MemoryStore {
    pool: PgPool,
    clock: Clock,
}

impl MemoryStore {
    pub fn new(pool: PgPool) -> Self {
        Self::with_clock(pool, Arc::new(Utc::now))
    }

    pub fn with_clock(pool: PgPool, clock: Clock) -> Self {
        Self { pool, clock }
    }

    /// Postgres keeps microseconds, so a time this hands out reads back equal.
    fn now(&self) -> DateTime<Utc> {
        (self.clock)().trunc_subsecs(6)
    }

    pub async fn add(
        &self,
        embedder: &Embedder,
        content: &str,
        write: MemoryWrite,
    ) -> Result<MemoryRecord, MemoryError> {
        let embedding = embedder
            .embed(write.search_text.as_deref().unwrap_or(content))
            .await?;
        let now = self.now();
        let identity = embedder.identity();
        let kind = write.kind.unwrap_or_default();
        let metadata = stamped_metadata(write.metadata, write.search_text, &identity);
        let row: MemoryRow = sqlx::query_as(concat!(
            "INSERT INTO memories (content, kind, source_ref, metadata, embedding, valid_from, \
             valid_until, confirmed_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             RETURNING ",
            record_columns!()
        ))
        .bind(content)
        .bind(kind.as_str())
        .bind(write.source_ref)
        .bind(metadata)
        .bind(super::vector::VectorRef(&embedding))
        .bind(write.valid_from.unwrap_or(now))
        .bind(write.valid_until)
        .bind(now)
        .fetch_one(&self.pool)
        .await?;
        memory_debug(DebugScope::Memory, || {
            format!(
                "add id={} kind={} chars={} embedder={} → stored",
                row.id,
                row.kind,
                utf16_len(content),
                embedder.kind()
            )
        });
        row.into_record(now)
    }

    /// Adds several memories with one embedding call and one insert.
    pub async fn add_many(
        &self,
        embedder: &Embedder,
        items: Vec<MemoryInput>,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let texts: Vec<&str> = items
            .iter()
            .map(|i| i.write.search_text.as_deref().unwrap_or(&i.content))
            .collect();
        let embeddings = embedder.embed_many(&texts).await?;
        drop(texts);
        let now = self.now();
        let identity = embedder.identity();

        let mut contents = Vec::with_capacity(items.len());
        let mut kinds = Vec::with_capacity(items.len());
        let mut source_refs = Vec::with_capacity(items.len());
        let mut metadata = Vec::with_capacity(items.len());
        let mut valid_from = Vec::with_capacity(items.len());
        let mut valid_until = Vec::with_capacity(items.len());
        for item in items {
            let write = item.write;
            kinds.push(write.kind.unwrap_or_default().as_str());
            valid_from.push(write.valid_from.unwrap_or(now));
            valid_until.push(write.valid_until);
            metadata.push(stamped_metadata(
                write.metadata,
                write.search_text,
                &identity,
            ));
            source_refs.push(write.source_ref);
            contents.push(item.content);
        }
        let vectors: Vec<_> = embeddings
            .iter()
            .map(|v| super::vector::VectorRef(v))
            .collect();
        // One statement whatever the count: binding each row's values would
        // run into Postgres's 65535-parameter limit on a large document.
        let rows: Vec<MemoryRow> = sqlx::query_as(concat!(
            "INSERT INTO memories (content, kind, source_ref, metadata, embedding, valid_from, \
             valid_until, confirmed_at) \
             SELECT t.content, t.kind, t.source_ref, t.metadata, t.embedding, t.valid_from, \
             t.valid_until, $8 \
             FROM unnest($1::text[], $2::text[], $3::jsonb[], $4::jsonb[], $5::vector[], \
             $6::timestamptz[], $7::timestamptz[]) WITH ORDINALITY \
             AS t(content, kind, source_ref, metadata, embedding, valid_from, valid_until, ord) \
             ORDER BY t.ord \
             RETURNING ",
            record_columns!()
        ))
        .bind(&contents)
        .bind(&kinds)
        .bind(&source_refs)
        .bind(&metadata)
        .bind(&vectors)
        .bind(&valid_from)
        .bind(&valid_until)
        .bind(now)
        .fetch_all(&self.pool)
        .await?;
        memory_debug(DebugScope::Memory, || {
            format!(
                "addMany count={} embedder={} → stored",
                rows.len(),
                embedder.kind()
            )
        });
        rows.into_iter().map(|r| r.into_record(now)).collect()
    }

    pub async fn search(
        &self,
        embedder: &Embedder,
        query: &str,
        limit: i64,
        options: &MemorySearchOptions,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let query_vector = embedder.embed_query(query).await?;
        let mut sql = QueryBuilder::<Postgres>::new(concat!("SELECT ", record_columns!(), ", ("));
        sql.push("embedding <=> ")
            .push_bind(super::vector::VectorRef(&query_vector))
            // `+ 0` keeps the planner off the HNSW index, which can only
            // serve the bare operator.
            .push(if options.exact { ") + 0" } else { ")" })
            .push(" AS distance FROM memories WHERE true");
        Self::push_search_conditions(&mut sql, options);
        // The alias is the same expression, so each row's distance is
        // computed once and the index can still serve the order. The limit
        // is a literal rather than a parameter: under a generic plan the
        // planner can't see a bound limit and may skip the HNSW index.
        let limit = limit.max(0);
        let candidates = limit.max(
            limit
                .saturating_mul(CANDIDATE_MULTIPLIER)
                .min(MAX_CANDIDATES),
        );
        sql.push(format_args!(" ORDER BY distance LIMIT {candidates}"));
        let mut rows: Vec<SearchRow> = sql.build_query_as().fetch_all(&self.pool).await?;
        if options.match_words {
            let near: Vec<Uuid> = rows.iter().map(|r| r.row.id).collect();
            for found in self
                .word_matches(&query_vector, query, &near, candidates, options)
                .await?
            {
                match rows.iter_mut().find(|r| r.row.id == found.row.id) {
                    Some(row) => row.word_match = found.word_match,
                    None => rows.push(found),
                }
            }
        }

        let now = self.now();
        let valid_at = options.as_of.unwrap_or(now);
        let mut results = rows
            .into_iter()
            .map(|r| {
                let input = MemoryScoreInput {
                    kind: MemoryKind::parse(&r.row.kind).unwrap_or_default(),
                    similarity: similarity_from(r.distance),
                    word_match: r.word_match.unwrap_or(0.0),
                    valid_from: r.row.valid_from,
                    valid_until: r.row.valid_until,
                    confirmed_at: r.row.confirmed_at,
                    confirm_count: r.row.confirm_count,
                };
                let scored = score_memory(&input, now, valid_at);
                let mut record = r.row.into_record(valid_at)?;
                record.score = Some(scored.score);
                record.similarity = Some(scored.similarity);
                record.word_match = r.word_match;
                record.strength = Some(scored.strength);
                Ok(record)
            })
            .collect::<Result<Vec<_>, MemoryError>>()?;
        // Stable, so equal scores keep the nearest memories first, then those
        // found only by their words.
        results.sort_by(|a, b| b.score.unwrap_or(0.0).total_cmp(&a.score.unwrap_or(0.0)));
        results.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        memory_debug(DebugScope::Memory, || {
            let top = results
                .first()
                .and_then(|r| r.score)
                .map(|s| format!(" (top score {s:.3})"))
                .unwrap_or_default();
            format!(
                "search q=\"{}\" → {} hits{top}",
                preview(query, 60),
                results.len()
            )
        });
        Ok(results)
    }

    /// The conditions the vector and word halves of a search share.
    fn push_search_conditions(sql: &mut QueryBuilder<Postgres>, options: &MemorySearchOptions) {
        if !options.kinds.is_empty() {
            sql.push(" AND kind = ANY(")
                .push_bind(kind_strings(&options.kinds))
                .push(")");
        }
        if let Some(as_of) = options.as_of {
            sql.push(" AND valid_from <= ")
                .push_bind(as_of)
                .push(" AND (valid_until IS NULL OR valid_until > ")
                .push_bind(as_of)
                .push(")");
        } else if !options.include_superseded {
            sql.push(" AND superseded_at IS NULL");
        }
    }

    /// The `near` memories that hold any of the query's words, then the others
    /// that match best, up to `limit` plus the size of `near` in all. A word
    /// weighs more the fewer memories hold it, so in "what did Sam deploy" the
    /// name counts for more than "deploy". A word no memory holds weighs as
    /// much as one held once, so matching only the rest isn't a full match.
    async fn word_matches(
        &self,
        query_vector: &[f32],
        query: &str,
        near: &[Uuid],
        limit: i64,
        options: &MemorySearchOptions,
    ) -> Result<Vec<SearchRow>, MemoryError> {
        // words: the query's words, each as a full-text query.
        // hits: which memories hold each word.
        // weights: ln(1 + memories searched / memories holding the word).
        // matches: each memory's share of the total weight.
        //
        // The 'english' configuration is used only to drop words such as
        // "what" and "the". It keeps the pieces of "I'm" and "didn't", so
        // those are listed, except "won", "haven" and "shan", which are words
        // or names of their own. The words themselves are matched as written.
        let mut sql = QueryBuilder::<Postgres>::new(
            "WITH words AS MATERIALIZED (\
             SELECT word, quote_literal(word)::tsquery AS query \
             FROM unnest(tsvector_to_array(to_tsvector('simple', ",
        );
        // Slashes and `<` become spaces here as they do in the index. Postgres
        // rejects text holding a NUL.
        sql.push_bind(query.replace(['/', '<', '\0'], " "))
            .push(concat!(
                "))) AS word WHERE to_tsvector('english', word) <> '' \
             AND word <> ALL ('{d,ll,m,re,ve,ain,aren,couldn,didn,doesn,hadn,\
             hasn,isn,mightn,mustn,needn,shouldn,wasn,weren,wouldn}')), \
             hits AS MATERIALIZED (SELECT id, word FROM words JOIN memories ON ",
                indexed_words_sql!(),
                " @@ query WHERE true",
            ));
        Self::push_search_conditions(&mut sql, options);
        sql.push(
            "), weights AS MATERIALIZED (\
             SELECT word, ln(1 + (SELECT count(*) FROM memories WHERE true",
        );
        Self::push_search_conditions(&mut sql, options);
        sql.push(
            ")::float8 / greatest(count(id), 1)) AS weight \
             FROM words LEFT JOIN hits USING (word) GROUP BY word), \
             matches AS (SELECT id, sum(weight) / (SELECT sum(weight) FROM weights) AS word_match \
             FROM hits JOIN weights USING (word) GROUP BY id) ",
        );
        // A missing embedding counts as unrelated here, so a memory only this
        // query finds is ranked by its words alone.
        let limit = limit.saturating_add(near.len() as i64);
        sql.push(concat!(
            "SELECT ",
            record_columns!(),
            ", coalesce(embedding <=> "
        ))
        .push_bind(super::vector::VectorRef(query_vector))
        .push(
            ", 'NaN'::float8) AS distance, word_match \
             FROM matches JOIN memories USING (id) ORDER BY id = ANY(",
        )
        .push_bind(near)
        .push(format_args!(
            ") DESC, word_match DESC, distance LIMIT {limit}"
        ));
        Ok(sql.build_query_as().fetch_all(&self.pool).await?)
    }

    /// The WHERE list and count share, so a page's total matches its rows.
    fn push_list_conditions(sql: &mut QueryBuilder<Postgres>, options: &MemoryListOptions) {
        sql.push(" WHERE true");
        if !options.kinds.is_empty() {
            sql.push(" AND kind = ANY(")
                .push_bind(kind_strings(&options.kinds))
                .push(")");
        }
        let date = if options.by_valid_from {
            "valid_from"
        } else {
            "created_at"
        };
        if let Some(since) = options.since {
            sql.push(format!(" AND {date} >= ")).push_bind(since);
        }
        if let Some(until) = options.until {
            sql.push(format!(" AND {date} <= ")).push_bind(until);
        }
        if !options.include_superseded {
            sql.push(" AND superseded_at IS NULL");
        }
        if let Some(entity) = options.about {
            sql.push(" AND id IN (SELECT memory_id FROM memory_entities WHERE entity_id = ")
                .push_bind(entity)
                .push(")");
        }
    }

    /// Current memories with one of `names` (or keys) left unclear, and ones
    /// that hold it in their text, newest first. The text ones skip memories
    /// linked to one of `entities`, and those where the name is linked to
    /// another entity.
    pub async fn unlinked_with_names(
        &self,
        names: &[String],
        entities: &[Uuid],
        limit: i64,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let rows: Vec<MemoryRow> = sqlx::query_as(concat!(
            "SELECT ",
            record_columns!(),
            " FROM memories WHERE superseded_at IS NULL AND id IN (\
             SELECT memory_id FROM memory_entities WHERE entity_id IS NULL \
             AND (lower(name) = ANY(ARRAY(SELECT lower(n) FROM unnest($1::text[]) AS n)) \
             OR lower(key) = ANY(ARRAY(SELECT lower(n) FROM unnest($1::text[]) AS n))) \
             UNION SELECT id FROM memories WHERE ",
            indexed_words_sql!(),
            " @@ ANY(ARRAY(SELECT phraseto_tsquery('simple', translate(n, '/<', '  ')) \
             FROM unnest($1::text[]) AS n)) \
             AND NOT EXISTS (SELECT FROM memory_entities e \
             WHERE e.memory_id = memories.id AND (e.entity_id = ANY($2) \
             OR (e.entity_id IS NOT NULL AND lower(e.name) IN \
             (SELECT lower(n) FROM unnest($1::text[]) AS n))))) \
             ORDER BY created_at DESC LIMIT $3"
        ))
        .bind(names)
        .bind(entities)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        let now = self.now();
        rows.into_iter().map(|r| r.into_record(now)).collect()
    }

    /// Newest first.
    pub async fn list(
        &self,
        options: &MemoryListOptions,
    ) -> Result<Vec<MemoryRecord>, MemoryError> {
        let mut sql = QueryBuilder::new(concat!("SELECT ", record_columns!(), " FROM memories"));
        Self::push_list_conditions(&mut sql, options);
        sql.push(" ORDER BY created_at DESC LIMIT ")
            .push_bind(options.limit.unwrap_or(100))
            .push(" OFFSET ")
            .push_bind(options.offset.unwrap_or(0));
        let rows: Vec<MemoryRow> = sql.build_query_as().fetch_all(&self.pool).await?;
        let now = self.now();
        rows.into_iter().map(|r| r.into_record(now)).collect()
    }

    pub async fn count(&self, options: &MemoryListOptions) -> Result<i64, MemoryError> {
        let mut sql = QueryBuilder::new("SELECT count(*) FROM memories");
        Self::push_list_conditions(&mut sql, options);
        Ok(sql.build_query_scalar().fetch_one(&self.pool).await?)
    }

    pub async fn get(&self, id: Uuid) -> Result<Option<MemoryRecord>, MemoryError> {
        let row: Option<MemoryRow> = sqlx::query_as(concat!(
            "SELECT ",
            record_columns!(),
            " FROM memories WHERE id = $1"
        ))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| r.into_record(self.now())).transpose()
    }

    pub async fn update(
        &self,
        embedder: &Embedder,
        id: Uuid,
        patch: MemoryPatch,
    ) -> Result<Option<MemoryRecord>, MemoryError> {
        let Some(existing) = self.get(id).await? else {
            return Ok(None);
        };
        // A changed claim needs a new vector, or the memory stays findable by
        // its old wording and not its new one. Its search text described the
        // old wording, so the vector comes from the new content and the
        // search text is dropped.
        let embedding = match &patch.content {
            Some(content) if *content != existing.content => Some(embedder.embed(content).await?),
            _ => None,
        };
        let mut sql = QueryBuilder::<Postgres>::new("UPDATE memories SET updated_at = ");
        sql.push_bind(self.now());
        if let Some(content) = &patch.content {
            sql.push(", content = ").push_bind(content);
        }
        if let Some(kind) = patch.kind {
            sql.push(", kind = ").push_bind(kind.as_str());
        }
        if let Some(embedding) = &embedding {
            // The vector and the identity beside it change together, or
            // `embedder_health` reports the memory as made by whatever model
            // last touched it.
            let mut metadata = object_or_empty(existing.metadata);
            metadata.remove("searchText");
            metadata.insert("embedder".into(), identity_value(&embedder.identity()));
            sql.push(", embedding = ")
                .push_bind(super::vector::VectorRef(embedding))
                .push(", metadata = ")
                .push_bind(Value::Object(metadata));
        }
        sql.push(" WHERE id = ")
            .push_bind(id)
            .push(concat!(" RETURNING ", record_columns!()));
        let row: Option<MemoryRow> = sql.build_query_as().fetch_optional(&self.pool).await?;
        row.map(|r| r.into_record(self.now())).transpose()
    }

    /// Replaces a memory's claim with a corrected one: the new text is stored
    /// as its own memory and the old row is marked superseded and pointed at
    /// it. The new one names the same entities until it is given its own.
    /// `None` for a missing memory, or one already corrected.
    pub async fn supersede(
        &self,
        embedder: &Embedder,
        id: Uuid,
        content: &str,
        write: MemoryWrite,
    ) -> Result<Option<MemoryRecord>, MemoryError> {
        // Embedded before the transaction, so the row lock isn't held across
        // a call to the embeddings provider.
        let embedding = embedder
            .embed(write.search_text.as_deref().unwrap_or(content))
            .await?;
        let now = self.now();
        let mut tx = self.pool.begin().await?;
        // An entity this memory names must not be deleted while the name is
        // being copied.
        entities::lock(&mut tx).await?;
        // Locked, so two corrections of one memory racing (parallel tool
        // calls, or two instances sharing the database) can't both pass the
        // check and leave two live replacements.
        let existing: Option<MemoryRow> = sqlx::query_as(concat!(
            "SELECT ",
            record_columns!(),
            " FROM memories WHERE id = $1 FOR UPDATE"
        ))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(existing) = existing.filter(|e| e.superseded_at.is_none()) else {
            return Ok(None);
        };
        let kind = write
            .kind
            .or_else(|| MemoryKind::parse(&existing.kind))
            .unwrap_or_default();
        let source_ref = write.source_ref.or(existing.source_ref);
        let metadata = stamped_metadata(write.metadata, write.search_text, &embedder.identity());
        let replacement: MemoryRow = sqlx::query_as(concat!(
            "INSERT INTO memories (content, kind, source_ref, metadata, embedding, valid_from, \
             valid_until, confirmed_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
             RETURNING ",
            record_columns!()
        ))
        .bind(content)
        .bind(kind.as_str())
        .bind(source_ref)
        .bind(metadata)
        .bind(super::vector::VectorRef(&embedding))
        .bind(write.valid_from.unwrap_or(now))
        .bind(write.valid_until)
        .bind(now)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE memories SET superseded_at = $2, superseded_by_id = $3, valid_until = $4, \
             updated_at = $2 WHERE id = $1",
        )
        .bind(id)
        .bind(now)
        .bind(replacement.id)
        .bind(superseded_valid_until(
            existing.valid_from,
            existing.valid_until,
            replacement.valid_from,
        ))
        .execute(&mut *tx)
        .await?;
        copy_mentions(&mut tx, id, replacement.id).await?;
        tx.commit().await?;
        memory_debug(DebugScope::Memory, || {
            format!("supersede id={id} → {}", replacement.id)
        });
        replacement.into_record(now).map(Some)
    }

    /// Records that a memory was checked and still holds: restarts its decay
    /// and extends its validity. `valid_until` is the new end; left out, the
    /// length of window the memory had is applied again from now
    /// ([`extended_valid_until`]). `None` for a missing or superseded memory.
    pub async fn confirm(
        &self,
        id: Uuid,
        valid_until: Option<DateTime<Utc>>,
    ) -> Result<Option<MemoryRecord>, MemoryError> {
        let Some(existing) = self.get(id).await? else {
            return Ok(None);
        };
        if existing.superseded_at.is_some() {
            return Ok(None);
        }
        let now = self.now();
        let valid_until = valid_until.or_else(|| {
            extended_valid_until(
                existing.valid_from.0,
                existing.valid_until.map(|t| t.0),
                existing.confirmed_at.0,
                now,
            )
        });
        // Re-checked in the write: a correction landing after the read above
        // must not have its closed window reopened by this confirmation.
        let row: Option<MemoryRow> = sqlx::query_as(concat!(
            "UPDATE memories SET confirmed_at = $2, confirm_count = confirm_count + 1, \
             valid_until = $3, updated_at = $2 WHERE id = $1 AND superseded_at IS NULL \
             RETURNING ",
            record_columns!()
        ))
        .bind(id)
        .bind(now)
        .bind(valid_until)
        .fetch_optional(&self.pool)
        .await?;
        memory_debug(DebugScope::Memory, || {
            format!(
                "confirm id={id} count={}",
                row.as_ref()
                    .map_or_else(|| "undefined".into(), |r| r.confirm_count.to_string())
            )
        });
        row.map(|r| r.into_record(now)).transpose()
    }

    pub async fn delete(&self, id: Uuid) -> Result<bool, MemoryError> {
        let mut tx = self.pool.begin().await?;
        let deleted = delete_memory(&mut tx, id).await?;
        tx.commit().await?;
        Ok(deleted)
    }

    /// The active embedder and whether any stored memories were made by
    /// another. A mismatch means recall is unreliable until those memories are
    /// re-embedded, since vectors from different models aren't comparable.
    /// Memories with an embedding but no recorded identity (from before
    /// identity stamping) count as a mismatch.
    pub async fn embedder_health(
        &self,
        active: EmbedderIdentity,
    ) -> Result<EmbedderHealth, MemoryError> {
        let stored: Vec<(Option<Value>, i64)> = sqlx::query_as(
            "SELECT metadata->'embedder', count(*) FROM memories \
             WHERE embedding IS NOT NULL GROUP BY metadata->'embedder'",
        )
        .fetch_all(&self.pool)
        .await?;
        let stored: Vec<StoredEmbedderGroup> = stored
            .into_iter()
            .map(|(embedder, count)| StoredEmbedderGroup { embedder, count })
            .collect();
        let mismatched_count = stored
            .iter()
            .filter(|g| !identity_matches(g.embedder.as_ref(), &active))
            .map(|g| g.count)
            .sum();
        Ok(EmbedderHealth {
            active,
            stored,
            mismatched_count,
            ok: mismatched_count == 0,
        })
    }

    /// Re-embeds every memory with the active embedder, updating the vector
    /// and the recorded identity. Used after a dimension change or a switch
    /// of provider. Pages through the table by id, `batch_size` rows per
    /// embedding call and one UPDATE per batch, so neither the texts nor the
    /// round trips grow with the table.
    pub async fn reembed_all(
        &self,
        embedder: &Embedder,
        batch_size: i64,
    ) -> Result<usize, MemoryError> {
        let identity = identity_value(&embedder.identity());
        let mut after: Option<Uuid> = None;
        let mut updated = 0;
        loop {
            let batch: Vec<(Uuid, String)> = sqlx::query_as(concat!(
                "SELECT id, ",
                embedded_text_sql!(),
                " FROM memories \
                 WHERE id > COALESCE($1, '00000000-0000-0000-0000-000000000000'::uuid) \
                 ORDER BY id LIMIT $2"
            ))
            .bind(after)
            .bind(batch_size)
            .fetch_all(&self.pool)
            .await?;
            let Some(last) = batch.last() else {
                break;
            };
            after = Some(last.0);
            let (ids, texts): (Vec<Uuid>, Vec<String>) = batch.into_iter().unzip();
            let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
            let embeddings = embedder.embed_many(&texts).await?;
            let vectors: Vec<_> = embeddings
                .iter()
                .map(|v| super::vector::VectorRef(v))
                .collect();
            sqlx::query(
                "UPDATE memories AS m SET embedding = u.embedding, \
                 metadata = CASE WHEN jsonb_typeof(m.metadata) = 'object' THEN m.metadata \
                 ELSE '{}'::jsonb END || jsonb_build_object('embedder', $3::jsonb) \
                 FROM unnest($1::uuid[], $2::vector[]) AS u(id, embedding) WHERE m.id = u.id",
            )
            .bind(&ids)
            .bind(&vectors)
            .bind(&identity)
            .execute(&self.pool)
            .await?;
            updated += ids.len();
        }
        Ok(updated)
    }
}

fn kind_strings(kinds: &[MemoryKind]) -> Vec<&'static str> {
    kinds.iter().map(|k| k.as_str()).collect()
}

fn identity_value(identity: &EmbedderIdentity) -> Value {
    serde_json::to_value(identity).expect("an identity serializes")
}

fn object_or_empty(value: Option<Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// Cosine similarity from pgvector's distance. A row the vector search returns
/// with no embedding has no distance, which counts as 0, so it gets a
/// similarity of 1. A NaN distance gets 0, since it would otherwise sort above
/// every match. It comes from a zero vector (the hash embedder's, for text with
/// no ASCII words), or from `word_matches` for a row with no embedding.
fn similarity_from(distance: Option<f64>) -> f64 {
    match distance {
        None => 1.0,
        Some(d) if d.is_finite() => 1.0 - d,
        Some(_) => 0.0,
    }
}

/// A write's metadata, with its search text, stamped with the embedder that
/// made its vector.
fn stamped_metadata(
    metadata: Option<Map<String, Value>>,
    search_text: Option<String>,
    identity: &EmbedderIdentity,
) -> Value {
    let mut metadata = metadata.unwrap_or_default();
    if let Some(search_text) = search_text.filter(|t| !t.is_empty()) {
        metadata.insert("searchText".into(), Value::String(search_text));
    }
    metadata.insert("embedder".into(), identity_value(identity));
    Value::Object(metadata)
}

fn identity_matches(stored: Option<&Value>, active: &EmbedderIdentity) -> bool {
    let Some(stored) = stored else {
        return false;
    };
    stored.get("kind").and_then(Value::as_str) == Some(active.kind.as_str())
        && stored.get("model").and_then(Value::as_str) == Some(active.model.as_str())
        && stored.get("dim").and_then(Value::as_f64) == Some(active.dim as f64)
}

/// Where a confirmation without an explicit end moves `valid_until`. The
/// window runs from the claim's start or its last confirmation, whichever is
/// later, to its `valid_until`, and is applied again from now (or from the
/// claim's start, if that is still ahead). One that had already closed when it
/// was recorded or last confirmed (an outage reported after it ended) keeps
/// its end.
pub fn extended_valid_until(
    valid_from: DateTime<Utc>,
    valid_until: Option<DateTime<Utc>>,
    confirmed_at: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let until = valid_until?;
    let window = until - valid_from.max(confirmed_at);
    if window <= chrono::Duration::zero() {
        return Some(until);
    }
    Some(now.max(valid_from) + window)
}

/// Where a corrected claim stops holding: where its replacement starts. If it
/// had already ended before then it keeps its own end, and if the replacement
/// starts before it did, it closes at its own start, recording that it never
/// held.
pub fn superseded_valid_until(
    valid_from: DateTime<Utc>,
    valid_until: Option<DateTime<Utc>>,
    replacement_start: DateTime<Utc>,
) -> DateTime<Utc> {
    let ended_at = valid_until.map_or(replacement_start, |own| own.min(replacement_start));
    valid_from.max(ended_at)
}
