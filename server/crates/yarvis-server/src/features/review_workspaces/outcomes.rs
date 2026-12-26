//! What the user said about the problems a verification report raised: from
//! their feedback on the report and the comments they drafted from it. The
//! replay comparison and the verification reports count from this, and the
//! prevention suggestions take their past cases from it.

use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use yarvis_db::Timestamp;

use super::drafts::drafted_from;
use super::feedback::{FeedbackAction, agreed_by_feedback};
use super::verification::report::similar_titles;
use crate::features::reflections::gather::{Flag, same_spot};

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

/// Whether a reported problem is one the user judged.
pub fn is_same_problem(known: &Known, flag: &Flag) -> bool {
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

/// The problems the user judged on a PR at one head, from their feedback on
/// the report and the comments they drafted from it. Several runs at one head
/// report a problem again, so only its newest answer counts.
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
            rejected: false,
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
}
