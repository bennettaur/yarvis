//! A line's feeder: keeps the line's queue topped up from one repo's open
//! issues, oldest first, with no model involved.
//!
//! A fed issue becomes a builder's task, so it has to pass static trust
//! rules first ([`distrust`]): opened by one of the feeder's authors, its
//! text changed by no one else, and not opened or edited through Yarvis's
//! issue tools by something the user wasn't watching (`created_issues.rs`). Anything the
//! feeder can't check counts against the issue. What it passes over, and why,
//! is kept for the Factory page.
//!
//! An issue that has had any run on the line is never fed to it again; the
//! user re-queues it by hand. On a line that confirms fed tickets, each one
//! waits for the user's Start before the engine admits it.

use std::time::Duration;

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::github::GithubClient;
use yarvis_forge::types::issues::FeedCandidate;

use super::created_issues::{untrusted_edit, untrusted_origin};
use super::engine::tick_soon;
use super::lines::current_lines;
use super::queue::{IssueCopy, QueueError, abandon_run, enqueue_copy};
use super::requests::{
    AnswerError, AnswerVia, Answered, BodySource, DROP_FED_OPTION, FactoryRequest, RequestKind,
    RequestOption, RequestPurpose, START_FED_OPTION, choose_one_of, record_answer, ring_for,
};
use super::steps::lock_run;
use super::store::{clear_request_bells, record_event};
use crate::AppState;
use crate::factory_lines::{FactoryLine, Feeder};
use crate::features::github::github_client;
use crate::features::workspaces::service::{Repo, get_repo};

/// How often the feeder looks for issues.
pub const FEED_EVERY: Duration = Duration::from_secs(10 * 60);

/// Pages of 50 issues read per line per feed. A repo whose oldest 200 open
/// issues all fail the rules needs its labels filter, not a deeper read.
const MAX_PAGES: usize = 4;

/// The most passed-over issues kept per line, oldest first like the feed.
const MAX_SKIPS_KEPT: usize = 50;

/// The request a fed ticket waits on. The app's words only: the issue's own
/// title is on the run beside it.
const CONFIRM_TITLE: &str = "Start this fed ticket?";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct FeedSummary {
    pub fed: usize,
    pub skipped: usize,
}

impl FeedSummary {
    pub fn is_empty(&self) -> bool {
        self.fed == 0 && self.skipped == 0
    }
}

/// One issue the feeder passed over.
struct Skip {
    number: i32,
    title: String,
    reason: String,
}

/// Feeds every line that has a feeder. A line that fails is logged and the
/// rest still feed.
pub async fn feed(state: &AppState) -> Result<FeedSummary, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let mut summary = FeedSummary::default();
    for line in current_lines(state) {
        let Some(feeder) = &line.feeder else {
            continue;
        };
        match feed_line(state, db, &line, feeder).await {
            Ok(fed) => {
                summary.fed += fed.fed;
                summary.skipped += fed.skipped;
            }
            Err(e) => tracing::warn!("[factory] the {} line's feeder failed: {e}", line.id),
        }
    }
    if summary.fed > 0 {
        tick_soon(state);
    }
    Ok(summary)
}

async fn feed_line(
    state: &AppState,
    db: &PgPool,
    line: &FactoryLine,
    feeder: &Feeder,
) -> Result<FeedSummary, String> {
    // First, so a request that failed to file last time is filed now.
    ask_waiting_runs(db, line)
        .await
        .map_err(|e| e.to_string())?;
    let queued: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM factory_runs WHERE line_id = $1 AND status = 'queued'",
    )
    .bind(&line.id)
    .fetch_one(db)
    .await
    .map_err(|e| e.to_string())?;
    let mut need = i64::from(feeder.keep_queued) - queued;
    if need <= 0 {
        return Ok(FeedSummary::default());
    }
    let repo = get_repo(db, feeder.repo)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the feeder's repo isn't registered")?;
    let Some(github) = github_client(state).await? else {
        return Err("GitHub token not configured".into());
    };

    let mut summary = FeedSummary::default();
    let mut skips = Vec::new();
    let mut cursor: Option<String> = None;
    'pages: for _ in 0..MAX_PAGES {
        let page = github
            .feed_candidates(&repo.owner, &repo.repo, &feeder.labels, cursor.as_deref())
            .await
            .map_err(|e| format!("couldn't list {}/{}'s issues: {e}", repo.owner, repo.repo))?;
        for candidate in &page.candidates {
            if need == 0 {
                break 'pages;
            }
            let Ok(number) = i32::try_from(candidate.number) else {
                continue;
            };
            if ever_ran(db, &line.id, repo.id, number)
                .await
                .map_err(|e| e.to_string())?
            {
                continue;
            }
            let skip = |reason: String| Skip {
                number,
                title: candidate.title.clone(),
                reason,
            };
            if let Some(reason) = distrust(db, feeder, &repo, candidate)
                .await
                .map_err(|e| e.to_string())?
            {
                skips.push(skip(reason));
                continue;
            }
            match feed_issue(state, &github, line, &repo, candidate, number).await {
                Ok(()) => {
                    summary.fed += 1;
                    need -= 1;
                }
                // A live run on another line; this line gets it once that ends.
                Err(QueueError::AlreadyQueued(_)) => {}
                Err(QueueError::Refused(e) | QueueError::Internal(e)) => {
                    skips.push(skip(format!("couldn't queue it: {e}")));
                }
            }
        }
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    summary.skipped = skips.len();
    replace_skips(db, &line.id, repo.id, &skips)
        .await
        .map_err(|e| e.to_string())?;
    ask_waiting_runs(db, line)
        .await
        .map_err(|e| e.to_string())?;
    Ok(summary)
}

