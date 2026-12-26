//! The reviewer's feedback on a verification report, item by item: whether an
//! item was right, why it wasn't, and what they did with it (posted it, added
//! it to the workspace, asked about it). The weekly review reflection reads it
//! back to see which checks help and which are noise, so the reason is the
//! reviewer's own words and the item is stored as the report showed it.

use std::collections::HashSet;

use axum::body::Bytes;
use axum::extract::{Path, State as AxumState};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::agent_context::clip;
use super::drafts::agreed_drafts;
use super::routes_support::{fail, pr_ids};
use super::service::{ReviewResult, ReviewWorkspaceError, get_review_pr};
use super::verification::answer::Severity;
use super::verification::{ReportSection, VERIFICATION_RUN_KIND, run_sections};
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::features::{json_body, parse_uuid};

/// The parts of a report a reviewer can give feedback on.
pub const FEEDBACK_KINDS: [&str; 15] = [
    "summary",
    "mustRead",
    "mustReadFlag",
    "theme",
    "claim",
    "gap",
    "unclaimed",
    "change",
    "concern",
    "finding",
    "approach",
    "verdict",
    "riskLevel",
    "impact",
    MUTATION_KIND,
];

/// Mutation testing's result: its run is in `mutation_runs`, not a verification run.
const MUTATION_KIND: &str = "mutation";

pub const FEEDBACK_VERDICTS: [&str; 3] = ["accepted", "rejected", "rerated"];
/// What the reviewer did with an item. Each is kept once, with when it was
/// first done: doing it again says nothing new.
pub const FEEDBACK_ACTIONS: [&str; 3] = ["posted-pr", "added-workspace", "asked"];
/// What a reviewer can rerate an item to: a finding's severity or a risk
/// level, `none` included.
pub const FEEDBACK_RATINGS: [&str; 4] = ["none", "low", "medium", "high"];

const MAX_REASON_CHARS: usize = 2000;
/// Over this the body is refused; under it, the stored text is clipped.
const MAX_INPUT_CHARS: usize = 20_000;
/// Short enough for the unique index, which refuses entries past ~2.7 kB.
const MAX_ITEM_KEY_CHARS: usize = 1000;

/// Most rows a reflection reads in one window, so its prompt stays a size a
/// model can weigh.
pub const MAX_FEEDBACK_READ: i64 = 200;

/// One change to an item's feedback. `verdict` present (`Some(None)` clears it)
/// sets the verdict, rating and reason together; `action` adds what the
/// reviewer did, once. Either or both.
#[derive(Debug, Clone, PartialEq)]
pub struct FeedbackInput {
    /// The verification run that wrote `section`, or for a `mutation` item,
    /// the mutation run.
    pub run_id: Uuid,
    pub section: ReportSection,
    pub kind: String,
    pub item_key: String,
    /// The item as the report showed it: title, detail, and optionally
    /// rating, path and line, clipped.
    pub item: Value,
    pub verdict: Option<Option<String>>,
    pub rating: Option<String>,
    pub reason: Option<String>,
    pub action: Option<String>,
}

fn one_of(value: Option<&Value>, allowed: &[&str], field: &str) -> Result<Option<String>, String> {
    match value {
        None => Ok(None),
        Some(Value::String(s)) if allowed.contains(&s.as_str()) => Ok(Some(s.clone())),
        Some(_) => Err(format!("{field} must be one of {}", allowed.join(", "))),
    }
}

fn string_at_most(
    value: Option<&Value>,
    max: usize,
    field: &str,
) -> Result<Option<String>, String> {
    match value {
        None => Ok(None),
        Some(Value::String(s)) if s.chars().count() <= max => Ok(Some(s.clone())),
        Some(_) => Err(format!("{field} must be text of at most {max} characters")),
    }
}

fn required_text(value: Option<&Value>, max: usize, field: &str) -> Result<String, String> {
    string_at_most(value, max, field)?.ok_or_else(|| format!("{field} is required"))
}

