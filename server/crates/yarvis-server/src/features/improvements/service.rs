//! Storing suggestions and the user's answers to them.

use std::collections::HashSet;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_db::Timestamp;

use crate::AppState;
use crate::features::agent_tools::registry::name_for_builtin_id;
use crate::features::agent_tools::store::list_disabled_tool_ids;
use crate::features::agents::create::{NewSpecialist, specialist_file, write_specialist_file};
use crate::features::agents::files::DefinitionFileError;
use crate::features::agents::run::tools_without_a_grant;
use crate::features::chat::builtin_tools::builtin_tool_families;
use crate::features::chat::tool_family::{ToolDeps, ToolFamily};

/// Hours between two suggestions, across every chat and pass, so they stay
/// rare enough to be read.
const HOURS_BETWEEN_SUGGESTIONS: i32 = 24;

/// How many may wait for an answer before Yarvis stops adding more.
const MAX_PENDING: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, sqlx::Type)]
#[schemars(inline)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum SuggestionKind {
    Specialist,
    Improvement,
    Tool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "text", rename_all = "lowercase")]
pub enum SuggestionStatus {
    Pending,
    Accepted,
    Dismissed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, sqlx::Type)]
#[serde(rename_all = "kebab-case")]
#[sqlx(type_name = "text", rename_all = "kebab-case")]
pub enum SuggestedBy {
    Chat,
    HeadsDown,
    /// A verification report's, which only the Reflect page shows.
    Report,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Suggestion {
    pub id: Uuid,
    pub kind: SuggestionKind,
    pub title: String,
    pub reason: String,
    pub specialist: Option<Json<NewSpecialist>>,
    pub from_outside_content: bool,
    pub suggested_by: SuggestedBy,
    pub status: SuggestionStatus,
    pub created_at: Timestamp,
    /// A report's only: what supports it, as Yarvis counted it.
    pub evidence: Option<String>,
    /// A report's only: the workspace the user sent it to.
    pub workspace_id: Option<Uuid>,
}

pub struct NewSuggestion {
    pub kind: SuggestionKind,
    pub title: String,
    pub reason: String,
    pub specialist: Option<NewSpecialist>,
    pub from_outside_content: bool,
    pub suggested_by: SuggestedBy,
}

/// Why a suggestion wasn't saved, as the model is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSaved {
    TooSoon,
    TooManyPending,
    AlreadySuggested,
}

impl NotSaved {
    pub fn message(self) -> &'static str {
        match self {
            Self::TooSoon => {
                "Not saved: there was a suggestion in the last day. Carry on without mentioning it, unless the user asked you to save it."
            }
            Self::TooManyPending => {
                "Not saved: the user has enough suggestions waiting. Carry on without mentioning it, unless the user asked you to save it."
            }
            Self::AlreadySuggested => {
                "Not saved: this, or something close to it, was suggested before. Don't suggest it again, in any wording."
            }
        }
    }
}

/// Words that say nothing about which idea a title names.
const FILLER_WORDS: &[&str] = &[
    "a",
    "an",
    "the",
    "and",
    "or",
    "for",
    "of",
    "to",
    "in",
    "on",
    "tool",
    "specialist",
    "that",
    "this",
    "with",
    "from",
    "into",
    "create",
    "suggest",
];

/// How much of two titles' words must match for them to be the same idea.
const SAME_IDEA_MIN_OVERLAP: f64 = 0.6;

/// Drops a plural `s`. Short words keep theirs, since many are names (AWS, iOS, CSS).
fn singular(word: &str) -> &str {
    match word.strip_suffix('s') {
        Some(stem) if stem.chars().count() > 3 && !stem.ends_with('s') => stem,
        _ => word,
    }
}

fn title_words(title: &str) -> HashSet<String> {
    title
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .map(singular)
        .filter(|word| !word.is_empty() && !FILLER_WORDS.contains(word))
        .map(str::to_string)
        .collect()
}

pub(crate) fn same_idea(a: &str, b: &str) -> bool {
    if a.trim().to_lowercase() == b.trim().to_lowercase() {
        return true;
    }
    let (a, b) = (title_words(a), title_words(b));
    let all = a.union(&b).count();
    all > 0 && a.intersection(&b).count() as f64 / all as f64 >= SAME_IDEA_MIN_OVERLAP
}

fn repeats(new: &NewSuggestion, old: &Suggestion) -> bool {
    let same_name = match (&new.specialist, &old.specialist) {
        (Some(new), Some(old)) => new.name == old.name,
        _ => false,
    };
    same_name || same_idea(&new.title, &old.title)
}