async fn feed_issue(
    state: &AppState,
    github: &GithubClient,
    line: &FactoryLine,
    repo: &Repo,
    candidate: &FeedCandidate,
    number: i32,
) -> Result<(), QueueError> {
    // The text checked is the text copied, so an edit after the check can't
    // slip into the run.
    let copy = IssueCopy {
        number,
        title: &candidate.title,
        body: &candidate.body,
        url: &candidate.url,
    };
    let priority = line.priority.run_priority();
    enqueue_copy(state, github, line, repo, &copy, priority, true)
        .await
        .map(|_| ())
}

/// Whether the issue has had any run on the line, finished or not.
async fn ever_ran(db: &PgPool, line_id: &str, repo_id: Uuid, number: i32) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM factory_runs
                        WHERE line_id = $1 AND repo_id = $2
                          AND source_kind = 'github_issue' AND source_number = $3)",
    )
    .bind(line_id)
    .bind(repo_id)
    .bind(number)
    .fetch_one(db)
    .await
}

/// Why the feeder won't trust an issue, or `None` when it passes every rule.
async fn distrust(
    db: &PgPool,
    feeder: &Feeder,
    repo: &Repo,
    issue: &FeedCandidate,
) -> sqlx::Result<Option<String>> {
    if let Some(reason) = distrust_history(feeder, issue) {
        return Ok(Some(reason.into()));
    }
    if let Some(o) = untrusted_origin(db, &repo.owner, &repo.repo, issue.number).await? {
        return Ok(Some(format!("opened by {} through Yarvis", o.described())));
    }
    let edit = untrusted_edit(db, &repo.owner, &repo.repo, issue.number).await?;
    Ok(edit.map(|o| format!("edited by {} through Yarvis", o.described())))
}

/// The rules GitHub's record of the issue decides. An account GitHub no
/// longer names counts as someone else.
fn distrust_history(feeder: &Feeder, issue: &FeedCandidate) -> Option<&'static str> {
    let trusted = |id: &Option<u64>| id.is_some_and(|id| feeder.author_ids.contains(&id));
    if !trusted(&issue.author_id) {
        return Some("opened by someone not on the feeder's author list");
    }
    if !issue.edits_complete {
        return Some("edited more times than the feeder can check");
    }
    if !issue.editor_ids.iter().all(trusted) {
        return Some("edited by someone not on the feeder's author list");
    }
    if !issue.renames_complete {
        return Some("renamed more times than the feeder can check");
    }
    if !issue.renamer_ids.iter().all(trusted) {
        return Some("renamed by someone not on the feeder's author list");
    }
    None
}

