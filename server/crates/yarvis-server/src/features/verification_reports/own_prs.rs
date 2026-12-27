//! The user's own PRs that had a report, for what their reviewers still found.

use std::collections::{BTreeMap, HashMap};

use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::types::pr::PrRef;

use super::missed::CheckedPr;
use super::numbers::{label_of, shown_spots};
use super::period::Period;
use crate::features::review_workspaces::checklist::pr_runs;
use crate::features::review_workspaces::verification::VERIFICATION_RUN_KIND;
use crate::features::workspaces::service::{Repo, workspace_pr_ref};

/// The PRs linked to a workspace that were open in the period and had a report
/// by its end. A linked PR can be someone else's, which only reading it tells.
pub async fn linked_prs(db: &PgPool, period: Period) -> sqlx::Result<Vec<CheckedPr>> {
    // Open PRs are polled every few minutes, so one last updated before the
    // period had closed by then.
    let linked: Vec<(Uuid, i32)> = sqlx::query_as(
        "SELECT DISTINCT wr.repo_id, p.pr_number \
         FROM workspace_repo_pr p JOIN workspace_repos wr ON wr.id = p.workspace_repo_id \
         WHERE NOT p.dismissed AND p.updated_at >= $1",
    )
    .bind(period.start)
    .fetch_all(db)
    .await?;
    let repos: Vec<Repo> = sqlx::query_as("SELECT * FROM repos").fetch_all(db).await?;
    let repos: HashMap<Uuid, Repo> = repos.into_iter().map(|r| (r.id, r)).collect();
    let refs: BTreeMap<String, PrRef> = linked
        .into_iter()
        .filter_map(|(repo, number)| workspace_pr_ref(repos.get(&repo)?, number.into()))
        .map(|pr| (pr.key(), pr))
        .collect();

    let keys: Vec<&str> = refs.keys().map(String::as_str).collect();
    let reported: Vec<(String, Timestamp)> = sqlx::query_as(
        "SELECT meta->>'refKey', min(finished_at) FROM agent_runs \
         WHERE kind = $1 AND status = 'succeeded' AND finished_at < $2 \
           AND meta->>'refKey' = ANY($3) \
         GROUP BY 1 ORDER BY 1",
    )
    .bind(VERIFICATION_RUN_KIND)
    .bind(period.end)
    .bind(keys)
    .fetch_all(db)
    .await?;

    let until = Timestamp(period.end);
    let mut prs = Vec::new();
    for (key, first_report) in reported {
        let Some(pr) = refs.get(&key) else { continue };
        let runs = pr_runs(db, &key, until).await?;
        prs.push(CheckedPr {
            pr: pr.clone(),
            label: label_of(pr),
            since: Some(Timestamp(first_report.0.max(period.start))),
            until,
            spots: shown_spots(db, &key, &runs).await?,
        });
    }
    Ok(prs)
}
