//! The clipboard book: permanent snippets the palette searches and copies.
//!
//! Every write runs through the credential screen ([`screening`]), so the
//! refusal holds no matter which caller (the palette today, or any caller added later) is saving.

mod screening;

use std::borrow::Cow;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgPool;
use sqlx::types::Json as SqlJson;
use uuid::Uuid;
use yarvis_db::Timestamp;

use self::screening::{SecretFinding, detect_secret, is_js_space};
use super::{Patch, QueryPairs, json_body, parse_uuid};
use crate::AppState;
use crate::error::ApiError;

#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardEntry {
    pub id: Uuid,
    pub label: String,
    pub content: String,
    pub tags: SqlJson<Vec<String>>,
    pub pinned: bool,
    pub use_count: i32,
    pub last_used_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Default)]
pub struct NewEntry {
    pub label: String,
    pub content: String,
    pub tags: Option<Vec<String>>,
    pub pinned: Option<bool>,
}

/// What an update changes; a field left `None` is left alone.
#[derive(Debug, Default)]
pub struct EntryPatch {
    pub label: Option<String>,
    pub content: Option<String>,
    pub tags: Option<Vec<String>>,
    pub pinned: Option<bool>,
}

#[derive(Debug, Default)]
pub struct EntryFilter {
    /// Free-text match against label, content, and tags.
    pub query: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
pub enum ClipboardError {
    /// Text offered for storage looks like a credential.
    #[error("{}", refusal(.0))]
    CredentialRejected(SecretFinding),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

/// What a refused credential is told. Names the kind of match, never the text.
fn refusal(finding: &SecretFinding) -> String {
    format!("refusing to store the entry: it {}", finding.reason)
}

const DEFAULT_LIMIT: i64 = 200;

/// Normalizes tags to trimmed, deduplicated, lowercase values. Tags are
/// matched by substring in search, so casing differences would otherwise
/// split what the user means as one tag.
fn normalize_tags(tags: Option<Vec<String>>) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for tag in tags.unwrap_or_default() {
        let clean = tag.trim_matches(is_js_space).to_lowercase();
        if !clean.is_empty() && !seen.contains(&clean) {
            seen.push(clean);
        }
    }
    seen
}

/// Refuses text that looks like a credential.
fn assert_storable(text: &str) -> Result<(), ClipboardError> {
    match detect_secret(text) {
        Some(finding) => Err(ClipboardError::CredentialRejected(finding)),
        None => Ok(()),
    }
}

pub async fn create_entry(db: &PgPool, input: NewEntry) -> Result<ClipboardEntry, ClipboardError> {
    assert_storable(&input.content)?;
    Ok(sqlx::query_as(
        "INSERT INTO clipboard_entries (label, content, tags, pinned)
         VALUES ($1, $2, $3, $4) RETURNING *",
    )
    .bind(input.label)
    .bind(input.content)
    .bind(SqlJson(normalize_tags(input.tags)))
    .bind(input.pinned.unwrap_or(false))
    .fetch_one(db)
    .await?)
}

/// Lists entries in palette order: pinned first, then most recently used,
/// with never-used entries falling back to newest-first. An optional query
/// narrows by label, content, or tag.
pub async fn list_entries(db: &PgPool, filter: &EntryFilter) -> sqlx::Result<Vec<ClipboardEntry>> {
    // Like the sidecar, the query is not escaped: `%` and `_` in it act as
    // wildcards. One statement text for every filter, so it stays prepared.
    let pattern = filter
        .query
        .as_deref()
        .map(|q| q.trim_matches(is_js_space))
        .filter(|q| !q.is_empty())
        .map(|q| format!("%{q}%"));
    sqlx::query_as(
        // Tags are jsonb; cast to text so a tag substring matches the same way
        // a label substring does.
        "SELECT * FROM clipboard_entries
         WHERE $1::text IS NULL
            OR label ILIKE $1 OR content ILIKE $1 OR tags::text ILIKE $1
         ORDER BY pinned DESC, last_used_at DESC NULLS LAST, created_at DESC
         LIMIT $2",
    )
    .bind(pattern)
    .bind(filter.limit.unwrap_or(DEFAULT_LIMIT))
    .fetch_all(db)
    .await
}

/// `None` when there is no such entry.
pub async fn update_entry(
    db: &PgPool,
    id: Uuid,
    patch: EntryPatch,
) -> Result<Option<ClipboardEntry>, ClipboardError> {
    if let Some(content) = &patch.content {
        assert_storable(content)?;
    }
    Ok(sqlx::query_as(
        "UPDATE clipboard_entries SET
            updated_at = $2,
            label = COALESCE($3, label),
            content = COALESCE($4, content),
            tags = COALESCE($5, tags),
            pinned = COALESCE($6, pinned)
         WHERE id = $1 RETURNING *",
    )
    .bind(id)
    .bind(Timestamp::now())
    .bind(patch.label)
    .bind(patch.content)
    .bind(patch.tags.map(|t| SqlJson(normalize_tags(Some(t)))))
    .bind(patch.pinned)
    .fetch_optional(db)
    .await?)
}

pub async fn delete_entry(db: &PgPool, id: Uuid) -> sqlx::Result<Option<ClipboardEntry>> {
    sqlx::query_as("DELETE FROM clipboard_entries WHERE id = $1 RETURNING *")
        .bind(id)
        .fetch_optional(db)
        .await
}

/// Records that an entry was copied, which is what moves it up the palette's
/// list. `updated_at` is deliberately left alone: copying is not an edit.
pub async fn mark_entry_used(db: &PgPool, id: Uuid) -> sqlx::Result<Option<ClipboardEntry>> {
    sqlx::query_as(
        "UPDATE clipboard_entries SET use_count = use_count + 1, last_used_at = $2
         WHERE id = $1 RETURNING *",
    )
    .bind(id)
    .bind(Timestamp::now())
    .fetch_optional(db)
    .await
}

#[derive(Debug, Deserialize)]
struct ScanItem<'a> {
    #[serde(borrow)]
    id: Cow<'a, str>,
    #[serde(borrow)]
    text: Cow<'a, str>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
struct Flagged<'a> {
    id: &'a str,
    kind: &'static str,
    reason: &'static str,
}