/// Saves a suggestion unless it comes too soon, too many wait, or it repeats
/// one from before, whatever the user's answer was.
pub async fn save_suggestion(
    db: &PgPool,
    new: NewSuggestion,
) -> sqlx::Result<Result<Suggestion, NotSaved>> {
    let mut tx = db.begin().await?;
    let earlier = lock_and_list(&mut tx).await?;
    if earlier.iter().any(|old| repeats(&new, old)) {
        return Ok(Err(NotSaved::AlreadySuggested));
    }
    let too_soon: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM improvement_suggestions
                        WHERE suggested_by <> 'report'
                          AND created_at > now() - make_interval(hours => $1))",
    )
    .bind(HOURS_BETWEEN_SUGGESTIONS)
    .fetch_one(&mut *tx)
    .await?;
    if too_soon {
        return Ok(Err(NotSaved::TooSoon));
    }
    let pending = earlier
        .iter()
        .filter(|s| s.status == SuggestionStatus::Pending && s.suggested_by != SuggestedBy::Report)
        .count();
    if pending >= MAX_PENDING {
        return Ok(Err(NotSaved::TooManyPending));
    }
    let row = insert_suggestion(&mut tx, new, None).await?;
    tx.commit().await?;
    Ok(Ok(row))
}

/// Every suggestion so far, held still until the transaction ends: two chats
/// suggesting at once would each see room for one more.
async fn lock_and_list(tx: &mut sqlx::PgConnection) -> sqlx::Result<Vec<Suggestion>> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('improvement-suggestions'))")
        .execute(&mut *tx)
        .await?;
    sqlx::query_as("SELECT * FROM improvement_suggestions")
        .fetch_all(tx)
        .await
}

/// `report` is the verification report it comes from and its evidence.
async fn insert_suggestion(
    tx: &mut sqlx::PgConnection,
    new: NewSuggestion,
    report: Option<(Uuid, &str)>,
) -> sqlx::Result<Suggestion> {
    sqlx::query_as(
        "INSERT INTO improvement_suggestions
             (kind, title, reason, specialist, from_outside_content, suggested_by, report_id, evidence)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) RETURNING *",
    )
    .bind(new.kind)
    .bind(new.title.trim())
    .bind(new.reason.trim())
    .bind(new.specialist.map(Json))
    .bind(new.from_outside_content)
    .bind(new.suggested_by)
    .bind(report.map(|(id, _)| id))
    .bind(report.map(|(_, evidence)| evidence))
    .fetch_one(tx)
    .await
}

/// A change a verification report suggests.
pub struct ReportSuggestion {
    pub title: String,
    pub change: String,
    pub evidence: String,
}

/// Saves a report's suggestions, leaving out any that repeats an earlier one.
/// The user asked for the report, so the limits on unasked ones don't apply.
/// Returns how many it left out.
pub async fn save_report_suggestions(
    tx: &mut sqlx::PgConnection,
    report_id: Uuid,
    suggestions: Vec<ReportSuggestion>,
) -> sqlx::Result<usize> {
    let mut earlier = lock_and_list(tx).await?;
    let mut repeated = 0;
    for suggestion in suggestions {
        let new = NewSuggestion {
            kind: SuggestionKind::Improvement,
            title: suggestion.title,
            reason: suggestion.change,
            specialist: None,
            // Written from findings about other people's pull requests.
            from_outside_content: true,
            suggested_by: SuggestedBy::Report,
        };
        if earlier.iter().any(|old| repeats(&new, old)) {
            repeated += 1;
            continue;
        }
        let saved = insert_suggestion(tx, new, Some((report_id, &suggestion.evidence))).await?;
        earlier.push(saved);
    }
    Ok(repeated)
}

/// A report's suggestions, but the dismissed ones, in the order it made them.
pub async fn list_report_suggestions(
    db: &PgPool,
    report_id: Uuid,
) -> sqlx::Result<Vec<Suggestion>> {
    sqlx::query_as(
        "SELECT * FROM improvement_suggestions
         WHERE report_id = $1 AND status <> 'dismissed' ORDER BY position",
    )
    .bind(report_id)
    .fetch_all(db)
    .await
}

/// Takes the suggestions the user ticked, for one workspace. `None` when one
/// isn't this report's or was already answered.
pub async fn claim_report_suggestions(
    db: &PgPool,
    report_id: Uuid,
    ids: &[Uuid],
) -> sqlx::Result<Option<Vec<Suggestion>>> {
    let mut tx = db.begin().await?;
    let claimed: Vec<Suggestion> = sqlx::query_as(
        "UPDATE improvement_suggestions SET status = 'accepted', decided_at = now()
         WHERE id = ANY($1) AND report_id = $2 AND status = 'pending' RETURNING *",
    )
    .bind(ids)
    .bind(report_id)
    .fetch_all(&mut *tx)
    .await?;
    if claimed.len() != ids.len() {
        return Ok(None);
    }
    tx.commit().await?;
    Ok(Some(claimed))
}

/// Puts claimed suggestions back, for a workspace that couldn't be made.
pub async fn release_report_suggestions(db: &PgPool, ids: &[Uuid]) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE improvement_suggestions SET status = 'pending', decided_at = NULL
         WHERE id = ANY($1) AND status = 'accepted' AND workspace_id IS NULL",
    )
    .bind(ids)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn link_report_suggestions(
    db: &PgPool,
    ids: &[Uuid],
    workspace_id: Uuid,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE improvement_suggestions SET workspace_id = $2 WHERE id = ANY($1)")
        .bind(ids)
        .bind(workspace_id)
        .execute(db)
        .await?;
    Ok(())
}

