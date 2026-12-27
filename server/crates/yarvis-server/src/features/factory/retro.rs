//! What the factory's work needed correcting on lately, for the weekly retro
//! routine. Every correction is already stored with the run it was about, so
//! this only reads.

use serde::Serialize;
use sqlx::PgPool;
use yarvis_db::Timestamp;

/// The newest corrections one retro reads. Each can hold a page of findings,
/// and all of them go into one model turn.
const MAX_CORRECTIONS: i64 = 100;

/// One thing that needed correcting, in the words of whoever corrected it.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Correction {
    /// `user_answer`, `user_note`, `problem_reported`, `criteria_sent_back`,
    /// `tickets_sent_back`, `final_check_failed`, `pr_sent_back` or
    /// `run_failed`.
    pub kind: String,
    pub repo: String,
    pub line: Option<String>,
    pub run_title: String,
    /// The PR it was about, as `owner/repo#number`.
    pub pr: Option<String>,
    /// What the user was answering: the request's purpose.
    pub about: Option<String>,
    pub detail: String,
    pub created_at: Timestamp,
}

/// How many runs ended each way.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
pub struct Outcome {
    pub outcome: String,
    pub runs: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Retro {
    pub outcomes: Vec<Outcome>,
    pub corrections: Vec<Correction>,
    /// There were more corrections than one retro reads; the oldest are left
    /// out.
    pub truncated: bool,
}

pub async fn gather_retro(db: &PgPool, days: i32) -> sqlx::Result<Retro> {
    let outcomes = sqlx::query_as(
        "SELECT status AS outcome, count(*) AS runs FROM factory_runs
         WHERE finished_at > now() - make_interval(days => $1)
         GROUP BY status ORDER BY runs DESC, status",
    )
    .bind(days)
    .fetch_all(db)
    .await?;
    let mut corrections: Vec<Correction> = sqlx::query_as(
        "SELECT c.kind, r.owner || '/' || r.repo AS repo, f.line_config->>'name' AS line,
                f.source_title AS run_title,
                CASE WHEN t.pr_number IS NOT NULL
                     THEN r.owner || '/' || r.repo || '#' || t.pr_number END AS pr,
                c.about, c.detail, c.created_at
         FROM (
             SELECT run_id, ticket_id, 'user_answer' AS kind, purpose AS about,
                    concat_ws(': ', choice, answer) AS detail, answered_at AS created_at
             FROM factory_requests
             WHERE status = 'answered' AND btrim(COALESCE(answer, '')) <> ''
             UNION ALL
             SELECT run_id, ticket_id,
                    CASE kind WHEN 'failed' THEN 'run_failed' ELSE kind END, NULL,
                    detail, created_at
             FROM factory_events
             WHERE kind IN ('user_note', 'problem_reported', 'failed') AND detail IS NOT NULL
             UNION ALL
             SELECT run_id, NULL,
                    CASE subject WHEN 'breakdown' THEN 'tickets_sent_back'
                                 WHEN 'integration' THEN 'final_check_failed'
                                 ELSE 'criteria_sent_back' END,
                    NULL, problems::text, finished_at
             FROM factory_criteria_reviews WHERE verdict = 'revise' AND problems IS NOT NULL
             UNION ALL
             SELECT run_id, ticket_id, 'pr_sent_back', NULL, findings::text, finished_at
             FROM factory_pr_reviews WHERE verdict = 'fix' AND findings IS NOT NULL
         ) c
         JOIN factory_runs f ON f.id = c.run_id
         LEFT JOIN factory_tickets t ON t.id = c.ticket_id
         JOIN repos r ON r.id = COALESCE(t.repo_id, f.repo_id)
         WHERE c.created_at > now() - make_interval(days => $1)
         ORDER BY c.created_at DESC LIMIT $2",
    )
    .bind(days)
    .bind(MAX_CORRECTIONS + 1)
    .fetch_all(db)
    .await?;
    let truncated = corrections.len() as i64 > MAX_CORRECTIONS;
    corrections.truncate(MAX_CORRECTIONS as usize);
    Ok(Retro {
        outcomes,
        corrections,
        truncated,
    })
}