/// Screens a batch of clipboard-history texts, returning one result per item
/// that looks like a credential. The caller (the palette) hides those rows
/// rather than offering them for copy or save.
fn scan_texts<'a>(items: &'a [ScanItem<'_>]) -> Vec<Flagged<'a>> {
    items
        .iter()
        .filter_map(|item| {
            detect_secret(&item.text).map(|finding| Flagged {
                id: &item.id,
                kind: finding.kind,
                reason: finding.reason,
            })
        })
        .collect()
}

/// Clipboard book routes, mounted under `/api/clipboard`.
///
/// `POST /scan` is the odd one out: it stores nothing. The Tauri app keeps
/// clipboard history in memory (`src-tauri/src/clipboard.rs`), and the palette
/// sends it through here so the credential screen has a single implementation
/// rather than one per process.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/scan", post(scan_route))
        .route("/entries", get(list_route).post(create_route))
        .route(
            "/entries/{id}",
            axum::routing::patch(patch_route).delete(delete_route),
        )
        .route("/entries/{id}/used", post(used_route))
}

/// A route's failure: a plain [`ApiError`], or the 422 that names the pattern
/// a refused credential matched, so the palette can explain *why* a save was
/// refused instead of showing a bare failure.
enum RouteError {
    Api(ApiError),
    Credential(SecretFinding),
}

type RouteResult<T> = Result<T, RouteError>;

impl IntoResponse for RouteError {
    fn into_response(self) -> Response {
        match self {
            Self::Api(e) => e.into_response(),
            Self::Credential(finding) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "error": refusal(&finding),
                    "secret": { "kind": finding.kind, "reason": finding.reason },
                })),
            )
                .into_response(),
        }
    }
}

impl From<ApiError> for RouteError {
    fn from(e: ApiError) -> Self {
        Self::Api(e)
    }
}

impl From<yarvis_db::DbError> for RouteError {
    fn from(e: yarvis_db::DbError) -> Self {
        Self::Api(e.into())
    }
}

impl From<sqlx::Error> for RouteError {
    fn from(e: sqlx::Error) -> Self {
        Self::Api(e.into())
    }
}

impl From<ClipboardError> for RouteError {
    fn from(e: ClipboardError) -> Self {
        match e {
            ClipboardError::CredentialRejected(finding) => Self::Credential(finding),
            ClipboardError::Db(e) => e.into(),
        }
    }
}

/// zod's limits from the sidecar's schemas, in code points.
const MAX_LABEL_LEN: usize = 200;
/// Cap on stored content: the book is for snippets, not documents.
const MAX_CONTENT_LEN: usize = 8_000;
const MAX_TAG_LEN: usize = 40;
const MAX_TAGS: usize = 20;
const MAX_QUERY_LEN: usize = 200;
const MAX_LIMIT: f64 = 500.0;
const MAX_SCAN_ITEMS: usize = 500;