/// The item, with only the fields the report has and its text clipped.
fn parse_item(value: Option<&Value>) -> Result<Value, String> {
    let Some(Value::Object(item)) = value else {
        return Err("item is required".into());
    };
    let mut out = Map::new();
    let title = required_text(item.get("title"), MAX_INPUT_CHARS, "item.title")?;
    out.insert("title".into(), clip(&title, 300).into());
    let detail = required_text(item.get("detail"), MAX_INPUT_CHARS, "item.detail")?;
    out.insert("detail".into(), clip(&detail, 1000).into());
    if let Some(rating) = string_at_most(item.get("rating"), 40, "item.rating")? {
        out.insert("rating".into(), rating.into());
    }
    if let Some(path) = string_at_most(item.get("path"), 1000, "item.path")? {
        out.insert("path".into(), path.into());
    }
    match item.get("line") {
        None => {}
        Some(line) => match line.as_u64().filter(|n| *n > 0) {
            Some(n) => {
                out.insert("line".into(), n.into());
            }
            None => return Err("item.line must be a positive integer".into()),
        },
    }
    Ok(Value::Object(out))
}

impl FeedbackInput {
    /// Checks a request body against the feedback input's limits.
    pub fn parse(body: &Value) -> Result<Self, String> {
        let Value::Object(body) = body else {
            return Err("expected an object".into());
        };
        let run_id = body
            .get("runId")
            .and_then(Value::as_str)
            .and_then(parse_uuid)
            .ok_or("runId must be a uuid")?;
        let section = body
            .get("section")
            .cloned()
            .and_then(|v| serde_json::from_value::<ReportSection>(v).ok())
            .ok_or("section must be a report section")?;
        let kind = one_of(body.get("kind"), &FEEDBACK_KINDS, "kind")?.ok_or("kind is required")?;
        let item_key = required_text(body.get("itemKey"), MAX_ITEM_KEY_CHARS, "itemKey")?;
        if item_key.is_empty() {
            return Err("itemKey must not be empty".into());
        }
        let item = parse_item(body.get("item"))?;
        let verdict = match body.get("verdict") {
            None => None,
            Some(Value::Null) => Some(None),
            v => Some(one_of(v, &FEEDBACK_VERDICTS, "verdict")?),
        };
        let rating = one_of(body.get("rating"), &FEEDBACK_RATINGS, "rating")?;
        let reason = match body.get("reason") {
            None => None,
            Some(Value::String(s)) if s.trim().chars().count() <= MAX_REASON_CHARS => {
                Some(s.trim().to_string())
            }
            Some(_) => {
                return Err(format!(
                    "reason must be text of at most {MAX_REASON_CHARS} characters"
                ));
            }
        };
        let action = one_of(body.get("action"), &FEEDBACK_ACTIONS, "action")?;
        if verdict.is_none() && action.is_none() {
            return Err("give a verdict or an action".into());
        }
        if verdict == Some(Some("rerated".into())) && rating.is_none() {
            return Err("a rerated item needs its new rating".into());
        }
        Ok(Self {
            run_id,
            section,
            kind,
            item_key,
            item,
            verdict,
            rating,
            reason,
            action,
        })
    }
}

/// One thing the reviewer did with an item, and when they first did it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackAction {
    pub action: String,
    pub at: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct FeedbackRow {
    id: Uuid,
    ref_key: String,
    run_id: Uuid,
    section: String,
    kind: String,
    item_key: String,
    item: Value,
    verdict: Option<String>,
    rating: Option<String>,
    reason: Option<String>,
    actions: sqlx::types::Json<Vec<FeedbackAction>>,
    updated_at: Timestamp,
    verdict_at: Option<Timestamp>,
}

/// A feedback row as it is read back. `item` is the report's text, which a
/// model wrote from the PR's code and the client sent back: fence it before
/// it goes into a prompt. Only `reason` is the reviewer's own words.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportFeedback {
    pub id: Uuid,
    pub ref_key: String,
    pub run_id: Uuid,
    pub section: String,
    pub kind: String,
    pub item_key: String,
    pub item: Value,
    pub verdict: Option<String>,
    pub rating: Option<String>,
    pub reason: Option<String>,
    pub actions: Vec<String>,
    pub updated_at: Timestamp,
}

