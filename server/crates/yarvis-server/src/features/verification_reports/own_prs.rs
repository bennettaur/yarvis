//! The user's own PRs that had a report, for what their reviewers still found.

use std::collections::{BTreeMap, HashMap};

use sqlx::PgPool;
use uuid::Uuid;
use yarvis_db::Timestamp;
use yarvis_forge::types::pr::PrRef;

use super::missed::{CheckedPr, LinkedPr, key_of};
use super::numbers::{MARK_SLACK, label_of, shown_spots};
use super::period::Period;
use crate::features::review_workspaces::checklist::pr_runs;
use crate::features::review_workspaces::verification::VERIFICATION_RUN_KIND;
use crate::features::workspaces::service::{Repo, workspace_pr_ref};

/// The PRs linked to a workspace that had a report by the period's end.
pub async fn linked_prs(db: &PgPool, period: Period) -> sqlx::Result<Vec<LinkedPr>> {
    // An open PR in an active workspace is polled every few minutes. One last
    // updated before the period is merged, or its workspace was archived.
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
        .map(|pr| (key_of(&pr), pr))
        .collect();

    let keys: Vec<&str> = refs.keys().map(String::as_str).collect();
    let reported: Vec<(String, Timestamp, Timestamp)> = sqlx::query_as(
        "SELECT meta->>'refKey', min(finished_at), max(finished_at) FROM agent_runs \
         WHERE kind = $1 AND status = 'succeeded' AND finished_at < $2 \
           AND lower(meta->>'refKey') = ANY($3) \
         GROUP BY 1 ORDER BY 1",
    )
    .bind(VERIFICATION_RUN_KIND)
    .bind(period.end)
    .bind(keys)
    .fetch_all(db)
    .await?;

    let until = Timestamp(period.end);
    let mut prs = Vec::new();
    for (key, first, last) in reported {
        let Some(pr) = refs.get(&key.to_lowercase()) else {
            continue;
        };
        let runs = pr_runs(db, &key, until).await?;
        // `CheckedPr` allows for the slack, which is only for a period's ends:
        // a review bot can answer minutes after the checks.
        let since = (first.0 - MARK_SLACK).max(period.start);
        let checked = CheckedPr {
            pr: pr.clone(),
            label: label_of(pr),
            since: Some(Timestamp(since)),
            until,
            spots: shown_spots(db, &key, &runs).await?,
        };
        prs.push(LinkedPr {
            checked,
            ran: last.0 >= period.start,
        });
    }
    Ok(prs)
}
