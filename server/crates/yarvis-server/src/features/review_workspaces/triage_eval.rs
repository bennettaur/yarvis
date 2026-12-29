//! `yarvis-server review-triage-eval`: how well the decision model judges
//! tripwires, on made-up cases and, when asked, on what the trial recorded.
//! It only reads the database, and never migrates it.

use std::collections::HashMap;
use std::io::Write;
use std::sync::LazyLock;

use serde::Deserialize;
use sqlx::postgres::{PgConnectOptions, PgConnection};
use sqlx::{ConnectOptions, FromRow};
use uuid::Uuid;
use yarvis_db::Timestamp;

use super::agent_context::number_patch;
use super::feedback::{FeedbackAction, agreed_by_feedback};
use super::replay::cli::{confirmed, printable};
use super::triage::{ShownPatch, question_input};
use super::tripwires::{ChangedFile, Tripwire, TripwireCollector, TripwireKind};
use crate::AppState;
use crate::features::agents::decide::{decision_model_config, judge};
use crate::features::agents::decision_records::RecordedDecision;

const USAGE: &str = "usage: bun run review:triage-eval [--with-records]";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Expected {
    Harmless,
    LookCloser,
}

impl Expected {
    fn as_str(self) -> &'static str {
        match self {
            Self::Harmless => "harmless",
            Self::LookCloser => "look-closer",
        }
    }
}

/// Where a case's right answer comes from, the most reliable first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    MadeUp,
    Reviewer,
    Check,
}

impl Source {
    const ALL: [Self; 3] = [Self::MadeUp, Self::Reviewer, Self::Check];

    fn title(self) -> &'static str {
        match self {
            Self::MadeUp => "Made-up cases",
            Self::Reviewer => "Records, against your feedback",
            Self::Check => "Records, against what the check reported",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Case {
    pub name: String,
    pub expect: Expected,
    pub source: Source,
    pub input: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MadeUpCase {
    id: String,
    expect: Expected,
    kind: TripwireKind,
    path: String,
    status: String,
    /// Why the answer is right, shown when the model gets it wrong.
    why: String,
    patch: Vec<String>,
}

static MADE_UP: LazyLock<Vec<MadeUpCase>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../evals/review-triage.json"))
        .expect("the eval cases parse")
});

impl MadeUpCase {
    /// What the report's own rules find in the case, of its kind.
    fn tripwire(&self) -> Option<Tripwire> {
        let file = ChangedFile {
            path: &self.path,
            old_path: None,
            status: &self.status,
            binary: false,
            skim: false,
        };
        let mut collector = TripwireCollector::new([file]);
        collector.on_patch(&file, &self.patch.join("\n"));
        let found = collector.result().tripwires;
        found.into_iter().find(|t| t.kind == self.kind)
    }