impl From<FeedbackRow> for ReportFeedback {
    fn from(row: FeedbackRow) -> Self {
        Self {
            id: row.id,
            ref_key: row.ref_key,
            run_id: row.run_id,
            section: row.section,
            kind: row.kind,
            item_key: row.item_key,
            item: row.item,
            verdict: row.verdict,
            rating: row.rating,
            reason: row.reason,
            actions: row.actions.0.into_iter().map(|a| a.action).collect(),
            updated_at: row.updated_at,
        }
    }
}

const FEEDBACK_COLUMNS: &str = "id, ref_key, run_id, section, kind, item_key, item, verdict, \
     rating, reason, actions, updated_at, verdict_at";

/// Checks the run is one of this PR's verification runs and wrote `section`,
/// so feedback can't be filed against a check that never ran, and returns the
/// head it ran on. A 400 otherwise.
async fn verified_run_head(
    db: &PgPool,
    ref_key: &str,
    run_id: Uuid,
    section: ReportSection,
) -> ReviewResult<Option<String>> {
    let meta: Option<Value> = sqlx::query_scalar(
        "SELECT meta FROM agent_runs WHERE id = $1 AND kind = $2 AND meta->>'refKey' = $3",
    )
    .bind(run_id)
    .bind(VERIFICATION_RUN_KIND)
    .bind(ref_key)
    .fetch_optional(db)
    .await?;
    let Some(meta) = meta else {
        return Err(ReviewWorkspaceError::bad_request(
            "not a verification run of this pull request",
        ));
    };
    if !run_sections(&meta).contains(&section) {
        return Err(ReviewWorkspaceError::bad_request(format!(
            "that run didn't write the {} section",
            section.as_str()
        )));
    }
    Ok(meta
        .get("headSha")
        .and_then(Value::as_str)
        .map(str::to_string))
}

/// The head a mutation run of this PR tested. A 400 when it isn't one, or has no result.
async fn mutation_run_head(db: &PgPool, ref_key: &str, run_id: Uuid) -> ReviewResult<String> {
    sqlx::query_scalar(
        "SELECT head_sha FROM mutation_runs \
         WHERE id = $1 AND ref_key = $2 AND status = 'succeeded' AND summary IS NOT NULL",
    )
    .bind(run_id)
    .bind(ref_key)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| {
        ReviewWorkspaceError::bad_request("not a finished mutation run of this pull request")
    })
}

