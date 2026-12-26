//! What two replays found on each PR of the set, against what the user already
//! said about it. No model has a part in it.

use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use yarvis_db::Timestamp;

use super::replay_set;
use crate::features::reflections::gather::{Flag, flags_of, same_spot};
use crate::features::review_workspaces::checklist::ReplayedReport;
use crate::features::review_workspaces::drafts::drafted_from;
use crate::features::review_workspaces::feedback::{FeedbackAction, agreed_by_feedback};
use crate::features::review_workspaces::verification::report::{
    CHECK_FAILED_TITLE, similar_titles,
};

/// A problem on a PR that the user has already judged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Known {
    pub title: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    /// Whether the user agreed with it; otherwise they rejected it.
    pub agreed: bool,
    /// The sections it came from. A replay without any of them can't be
    /// expected to report it, and none can report one from outside them.
    #[serde(skip)]
    pub sections: Vec<String>,
    /// When they answered.
    #[serde(skip)]
    pub updated_at: Timestamp,
}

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

/// Whether a replay's problem is one the user judged.
fn is_same_problem(known: &Known, flag: &Flag) -> bool {
    alike(known, (&flag.title, flag.path.as_deref(), flag.line))
}

/// Whether a problem is `known`: alike in its title and, when both name a
/// file, in the same place.
fn alike(known: &Known, (title, path, line): (&str, Option<&str>, Option<i64>)) -> bool {
    similar_titles(&known.title, title)
        && (known.path.is_none()
            || path.is_none()
            || same_spot((known.path.as_deref(), known.line), (path, line)))
}

/// The problems the user judged on a PR at one head, from their
/// feedback on the report and the comments they drafted from it. Several runs
/// at one head report a problem again, so only its newest answer counts.
pub async fn known_answers(db: &PgPool, ref_key: &str, head_sha: &str) -> sqlx::Result<Vec<Known>> {
    type Actions = sqlx::types::Json<Vec<FeedbackAction>>;
    type Feedback = (
        String,
        Value,
        Option<String>,
        Option<String>,
        Actions,
        Option<Timestamp>,
        Timestamp,
    );
    let feedback: Vec<Feedback> = sqlx::query_as(
        "SELECT section, item, verdict, rating, actions, verdict_at, updated_at \
         FROM verification_feedback WHERE ref_key = $1 AND head_sha = $2 AND kind IN ('finding', 'gap', 'concern') \
         ORDER BY updated_at DESC",
    )
    .bind(ref_key)
    .bind(head_sha)
    .fetch_all(db)
    .await?;
    let drafts: Vec<(String, String, String, i32, String, Timestamp)> = sqlx::query_as(
        "SELECT source_key, title, path, line, outcome, updated_at FROM review_drafts \
         WHERE ref_key = $1 AND head_sha = $2 AND outcome IS NOT NULL ORDER BY updated_at DESC",
    )
    .bind(ref_key)
    .bind(head_sha)
    .fetch_all(db)
    .await?;
    let feedback = feedback.into_iter().filter_map(
        |(section, item, verdict, rating, actions, verdict_at, updated_at)| {
            let text = |key: &str| item.get(key).and_then(Value::as_str).map(str::to_string);
            Some(Known {
                title: text("title")?,
                path: text("path"),
                line: item.get("line").and_then(Value::as_i64),
                agreed: agreed_by_feedback(
                    verdict.as_deref(),
                    verdict_at,
                    rating.as_deref(),
                    &actions.0,
                )?,
                sections: vec![section],
                updated_at,
            })
        },
    );
    let drafts =
        drafts.into_iter().map(
            |(source_key, title, path, line, outcome, updated_at)| Known {
                title,
                path: Some(path),
                line: Some(line.into()),
                agreed: outcome != "dropped",
                sections: drafted_from(&source_key).into_iter().collect(),
                updated_at,
            },
        );
    let mut known: Vec<Known> = Vec::new();
    // Feedback first: a verdict on the report says it more plainly than a draft.
    for answer in feedback.chain(drafts) {
        let spot = (answer.title.as_str(), answer.path.as_deref(), answer.line);
        match known.iter_mut().find(|k| alike(k, spot)) {
            Some(newer) => newer.sections.extend(answer.sections),
            None => known.push(answer),
        }
    }
    Ok(known)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn known(title: &str, path: Option<&str>, line: Option<i64>) -> Known {
        Known {
            title: title.into(),
            path: path.map(str::to_string),
            line,
            agreed: true,
            sections: Vec::new(),
            updated_at: Timestamp::now(),
        }
    }

    fn flag(title: &str, path: Option<&str>, line: Option<i64>) -> Flag {
        Flag {
            section: "bugs".into(),
            severity: "high".into(),
            title: title.into(),
            path: path.map(str::to_string),
            line,
            matched: false,
            folded: false,
        }
    }

    #[test]
    fn the_same_problem_is_alike_in_words_and_place() {
        let k = known("Retry drops the last item", Some("src/a.ts"), Some(10));
        let same = "The last item is dropped on retry";
        assert!(is_same_problem(
            &k,
            &flag("Retry drops last item twice", Some("src/a.ts"), Some(13))
        ));
        assert!(!is_same_problem(
            &k,
            &flag("Retry drops the last item", Some("src/b.ts"), Some(10))
        ));
        assert!(!is_same_problem(
            &k,
            &flag("Retry drops the last item", Some("src/a.ts"), Some(40))
        ));
        assert!(!is_same_problem(
            &k,
            &flag("Token is logged", Some("src/a.ts"), Some(10))
        ));
        // A risk concern may name no file.
        assert!(is_same_problem(&k, &flag(same, None, None)));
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