fn bad_request(message: impl Into<String>) -> RouteError {
    ApiError::bad_request(message).into()
}

/// `1..=max` code points.
fn check_text(field: &str, value: &str, max: usize) -> RouteResult<()> {
    let len = value.chars().count();
    if len == 0 {
        return Err(bad_request(format!("{field} can't be empty")));
    }
    if len > max {
        return Err(bad_request(format!(
            "{field} is longer than {max} characters"
        )));
    }
    Ok(())
}

fn check_tags(tags: &[String]) -> RouteResult<()> {
    if tags.len() > MAX_TAGS {
        return Err(bad_request(format!(
            "tags has more than {MAX_TAGS} entries"
        )));
    }
    if tags.iter().any(|t| t.chars().count() > MAX_TAG_LEN) {
        return Err(bad_request(format!(
            "a tag is longer than {MAX_TAG_LEN} characters"
        )));
    }
    Ok(())
}

/// A field the sidecar's schema marked `.optional()`: absent is fine, `null`
/// is not.
fn reject_null<T>(field: &str, patch: Patch<T>) -> RouteResult<Option<T>> {
    match patch {
        Patch::Absent => Ok(None),
        Patch::Null => Err(bad_request(format!("{field} can't be null"))),
        Patch::Value(v) => Ok(Some(v)),
    }
}

#[derive(Serialize)]
struct ScanResponse<'a> {
    flagged: Vec<Flagged<'a>>,
}

#[derive(Deserialize)]
struct ScanBody<'a> {
    #[serde(borrow)]
    items: Vec<ScanItem<'a>>,
}

/// Scanning is pure computation, so it works with no database: clipboard
/// history stays screened even before the app is fully set up.
async fn scan_route(body: Bytes) -> RouteResult<Response> {
    let body: ScanBody = json_body(&body)?;
    if body.items.len() > MAX_SCAN_ITEMS {
        return Err(bad_request(format!(
            "items has more than {MAX_SCAN_ITEMS} entries"
        )));
    }
    if body.items.iter().any(|item| item.id.is_empty()) {
        return Err(bad_request("an item's id can't be empty"));
    }
    Ok(Json(ScanResponse {
        flagged: scan_texts(&body.items),
    })
    .into_response())
}

