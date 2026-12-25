//! How long work stays in each stage, by line, and which live work has been in
//! its stage longer than any before it. It is worked out from the steps,
//! requests and tickets already stored, so nothing has to record it as it
//! happens.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;

/// How far back the times go: far enough for a slow line to have some, and
/// recent enough to follow a change to the line.
const WINDOW_DAYS: i32 = 30;

/// Finished stays a stage needs before its longest one says what is usual.
const MIN_STAYS: i64 = 5;

/// How long one line's work took in one stage. `stage` is a step's kind,
/// `gate_a` to `gate_c`, `shipping` (from the last PR review to the merge) or
/// `your_answer`, which overlaps the rest: it is every request the line's
/// runs made, gates included, from asking to your answer.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageTime {
    pub line_id: String,
    pub line_name: Option<String>,
    pub stage: String,
    pub stays: i64,
    pub median_seconds: f64,
    pub longest_seconds: f64,
}

/// Live work that has been in its stage longer than any finished stay there.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlowStay {
    pub run_id: Uuid,
    /// `None` for a stage of the whole run.
    pub ticket_id: Option<Uuid>,
    pub stage: String,
    pub since: Timestamp,
    pub longest_seconds: f64,
}

/// Every stay in a stage, with `left_at` null while it lasts, and `usual`,
/// which sums up the finished ones. `$1` is the window in days. A step that
/// failed or was cancelled says nothing about how long the stage takes, and
/// neither does a stay the user paused. A review the user had to settle ends
/// with their answer, so shipping starts there.
macro_rules! stays {
    ($rest:literal) => {
        concat!(
            "WITH every_stay AS (
                SELECT s.run_id, s.ticket_id, s.kind AS stage, s.created_at AS entered_at,
                       s.finished_at AS left_at
                FROM factory_steps s WHERE s.status IN ('running', 'waiting', 'done')
                UNION ALL
                SELECT q.run_id, q.ticket_id, w.stage, q.created_at, q.answered_at
                FROM factory_requests q
                CROSS JOIN LATERAL (VALUES (CASE q.purpose WHEN 'gate' THEN 'gate_a' ELSE q.purpose END),
                                           ('your_answer')) w (stage)
                WHERE q.status IN ('open', 'answered')
                  AND w.stage IN ('gate_a', 'gate_b', 'gate_c', 'your_answer')
                UNION ALL
                SELECT t.run_id, t.id, 'shipping', r.reviewed_at,
                       CASE WHEN t.status = 'merged' THEN t.status_changed_at END
                FROM factory_tickets t
                JOIN LATERAL (
                    SELECT greatest(max(s.finished_at),
                                    (SELECT max(q.answered_at) FROM factory_requests q
                                     WHERE q.run_id = t.run_id AND q.ticket_id = t.id
                                       AND q.purpose = 'pr_review_unresolved')) AS reviewed_at
                    FROM factory_steps s
                    WHERE s.run_id = t.run_id AND s.ticket_id = t.id
                      AND s.kind = 'pr_review' AND s.status = 'done'
                    HAVING count(*) > 0
                ) r ON true
                WHERE t.status = 'pr_open'
                   OR (t.status = 'merged' AND t.status_changed_at > r.reviewed_at)
             ),
             stays AS (
                SELECT * FROM every_stay y
                WHERE NOT EXISTS (
                    SELECT 1 FROM factory_events e
                    WHERE e.run_id = y.run_id AND e.kind = 'paused'
                      AND e.created_at BETWEEN y.entered_at AND COALESCE(y.left_at, now())
                )
             ),
             usual AS (
                SELECT f.line_id, max(f.line_config->>'name') AS line_name, y.stage,
                       count(*) AS stays,
                       percentile_cont(0.5) WITHIN GROUP (ORDER BY y.seconds) AS median_seconds,
                       max(y.seconds) AS longest_seconds
                FROM (SELECT *, extract(epoch FROM left_at - entered_at)::float8 AS seconds
                      FROM stays
                      WHERE left_at > now() - make_interval(days => $1)) y
                JOIN factory_runs f ON f.id = y.run_id
                WHERE f.line_id IS NOT NULL
                GROUP BY f.line_id, y.stage
             ) ",
            $rest
        )
    };
}

/// Each line's times, the stage its work sits in longest first.
pub async fn stage_times(db: &PgPool) -> sqlx::Result<Vec<StageTime>> {
    sqlx::query_as(stays!(
        "SELECT * FROM usual ORDER BY line_id, median_seconds DESC, stage"
    ))
    .bind(WINDOW_DAYS)
    .fetch_all(db)
    .await
}

/// Live work that is slower than usual. A paused run is left out: the user
/// stopped it.
pub async fn slow_stays(db: &PgPool) -> sqlx::Result<Vec<SlowStay>> {
    sqlx::query_as(stays!(
        "SELECT y.run_id, y.ticket_id, y.stage, y.entered_at AS since, u.longest_seconds
         FROM stays y
         JOIN factory_runs f ON f.id = y.run_id
         JOIN usual u ON u.line_id = f.line_id AND u.stage = y.stage
         WHERE y.left_at IS NULL AND y.stage <> 'your_answer'
           AND f.status IN ('building', 'pr_open') AND f.paused_at IS NULL
           AND u.stays >= $2
           AND now() - y.entered_at > make_interval(secs => u.longest_seconds)
         ORDER BY y.entered_at"
    ))
    .bind(WINDOW_DAYS)
    .bind(MIN_STAYS)
    .fetch_all(db)
    .await
}