/// Records feedback on one item, creating its row or updating the one already there.
pub async fn save_feedback(
    db: &PgPool,
    workspace_id: Uuid,
    pr_id: Uuid,
    input: &FeedbackInput,
    now: Timestamp,
) -> ReviewResult<ReportFeedback> {
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    let head_sha = if input.kind == MUTATION_KIND {
        Some(mutation_run_head(db, &pr.ref_key, input.run_id).await?)
    } else {
        verified_run_head(db, &pr.ref_key, input.run_id, input.section).await?
    };
    let mut tx = db.begin().await?;
    // Inserted first so there is always a row to lock: two first saves at
    // once (a post and a verdict, say) would otherwise both insert, and one fail.
    sqlx::query(
        "INSERT INTO verification_feedback \
         (ref_key, run_id, head_sha, section, kind, item_key, item, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8) ON CONFLICT DO NOTHING",
    )
    .bind(&pr.ref_key)
    .bind(input.run_id)
    .bind(&head_sha)
    .bind(input.section.as_str())
    .bind(&input.kind)
    .bind(&input.item_key)
    .bind(&input.item)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    // Locked so a verdict and an action saved at once don't drop each other's change.
    let existing: FeedbackRow = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {FEEDBACK_COLUMNS} FROM verification_feedback \
         WHERE ref_key = $1 AND run_id = $2 AND section = $3 AND item_key = $4 FOR UPDATE"
    )))
    .bind(&pr.ref_key)
    .bind(input.run_id)
    .bind(input.section.as_str())
    .bind(&input.item_key)
    .fetch_one(&mut *tx)
    .await?;

    // The rating and reason belong to the verdict, so clearing it clears them.
    let (verdict, rating, reason, verdict_at) = match &input.verdict {
        None => (
            existing.verdict.clone(),
            existing.rating.clone(),
            existing.reason.clone(),
            existing.verdict_at,
        ),
        Some(verdict) => (
            verdict.clone(),
            input
                .rating
                .clone()
                .filter(|_| verdict.as_deref() == Some("rerated")),
            input
                .reason
                .clone()
                .filter(|r| verdict.is_some() && !r.is_empty()),
            verdict.is_some().then_some(now),
        ),
    };
    let mut actions = existing.actions.0.clone();
    // Done again after rejecting the item, it says something new: they changed their mind.
    if let Some(rejected_at) = verdict_at.filter(|_| verdict.as_deref() == Some("rejected")) {
        let since = rejected_at.to_js_string();
        actions.retain(|a| Some(&a.action) != input.action.as_ref() || a.at >= since);
    }
    if let Some(action) = &input.action
        && !actions.iter().any(|a| &a.action == action)
    {
        actions.push(FeedbackAction {
            action: action.clone(),
            at: now.to_js_string(),
        });
    }
    let row: FeedbackRow = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE verification_feedback SET verdict = $2, rating = $3, reason = $4, \
         actions = $5, item = $6, updated_at = $7, verdict_at = $8 \
         WHERE id = $1 RETURNING {FEEDBACK_COLUMNS}"
    )))
    .bind(existing.id)
    .bind(verdict)
    .bind(rating)
    .bind(reason)
    .bind(sqlx::types::Json(&actions))
    .bind(&input.item)
    .bind(now)
    .bind(verdict_at)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row.into())
}

/// Every item's feedback on a PR's reports, newest first.
pub async fn feedback_for_pr(
    db: &PgPool,
    workspace_id: Uuid,
    pr_id: Uuid,
) -> ReviewResult<Vec<ReportFeedback>> {
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    let rows: Vec<FeedbackRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {FEEDBACK_COLUMNS} FROM verification_feedback WHERE ref_key = $1 \
         ORDER BY updated_at DESC"
    )))
    .bind(&pr.ref_key)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(ReportFeedback::from).collect())
}

/// Whether the reviewer agreed with an item, from the verdict they gave it or what
/// they did with it, whichever came last. `None` when neither says. A rejection stands when
/// `verdict_at` is missing, as on older rows.
pub fn agreed_by_feedback(
    verdict: Option<&str>,
    verdict_at: Option<Timestamp>,
    rating: Option<&str>,
    actions: &[FeedbackAction],
) -> Option<bool> {
    let mut agreeing = actions.iter().filter(|a| agrees(a));
    match verdict {
        Some("rejected") => Some(verdict_at.is_some_and(|at| {
            let since = at.to_js_string();
            agreeing.any(|a| a.at >= since)
        })),
        Some("rerated") => Some(rating != Some("none")),
        Some(_) => Some(true),
        None => agreeing.next().is_some().then_some(true),
    }
}

/// Whether doing this with an item says it is right.
fn agrees(action: &FeedbackAction) -> bool {
    action.action == "posted-pr" || action.action == "added-workspace"
}

/// What the reviewer said of the findings, gaps and concerns on any of a PR's reports.
#[derive(Debug, Default)]
pub struct ItemAnswers {
    /// What they agreed with, by their feedback or by accepting the comment drafted from it.
    pub agreed: Vec<Agreed>,
    pub rejected: Vec<Rejected>,
}