/// What `z.coerce.number()` made of a query value: JavaScript's `Number(raw)`.
fn js_number(raw: &str) -> Option<f64> {
    let s = raw.trim_matches(is_js_space);
    if s.is_empty() {
        return Some(0.0);
    }
    let radix = |digits: &str, radix| u64::from_str_radix(digits, radix).ok().map(|n| n as f64);
    match s.get(..2) {
        Some("0x" | "0X") => return radix(&s[2..], 16),
        Some("0o" | "0O") => return radix(&s[2..], 8),
        Some("0b" | "0B") => return radix(&s[2..], 2),
        _ => {}
    }
    if s.trim_start_matches(['+', '-']) == "Infinity" {
        return Some(if s.starts_with('-') {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    // Rust also reads `inf` and `nan`, which JavaScript doesn't.
    s.bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.' | b'e' | b'E'))
        .then(|| s.parse().ok())
        .flatten()
}

async fn list_route(
    State(state): State<AppState>,
    query: QueryPairs,
) -> RouteResult<Json<Vec<ClipboardEntry>>> {
    let text = query.get("query");
    if text.is_some_and(|q| q.chars().count() > MAX_QUERY_LEN) {
        return Err(bad_request(format!(
            "query is longer than {MAX_QUERY_LEN} characters"
        )));
    }
    let limit = match query.get("limit") {
        None => None,
        Some(raw) => {
            let n = js_number(raw)
                .filter(|n| n.fract() == 0.0 && (1.0..=MAX_LIMIT).contains(n))
                .ok_or_else(|| {
                    bad_request(format!("limit must be an integer from 1 to {MAX_LIMIT}"))
                })?;
            Some(n as i64)
        }
    };
    let filter = EntryFilter {
        query: text.map(str::to_owned),
        limit,
    };
    Ok(Json(list_entries(state.db.pool()?, &filter).await?))
}

#[derive(Deserialize)]
struct CreateBody {
    label: String,
    content: String,
    #[serde(default)]
    tags: Patch<Vec<String>>,
    #[serde(default)]
    pinned: Patch<bool>,
}

async fn create_route(
    State(state): State<AppState>,
    body: Bytes,
) -> RouteResult<(StatusCode, Json<ClipboardEntry>)> {
    let body: CreateBody = json_body(&body)?;
    check_text("label", &body.label, MAX_LABEL_LEN)?;
    check_text("content", &body.content, MAX_CONTENT_LEN)?;
    let tags = reject_null("tags", body.tags)?;
    if let Some(tags) = &tags {
        check_tags(tags)?;
    }
    let pinned = reject_null("pinned", body.pinned)?;
    let entry = create_entry(
        state.db.pool()?,
        NewEntry {
            label: body.label,
            content: body.content,
            tags,
            pinned,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(entry)))
}

#[derive(Deserialize)]
struct PatchBody {
    #[serde(default)]
    label: Patch<String>,
    #[serde(default)]
    content: Patch<String>,
    #[serde(default)]
    tags: Patch<Vec<String>>,
    #[serde(default)]
    pinned: Patch<bool>,
}

async fn patch_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Json<ClipboardEntry>> {
    let body: PatchBody = json_body(&body)?;
    let label = reject_null("label", body.label)?;
    if let Some(label) = &label {
        check_text("label", label, MAX_LABEL_LEN)?;
    }
    let content = reject_null("content", body.content)?;
    if let Some(content) = &content {
        check_text("content", content, MAX_CONTENT_LEN)?;
    }
    let tags = reject_null("tags", body.tags)?;
    if let Some(tags) = &tags {
        check_tags(tags)?;
    }
    let patch = EntryPatch {
        label,
        content,
        tags,
        pinned: reject_null("pinned", body.pinned)?,
    };
    let Some(id) = parse_uuid(&id) else {
        // The screen runs before the lookup, as in the sidecar: a credential
        // is refused whether or not the entry exists.
        if let Some(content) = &patch.content {
            assert_storable(content)?;
        }
        return Err(ApiError::not_found().into());
    };
    update_entry(state.db.pool()?, id, patch)
        .await?
        .map(Json)
        .ok_or_else(|| ApiError::not_found().into())
}

async fn used_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> RouteResult<Json<ClipboardEntry>> {
    let pool = state.db.pool()?;
    let entry = match parse_uuid(&id) {
        Some(id) => mark_entry_used(pool, id).await?,
        None => None,
    };
    entry.map(Json).ok_or_else(|| ApiError::not_found().into())
}

async fn delete_route(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> RouteResult<Json<ClipboardEntry>> {
    let pool = state.db.pool()?;
    let entry = match parse_uuid(&id) {
        Some(id) => delete_entry(pool, id).await?,
        None => None,
    };
    entry.map(Json).ok_or_else(|| ApiError::not_found().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_only_the_credential_shaped_items_in_a_scan_batch() {
        let item = |id: &'static str, text: &'static str| ScanItem {
            id: id.into(),
            text: text.into(),
        };
        let items = [
            item("a", "kubectl get pods"),
            item("b", "AKIAIOSFODNN7EXAMPLE"),
            item("c", "https://github.com/bennettaur/yarvis"),
        ];
        let flagged = scan_texts(&items);
        assert_eq!(flagged.iter().map(|f| f.id).collect::<Vec<_>>(), ["b"]);
        assert_eq!(flagged[0].kind, "aws-access-key-id");
    }

    #[test]
    fn js_number_reads_what_number_reads() {
        for (raw, expected) in [
            ("5", Some(5.0)),
            (" 5 ", Some(5.0)),
            ("", Some(0.0)),
            ("1e2", Some(100.0)),
            ("5.", Some(5.0)),
            ("0x10", Some(16.0)),
            ("+7", Some(7.0)),
            ("1.5", Some(1.5)),
            ("abc", None),
            ("inf", None),
            ("nan", None),
            ("5px", None),
            ("1_0", None),
        ] {
            assert_eq!(js_number(raw), expected, "{raw}");
        }
        assert_eq!(js_number("Infinity"), Some(f64::INFINITY));
    }

    #[test]
    fn tags_are_trimmed_lowercased_and_deduplicated_in_order() {
        let tags = normalize_tags(Some(vec![
            " K8s ".into(),
            "k8s".into(),
            "CLI".into(),
            "".into(),
            "  ".into(),
        ]));
        assert_eq!(tags, ["k8s", "cli"]);
    }
}