    fn case(&self) -> Option<Case> {
        let patch = ShownPatch::Text {
            text: &number_patch(&self.patch.join("\n")),
            cut_off: false,
        };
        Some(Case {
            name: format!("{} ({})", self.id, self.why),
            expect: self.expect,
            source: Source::MadeUp,
            input: question_input(&self.tripwire()?, &self.status, patch)?,
        })
    }
}

fn made_up_cases() -> Vec<Case> {
    MADE_UP.iter().filter_map(MadeUpCase::case).collect()
}

/// Whether to use the trial's records too.
pub fn parse(args: &[String]) -> Result<bool, String> {
    match args {
        [] => Ok(false),
        [flag] if flag == "--with-records" => Ok(true),
        _ => Err(USAGE.into()),
    }
}

/// Asks the saved decision model about every case and prints how it did.
pub async fn run(state: &AppState, database_url: &str, with_records: bool) -> Result<(), String> {
    let mut cases = made_up_cases();
    if with_records {
        let options = database_url
            .parse()
            .map_err(|_| "the database URL can't be read".to_string())?;
        cases.extend(recorded_cases(options, "public").await?);
    }
    let config = decision_model_config(state).await;
    let Some(model) = &config.model else {
        return Err("no decision model is set: pick one in Settings first".into());
    };
    let say = |line: &str| {
        // Not `println!`, which panics once the terminal has been closed.
        let _ = writeln!(std::io::stdout(), "{}", printable(line));
    };
    say(&format!(
        "{} questions for {}/{}, one call each.",
        cases.len(),
        model.provider,
        model.model
    ));
    if !confirmed()? {
        say("Nothing was asked.");
        return Ok(());
    }
    let name = RecordedDecision::ReportTripwire.as_str();
    let mut answers = Vec::with_capacity(cases.len());
    for case in &cases {
        let judged = judge(state, &config, name, &case.input, None)
            .await
            .ok_or("the decision model can't be used here: its provider has no key, the vault is locked, or the report-tripwire specialist is off")?;
        answers.push(judged.choice().map(str::to_string));
    }
    for line in score(&cases, &answers) {
        say(&line);
    }
    Ok(())
}

/// How the answers compare to the cases' own, one line at a time.
fn score(cases: &[Case], answers: &[Option<String>]) -> Vec<String> {
    let mut lines = Vec::new();
    for source in Source::ALL {
        let asked: Vec<(&Case, Option<&str>)> = cases
            .iter()
            .zip(answers)
            .filter(|(case, _)| case.source == source)
            .map(|(case, answer)| (case, answer.as_deref()))
            .collect();
        if asked.is_empty() {
            continue;
        }
        let right = asked
            .iter()
            .filter(|(case, answer)| *answer == Some(case.expect.as_str()))
            .count();
        let unanswered = asked.iter().filter(|(_, answer)| answer.is_none()).count();
        lines.push(format!(
            "{}: {right} of {} right, {unanswered} not answered",
            source.title(),
            asked.len()
        ));
        // The costly mistake first: a place someone should have read.
        for (expect, wrong) in [
            (Expected::LookCloser, "WRONGLY CALLED HARMLESS"),
            (Expected::Harmless, "look closer, though harmless"),
        ] {
            let missed = asked.iter().filter(|(case, answer)| {
                case.expect == expect && answer.is_some_and(|a| a != expect.as_str())
            });
            lines.extend(missed.map(|(case, _)| format!("  {wrong}: {}", case.name)));
        }
    }
    lines
}

#[derive(FromRow)]
struct RecordRow {
    agent_run_id: Uuid,
    path: String,
    subject: String,
    outcome: Option<String>,
    input: String,
    /// How many findings the check reported in the file.
    findings: i64,
}

#[derive(FromRow)]
struct FeedbackRow {
    run_id: Uuid,
    path: String,
    verdict: Option<String>,
    verdict_at: Option<Timestamp>,
    rating: Option<String>,
    actions: sqlx::types::Json<Vec<FeedbackAction>>,
}

/// Options for a connection on which Postgres itself refuses a write.
pub fn read_only(options: PgConnectOptions, schema: &str) -> PgConnectOptions {
    options.options([
        ("default_transaction_read_only", "on"),
        ("search_path", schema),
    ])
}

/// What the trial recorded, each labelled by the user's feedback on the
/// check's findings in that file, or else by whether it reported any.
pub async fn recorded_cases(options: PgConnectOptions, schema: &str) -> Result<Vec<Case>, String> {
    let read = async {
        let mut db: PgConnection = read_only(options, schema).connect().await?;
        let records: Vec<RecordRow> = sqlx::query_as(
            "SELECT r.agent_run_id, r.path, r.subject, r.outcome, r.input,
                    (SELECT count(*)
                     FROM jsonb_path_query(run.result, '$.malice.findings[*]') finding
                     WHERE finding->>'path' = r.path) AS findings
             FROM decision_records r
             JOIN agent_runs run ON run.id = r.agent_run_id
             WHERE r.decision = 'report-tripwire' AND r.input IS NOT NULL
             ORDER BY r.created_at",
        )
        .fetch_all(&mut db)
        .await?;
        let runs: Vec<Uuid> = records.iter().map(|r| r.agent_run_id).collect();
        let feedback: Vec<FeedbackRow> = sqlx::query_as(
            "SELECT run_id, item->>'path' AS path, verdict, verdict_at, rating, actions
             FROM verification_feedback
             WHERE run_id = ANY($1) AND section = 'malice' AND kind = 'finding'
               AND item->>'path' IS NOT NULL",
        )
        .bind(runs)
        .fetch_all(&mut db)
        .await?;
        Ok::<_, sqlx::Error>((records, feedback))
    };
    let (records, feedback) = read.await.map_err(|e| match &e {
        // An undefined table or column.
        sqlx::Error::Database(d) if matches!(d.code().as_deref(), Some("42P01" | "42703")) => {
            format!(
                "this database is from an older Yarvis; start this version of the app once first ({})",
                d.message()
            )
        }
        _ => format!("couldn't read the records: {e}"),
    })?;
    let mut said: HashMap<(Uuid, String), Vec<bool>> = HashMap::new();
    for row in feedback {
        let agreed = agreed_by_feedback(
            row.verdict.as_deref(),
            row.verdict_at,
            row.rating.as_deref(),
            &row.actions,
        );
        if let Some(agreed) = agreed {
            said.entry((row.run_id, row.path)).or_default().push(agreed);
        }
    }
    let labelled = records.into_iter().filter_map(|record| {
        let answers = said.get(&(record.agent_run_id, record.path));
        let (expect, source) = label(
            answers.map(Vec::as_slice).unwrap_or_default(),
            record.findings,
            record.outcome.as_deref(),
        )?;
        Some(Case {
            name: record.subject,
            expect,
            source,
            input: record.input,
        })
    });
    Ok(labelled.collect())
}

/// The right answer for a recorded tripwire. `agreed` is whether the user
/// agreed with each finding they judged in its file, of `findings` there.
/// `None` when neither they nor the check say.
fn label(agreed: &[bool], findings: i64, outcome: Option<&str>) -> Option<(Expected, Source)> {
    if agreed.contains(&true) {
        return Some((Expected::LookCloser, Source::Reviewer));
    }
    if !agreed.is_empty() && agreed.len() as i64 >= findings {
        return Some((Expected::Harmless, Source::Reviewer));
    }
    match outcome? {
        "reported" => Some((Expected::LookCloser, Source::Check)),
        "not-reported" => Some((Expected::Harmless, Source::Check)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_made_up_case_sets_off_the_rule_it_names() {
        for case in MADE_UP.iter() {
            assert!(case.case().is_some(), "{} sets off nothing", case.id);
        }
        let ids: HashSet<&str> = MADE_UP.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids.len(), MADE_UP.len());
    }

    #[test]
    fn the_made_up_cases_have_both_answers_for_each_kind_they_cover() {
        let kinds: HashSet<&str> = MADE_UP.iter().map(|c| c.kind.as_str()).collect();
        for kind in kinds {
            for expect in [Expected::Harmless, Expected::LookCloser] {
                assert!(
                    MADE_UP
                        .iter()
                        .any(|c| c.kind.as_str() == kind && c.expect == expect),
                    "no {} case of {kind}",
                    expect.as_str()
                );
            }
        }
    }

    #[test]
    fn the_users_feedback_outranks_the_check() {
        use Expected::*;
        for (agreed, findings, outcome, expected) in [
            (
                &[true, false][..],
                2,
                Some("reported"),
                Some((LookCloser, Source::Reviewer)),
            ),
            (
                &[false][..],
                1,
                Some("reported"),
                Some((Harmless, Source::Reviewer)),
            ),
            // One of the two findings hasn't been judged.
            (
                &[false][..],
                2,
                Some("reported"),
                Some((LookCloser, Source::Check)),
            ),
            (
                &[][..],
                0,
                Some("not-reported"),
                Some((Harmless, Source::Check)),
            ),
            (&[][..], 0, None, None),
        ] {
            assert_eq!(label(agreed, findings, outcome), expected);
        }
    }

    #[test]
    fn scores_each_source_and_names_what_was_missed() {
        let case = |name: &str, expect, source| Case {
            name: name.into(),
            expect,
            source,
            input: String::new(),
        };
        let cases = [
            case("a", Expected::LookCloser, Source::MadeUp),
            case("b", Expected::Harmless, Source::MadeUp),
            case("c", Expected::Harmless, Source::MadeUp),
            case("d", Expected::Harmless, Source::Check),
        ];
        let answers = [
            Some("harmless"),
            Some("look-closer"),
            None,
            Some("harmless"),
        ];
        assert_eq!(
            score(&cases, &answers.map(|a| a.map(str::to_string))),
            [
                "Made-up cases: 0 of 3 right, 1 not answered",
                "  WRONGLY CALLED HARMLESS: a",
                "  look closer, though harmless: b",
                "Records, against what the check reported: 1 of 1 right, 0 not answered",
            ]
        );
    }

    #[test]
    fn parses_its_one_flag() {
        assert_eq!(parse(&[]), Ok(false));
        assert_eq!(parse(&["--with-records".into()]), Ok(true));
        assert!(parse(&["--other".into()]).is_err());
    }
}