/// Replaces the line's passed-over issues with this feed's.
async fn replace_skips(
    db: &PgPool,
    line_id: &str,
    repo_id: Uuid,
    skips: &[Skip],
) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("DELETE FROM factory_feed_skips WHERE line_id = $1")
        .bind(line_id)
        .execute(&mut *tx)
        .await?;
    for skip in skips.iter().take(MAX_SKIPS_KEPT) {
        sqlx::query(
            "INSERT INTO factory_feed_skips (line_id, repo_id, number, title, reason)
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(line_id)
        .bind(repo_id)
        .bind(skip.number)
        .bind(&skip.title)
        .bind(&skip.reason)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// Files the Start request on each of the line's fed runs that is waiting
/// for one, and rings the bell for it.
async fn ask_waiting_runs(db: &PgPool, line: &FactoryLine) -> sqlx::Result<()> {
    let waiting: Vec<Uuid> = sqlx::query_scalar(
        "SELECT f.id FROM factory_runs f
         WHERE f.line_id = $1 AND f.status = 'queued' AND f.awaiting_confirm
           AND NOT EXISTS (SELECT 1 FROM factory_requests q
                           WHERE q.run_id = f.id AND q.status = 'open')",
    )
    .bind(&line.id)
    .fetch_all(db)
    .await?;
    let body = format!(
        "The {} line's feeder queued this issue. It passed the feeder's trust rules, \
         but GitHub can't show who really wrote an issue filed under your login. \
         Start builds it when the line has room. Cancel the run drops it, and the \
         feeder won't queue it again.",
        line.name
    );
    let options = [
        RequestOption {
            label: START_FED_OPTION.into(),
            recommended: false,
        },
        RequestOption {
            label: DROP_FED_OPTION.into(),
            recommended: false,
        },
    ];
    for run_id in waiting {
        let mut tx = db.begin().await?;
        lock_run(&mut tx, run_id).await?;
        let filed: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO factory_requests (run_id, kind, title, body, body_source, options, purpose)
             SELECT $1, $2, $3, $4, $5, $6, $7
             WHERE EXISTS (SELECT 1 FROM factory_runs
                           WHERE id = $1 AND status = 'queued' AND awaiting_confirm)
               AND NOT EXISTS (SELECT 1 FROM factory_requests
                               WHERE run_id = $1 AND status = 'open')
             RETURNING id",
        )
        .bind(run_id)
        .bind(RequestKind::Gate)
        .bind(CONFIRM_TITLE)
        .bind(&body)
        .bind(BodySource::App.as_str())
        .bind(sqlx::types::Json(&options))
        .bind(RequestPurpose::FedConfirm.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        if let Some(id) = filed {
            ring_for(db, id).await;
        }
    }
    Ok(())
}

/// The user's answer to a fed ticket: Start lets the engine admit it, Cancel
/// the run ends it.
pub(super) async fn answer_fed(
    state: &AppState,
    request: &FactoryRequest,
    choice: Option<&str>,
    text: Option<&str>,
    via: AnswerVia,
) -> Result<Answered, AnswerError> {
    let start = match choice {
        Some(START_FED_OPTION) => true,
        Some(DROP_FED_OPTION) => false,
        _ => return Err(choose_one_of(request)),
    };
    let db = state
        .db
        .pool()
        .map_err(|e| AnswerError::Invalid(e.to_string()))?;
    let mut tx = db.begin().await?;
    lock_run(&mut tx, request.run_id).await?;
    if !record_answer(&mut tx, request.id, text, choice, via).await? {
        return Err(AnswerError::Closed);
    }
    if start {
        sqlx::query(
            "UPDATE factory_runs SET awaiting_confirm = false, updated_at = now()
             WHERE id = $1 AND status = 'queued'",
        )
        .bind(request.run_id)
        .execute(&mut *tx)
        .await?;
        record_event(&mut *tx, request.run_id, "fed_started", None).await?;
    }
    tx.commit().await?;
    clear_request_bells(db, &[request.id]).await;
    if start {
        tick_soon(state);
        return Ok(Answered::Started);
    }
    abandon_run(state, request.run_id).await?;
    Ok(Answered::Ended)
}

/// An issue the feeder last passed over, as the Factory page lists it.
#[derive(Debug, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct FeedSkip {
    pub line_id: String,
    pub repo_id: Uuid,
    pub number: i32,
    pub title: String,
    pub reason: String,
    pub seen_at: Timestamp,
}

/// Every line's passed-over issues, by line and then oldest issue first.
pub async fn feed_skips(db: &PgPool) -> sqlx::Result<Vec<FeedSkip>> {
    sqlx::query_as(
        "SELECT line_id, repo_id, number, title, reason, seen_at
         FROM factory_feed_skips ORDER BY line_id, number",
    )
    .fetch_all(db)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::factory_lines::FeederKind;

    fn feeder() -> Feeder {
        Feeder {
            kind: FeederKind::GithubIssues,
            repo: Uuid::nil(),
            author_ids: vec![7, 8],
            keep_queued: 2,
            labels: Vec::new(),
        }
    }

    fn issue() -> FeedCandidate {
        FeedCandidate {
            number: 1,
            title: "Fix it".into(),
            body: "Body".into(),
            url: String::new(),
            labels: Vec::new(),
            author_id: Some(7),
            editor_ids: vec![Some(7), Some(8)],
            edits_complete: true,
            renamer_ids: vec![Some(8)],
            renames_complete: true,
        }
    }

    #[test]
    fn an_issue_only_the_authors_touched_passes() {
        assert_eq!(distrust_history(&feeder(), &issue()), None);
    }

    #[test]
    fn anything_the_feeder_cannot_vouch_for_is_refused() {
        type Edit = fn(&mut FeedCandidate);
        let cases: [(&str, Edit); 7] = [
            ("opened by someone", |i| i.author_id = Some(9)),
            ("opened by someone", |i| i.author_id = None),
            ("edited by someone", |i| i.editor_ids.push(Some(9))),
            ("edited by someone", |i| i.editor_ids.push(None)),
            ("edited more times", |i| i.edits_complete = false),
            ("renamed by someone", |i| i.renamer_ids.push(Some(9))),
            ("renamed more times", |i| i.renames_complete = false),
        ];
        for (reason, edit) in cases {
            let mut bad = issue();
            edit(&mut bad);
            let refused = distrust_history(&feeder(), &bad).unwrap();
            assert!(refused.starts_with(reason), "{refused}");
        }
    }
}
