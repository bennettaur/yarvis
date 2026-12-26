//! What two replays found on each PR of the set, against what the user already
//! said about it. No model has a part in it.

use serde::Serialize;
use sqlx::PgPool;

use super::replay_set;
use crate::features::reflections::gather::{Flag, flags_of};
use crate::features::review_workspaces::checklist::ReplayedReport;
use crate::features::review_workspaces::outcomes::{Known, is_same_problem, known_answers};
use crate::features::review_workspaces::verification::report::CHECK_FAILED_TITLE;

/// One replay of one PR.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Side {
    #[serde(flatten)]
    replayed: ReplayedReport,
    /// For each of the PR's known problems, whether this replay reported it.
    reported: Vec<bool>,
    /// For each known problem, whether the second opinion folded every copy it reported.
    folded: Vec<bool>,
    /// Problems it reported that the user has said nothing about.
    unjudged: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ReplayedPr {
    ref_key: String,
    head_sha: String,
    known: Vec<Known>,
    /// How many of the user's answers aren't in `known`, since no side ran the check they are about.
    left_out: usize,
    /// One for each label; `None` when the PR wasn't replayed under it.
    sides: Vec<Option<Side>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplayComparison {
    labels: Vec<String>,
    prs: Vec<ReplayedPr>,
}

/// Every PR of the set with what each label's replay found.
pub async fn compare_replays(db: &PgPool, labels: &[String]) -> sqlx::Result<ReplayComparison> {
    let mut prs = Vec::new();
    for pr in replay_set(db).await? {
        let mut replays = Vec::new();
        for label in labels {
            replays.push(pr.replayed(db, label).await?);
        }
        let ran = |section: &String| {
            let mut items = replays.iter().flatten().flat_map(|r| &r.items);
            items.any(|i| i.section.as_str() == section)
        };
        let (known, left_out): (Vec<Known>, Vec<Known>) =
            known_answers(db, &pr.ref_key, &pr.head_sha)
                .await?
                .into_iter()
                .partition(|k| k.sections.iter().any(ran));
        let sides = replays
            .into_iter()
            .map(|r| r.map(|replayed| side_of(replayed, &known, &left_out)))
            .collect();
        prs.push(ReplayedPr {
            ref_key: pr.ref_key,
            head_sha: pr.head_sha,
            known,
            left_out: left_out.len(),
            sides,
        });
    }
    Ok(ReplayComparison {
        labels: labels.to_vec(),
        prs,
    })
}

fn side_of(replayed: ReplayedReport, known: &[Known], left_out: &[Known]) -> Side {
    let mut flags = flags_of(replayed.report.as_ref());
    // Says a check couldn't run, not that the PR has a problem.
    flags.retain(|f| f.title != CHECK_FAILED_TITLE);
    let reports =
        |k: &Known| -> Vec<&Flag> { flags.iter().filter(|f| is_same_problem(k, f)).collect() };
    Side {
        reported: known.iter().map(|k| !reports(k).is_empty()).collect(),
        folded: known
            .iter()
            .map(|k| {
                let found = reports(k);
                !found.is_empty() && found.iter().all(|f| f.folded)
            })
            .collect(),
        unjudged: flags
            .iter()
            .filter(|f| !known.iter().chain(left_out).any(|k| is_same_problem(k, f)))
            .count(),
        replayed,
    }
}
#[cfg(test)]
mod tests {
    use serde_json::json;
    use yarvis_db::Timestamp;

    use super::*;

    fn known(title: &str, path: Option<&str>, line: Option<i64>) -> Known {
        Known {
            title: title.into(),
            path: path.map(str::to_string),
            line,
            agreed: true,
            sections: Vec::new(),
            updated_at: Timestamp::now(),
            run_id: None,
            head_sha: "aaa".into(),
        }
    }

    #[test]
    fn a_problem_whose_answer_was_left_out_isnt_unjudged() {
        let replayed = ReplayedReport {
            report: json!({ "bugs": { "findings": [{ "title": "Token is logged" }, { "title": "Slow loop" }] } })
                .as_object()
                .cloned(),
            items: Vec::new(),
            cost_usd: 0.0,
            run_seconds: 0,
            models: Default::default(),
            setups: Vec::new(),
        };
        let left_out = [known("Token is logged", None, None)];
        let side = side_of(replayed, &[], &left_out);
        assert_eq!((side.reported.len(), side.unjudged), (0, 1));
    }

    #[test]
    fn a_known_problem_counts_as_found_when_folded_and_as_folded_only_when_every_copy_is() {
        let replayed = ReplayedReport {
            report: json!({
                "bugs": { "findings": [
                    { "title": "Token is logged", "folded": true },
                    { "title": "Slow loop", "folded": true },
                ] },
                "risk": { "concerns": [{ "title": "Slow loop" }] },
            })
            .as_object()
            .cloned(),
            items: Vec::new(),
            cost_usd: 0.0,
            run_seconds: 0,
            models: Default::default(),
            setups: Vec::new(),
        };
        let known = ["Token is logged", "Slow loop", "Never found"].map(|t| known(t, None, None));
        let side = side_of(replayed, &known, &[]);
        assert_eq!(side.reported, [true, true, false]);
        assert_eq!(side.folded, [true, false, false]);
    }
}