/// A draft's row keeps neither the run it came from nor when it was accepted.
#[derive(Debug, Clone)]
pub struct Agreed {
    pub item: Value,
    pub run_id: Option<String>,
    pub at: Option<Timestamp>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rejected {
    pub id: Uuid,
    pub run_id: String,
    pub section: String,
    pub kind: String,
    pub item_key: String,
    pub item: Value,
    pub reason: Option<String>,
    pub at: Timestamp,
    /// The reviewer also did something with it, and an older row doesn't say which came last.
    #[serde(skip)]
    pub undated: bool,
    /// The runs whose findings were on the page then, this one's included.
    #[serde(skip)]
    pub page: HashSet<String>,
    /// How each finding of this title that the reviewer rejected on that page was rated. Empty
    /// when they may have left one, since a later finding may be that one.
    #[serde(skip)]
    pub covers: Vec<Option<Severity>>,
    /// The other checks' copies of it on that page, which its card named, with their runs.
    #[serde(skip)]
    pub copies: Vec<(String, Value)>,
}

pub async fn item_answers(db: &PgPool, ref_key: &str) -> sqlx::Result<ItemAnswers> {
    let rows: Vec<FeedbackRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {FEEDBACK_COLUMNS} FROM verification_feedback \
         WHERE ref_key = $1 AND kind IN ('finding', 'gap', 'concern')"
    )))
    .bind(ref_key)
    .fetch_all(db)
    .await?;
    let drafts = agreed_drafts(db, ref_key).await?;
    let mut answers = ItemAnswers {
        agreed: drafts
            .into_iter()
            .map(|item| Agreed {
                item,
                run_id: None,
                at: None,
            })
            .collect(),
        rejected: Vec::new(),
    };
    for row in rows {
        // An older row only has when it last changed.
        let at = row.verdict_at.unwrap_or(row.updated_at);
        let verdict = row.verdict.as_deref();
        let agreed = agreed_by_feedback(
            verdict,
            row.verdict_at,
            row.rating.as_deref(),
            &row.actions.0,
        );
        if agreed == Some(true) {
            let acted = row.actions.0.iter().filter(|a| agrees(a));
            let acted = acted.filter_map(|a| Timestamp::parse(&a.at)).max();
            let said = verdict.filter(|v| *v != "rejected").map(|_| at);
            answers.agreed.push(Agreed {
                item: row.item,
                run_id: Some(row.run_id.to_string()),
                at: acted.max(said),
            });
        } else if verdict == Some("rejected") {
            answers.rejected.push(Rejected {
                id: row.id,
                run_id: row.run_id.to_string(),
                section: row.section,
                kind: row.kind,
                item_key: row.item_key,
                item: row.item,
                reason: row.reason,
                at,
                undated: row.verdict_at.is_none() && !row.actions.0.is_empty(),
                page: HashSet::new(),
                covers: Vec::new(),
                copies: Vec::new(),
            });
        }
    }
    Ok(answers)
}

/// Records, once per run, when the reviewer first had these runs' results on
/// screen, so an item nobody touched can be told from one nobody saw. Kept per
/// run because a check can finish after the commit's report was first opened.
/// A run that isn't this PR's is left alone.
pub async fn mark_viewed(
    db: &PgPool,
    workspace_id: Uuid,
    pr_id: Uuid,
    run_ids: &[Uuid],
    now: Timestamp,
) -> ReviewResult<()> {
    let pr = get_review_pr(db, workspace_id, pr_id).await?;
    sqlx::query(
        "UPDATE agent_runs SET meta = meta || jsonb_build_object('viewedAt', $1::text) \
         WHERE id = ANY($2) AND kind = $3 AND meta->>'refKey' = $4 AND NOT meta ? 'viewedAt'",
    )
    .bind(now.to_js_string())
    .bind(run_ids)
    .bind(VERIFICATION_RUN_KIND)
    .bind(&pr.ref_key)
    .execute(db)
    .await?;
    Ok(())
}

/// What a reflection reads: feedback since a date, and whether the list was cut.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FeedbackSince {
    pub feedback: Vec<ReportFeedback>,
    pub truncated: bool,
}