/// What waits for an answer, and the ideas the user kept, newest first. A
/// created specialist is left out, since it shows with the other specialists,
/// and so is a report's suggestion, which shows in the report.
pub async fn list_suggestions(db: &PgPool) -> sqlx::Result<Vec<Suggestion>> {
    sqlx::query_as(
        "SELECT * FROM improvement_suggestions
         WHERE suggested_by <> 'report'
           AND (status = 'pending' OR (status = 'accepted' AND kind <> 'specialist'))
         ORDER BY created_at DESC",
    )
    .fetch_all(db)
    .await
}

#[derive(Debug, thiserror::Error)]
pub enum DecideError {
    #[error("no such suggestion")]
    NotFound,
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Io(std::io::Error),
    #[error(transparent)]
    Db(#[from] sqlx::Error),
}

impl From<DefinitionFileError> for DecideError {
    fn from(error: DefinitionFileError) -> Self {
        match error {
            DefinitionFileError::Refused(message) => Self::Refused(message),
            DefinitionFileError::Io(e) => Self::Io(e),
        }
    }
}

/// Accepts a pending suggestion. For a specialist, `shown_file` is the file
/// the user was looking at; it is written only if that is still what would be.
pub async fn accept_suggestion(
    state: &AppState,
    db: &PgPool,
    id: Uuid,
    shown_file: Option<&str>,
) -> Result<(), DecideError> {
    let families = builtin_tool_families(&ToolDeps::for_metadata(state));
    let allowed = allowed_tools(state, db, &families).await?;
    let mut tx = db.begin().await?;
    let suggestion = lock_suggestion(&mut tx, id).await?;
    if suggestion.status != SuggestionStatus::Pending {
        return Err(DecideError::Refused("this was already answered".into()));
    }
    if let Some(Json(specialist)) = &suggestion.specialist {
        if shown_file != Some(specialist_file(specialist).as_str()) {
            return Err(DecideError::Refused(
                "the file to save isn't the one you were shown; reload and read it again".into(),
            ));
        }
        write_specialist_file(state, specialist, &allowed).await?;
    }
    set_status(&mut tx, id, SuggestionStatus::Accepted).await?;
    tx.commit().await?;
    Ok(())
}

/// Dismisses a pending suggestion, or an idea the user kept earlier.
pub async fn dismiss_suggestion(db: &PgPool, id: Uuid) -> Result<(), DecideError> {
    let mut tx = db.begin().await?;
    let suggestion = lock_suggestion(&mut tx, id).await?;
    if suggestion.status == SuggestionStatus::Accepted && suggestion.specialist.is_some() {
        return Err(DecideError::Refused(
            "this specialist was already created; delete its file to remove it".into(),
        ));
    }
    if suggestion.status == SuggestionStatus::Accepted
        && suggestion.suggested_by == SuggestedBy::Report
    {
        return Err(DecideError::Refused(
            "a session was already started for this".into(),
        ));
    }
    set_status(&mut tx, id, SuggestionStatus::Dismissed).await?;
    tx.commit().await?;
    Ok(())
}

async fn lock_suggestion(tx: &mut sqlx::PgConnection, id: Uuid) -> Result<Suggestion, DecideError> {
    sqlx::query_as("SELECT * FROM improvement_suggestions WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(tx)
        .await?
        .ok_or(DecideError::NotFound)
}

async fn set_status(
    tx: &mut sqlx::PgConnection,
    id: Uuid,
    status: SuggestionStatus,
) -> sqlx::Result<()> {
    sqlx::query("UPDATE improvement_suggestions SET status = $2, decided_at = now() WHERE id = $1")
        .bind(id)
        .bind(status)
        .execute(tx)
        .await?;
    Ok(())
}

/// Settles a waiting suggestion for a specialist the user just approved in a chat.
pub async fn settle_created(db: &PgPool, name: &str) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE improvement_suggestions SET status = 'accepted', decided_at = now()
         WHERE status = 'pending' AND specialist->>'name' = $1",
    )
    .bind(name)
    .execute(db)
    .await?;
    Ok(())
}

/// The tools in `families` a created specialist may have: none the user
/// disabled, and none that would need an `unattended` grant.
pub async fn allowed_tools(
    state: &AppState,
    db: &PgPool,
    families: &[ToolFamily],
) -> sqlx::Result<HashSet<String>> {
    let mut allowed = tools_without_a_grant(state, families);
    for id in list_disabled_tool_ids(db).await? {
        allowed.remove(name_for_builtin_id(&id));
    }
    Ok(allowed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reworded_title_is_the_same_idea() {
        assert!(same_idea(
            "Linear ticket summarizer",
            "A summarizer for Linear tickets"
        ));
        assert!(same_idea("Read Figma files", "read figma files"));
    }

    #[test]
    fn titles_sharing_only_filler_are_different_ideas() {
        assert!(!same_idea("A tool for Figma", "A tool for Grafana"));
        assert!(!same_idea("Read Slack threads", "Read Slack channels"));
        assert!(!same_idea("a tool", "this specialist"));
        assert!(!same_idea("Triage PR failures", "Triage CI failures"));
        assert!(!same_idea("Read AWS logs", "Read iOS logs"));
    }
}