/// The feedback given since `since`, newest first, on every PR. A row whose
/// verdict was cleared and that records no action says nothing, so it is
/// left out.
pub async fn feedback_since(
    db: &PgPool,
    since: Timestamp,
    limit: i64,
) -> sqlx::Result<FeedbackSince> {
    let mut rows: Vec<FeedbackRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {FEEDBACK_COLUMNS} FROM verification_feedback WHERE updated_at >= $1 \
         AND (verdict IS NOT NULL OR jsonb_array_length(actions) > 0) \
         ORDER BY updated_at DESC LIMIT $2"
    )))
    .bind(since)
    .bind(limit + 1)
    .fetch_all(db)
    .await?;
    let truncated = rows.len() as i64 > limit;
    rows.truncate(limit.max(0) as usize);
    Ok(FeedbackSince {
        feedback: rows.into_iter().map(ReportFeedback::from).collect(),
        truncated,
    })
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

/// The feedback routes, merged into `review_workspaces::routes::router`.
pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/{id}/prs/{pr_id}/verification/feedback",
            get(list_route).put(save_route),
        )
        .route("/{id}/prs/{pr_id}/verification/viewed", post(viewed_route))
}

/// The reviewer's feedback on the PR's report items, newest first.
async fn list_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let feedback = feedback_for_pr(state.db.pool()?, id, pr_id)
        .await
        .map_err(fail)?;
    Ok(Json(json!({ "feedback": feedback })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ViewedInput {
    run_ids: Vec<Uuid>,
}

/// Records that the reviewer has seen these runs' results.
async fn viewed_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let input: ViewedInput = json_body(&body)?;
    mark_viewed(
        state.db.pool()?,
        id,
        pr_id,
        &input.run_ids,
        Timestamp::now(),
    )
    .await
    .map_err(fail)?;
    Ok(Json(json!({ "ok": true })))
}

/// Records the reviewer's verdict on one report item, or what they did with it.
async fn save_route(
    AxumState(state): AxumState<AppState>,
    Path((id, pr_id)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let (id, pr_id) = pr_ids(&id, &pr_id)?;
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let input = FeedbackInput::parse(&body).map_err(ApiError::bad_request)?;
    let saved = save_feedback(state.db.pool()?, id, pr_id, &input, Timestamp::now())
        .await
        .map_err(fail)?;
    Ok(Json(json!(saved)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_says_agreed_rejected_or_nothing() {
        let agreed = |verdict, rating| agreed_by_feedback(verdict, None, rating, &[]);
        assert_eq!(agreed(Some("accepted"), None), Some(true));
        assert_eq!(agreed(Some("rejected"), None), Some(false));
        assert_eq!(agreed(Some("rerated"), Some("low")), Some(true));
        assert_eq!(agreed(Some("rerated"), Some("none")), Some(false));
        let did = |action: &str| {
            let action = FeedbackAction {
                action: action.into(),
                at: "2026-03-01T09:00:00Z".into(),
            };
            agreed_by_feedback(None, None, None, &[action])
        };
        assert_eq!(did("posted-pr"), Some(true));
        assert_eq!(did("asked"), None);
    }

    #[test]
    fn posting_an_item_after_rejecting_it_agrees_with_it() {
        let rejected_at = Timestamp::parse("2026-03-01T09:00:00Z");
        let after = |rejected_at, action: &str, at: &str| {
            let action = FeedbackAction {
                action: action.into(),
                at: at.into(),
            };
            agreed_by_feedback(Some("rejected"), rejected_at, None, &[action])
        };
        let did = |action, at| after(rejected_at, action, at);
        assert_eq!(did("posted-pr", "2026-03-01T09:05:00.000Z"), Some(true));
        assert_eq!(
            did("added-workspace", "2026-03-01T09:05:00.000Z"),
            Some(true)
        );
        assert_eq!(did("asked", "2026-03-01T09:05:00.000Z"), Some(false));
        assert_eq!(did("posted-pr", "2026-03-01T08:55:00.000Z"), Some(false));
        // An older row doesn't say when it was rejected.
        assert_eq!(
            after(None, "posted-pr", "2026-03-01T09:05:00.000Z"),
            Some(false)
        );
    }
}
