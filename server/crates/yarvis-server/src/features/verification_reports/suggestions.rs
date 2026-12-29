//! The changes a report suggests. A model reads the numbers and proposes them,
//! with no tools; code checks what it answers and writes the evidence.
//!
//! A suggestion can end up in a brief for a public repo, so the model is never
//! told which PR, repo or file a problem was in, and one that names any of the
//! period's is dropped before it is saved.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::types::Json;
use uuid::Uuid;
use yarvis_agent_cli::args::RunPolicy;
use yarvis_db::Timestamp;

use super::numbers::{Outcome, ReportNumbers};
use super::redact::redact;
use crate::AppState;
use crate::features::agent_runs::service::{
    ClaudeRunHandle, ClaudeRunOptions, OutputSpec, RunDeps, spotlight, start_claude_run,
};
use crate::features::attention::nav_target::AttentionNavTarget;
use crate::features::improvements::service::{
    ReportSuggestion, SuggestionStatus, list_report_suggestions, save_report_suggestions,
};
use crate::features::issues::service::sanitize_issue_text;
use crate::features::issues::tools::YARVIS_REPO;
use crate::features::reflections::gather::{COMMENT_CHARS, MAX_COMMENTS_PER_PR, clip};
use crate::features::web::extract::{single_line, strip_invisible};

pub const SUGGESTION_RUN_KIND: &str = "report-suggestions";
/// More than fit on one screen wouldn't be read.
const MAX_SUGGESTIONS: usize = 10;
const TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How long a claim holds with no run to show for it, in case the server
/// stopped in between. Starting a run takes seconds.
const CLAIM_MINUTES: i32 = 5;

const TASK: &str = "Yarvis runs a set of checks on pull requests before the user reviews them. \
The data below is what those checks raised over a period, and what the user did about each problem: \
\"real\" means the user agreed or acted on it, \"rejected\" that they said it was wrong or not worth \
raising, \"ignored\" that they saw it and did nothing, \"notOpened\" and \"unknown\" say nothing about \
its quality. It also has how often they agreed with the checks' judgements, the reasons they wrote, \
and the comments they left on code where no problem was shown. The comments other people and bots \
left on the user's own pull requests where no problem was shown are listed apart. Such a comment may \
be a problem the checks missed, or only a question or a matter of taste. \
In those, [link], [person] and [file] stand for what was taken out.

Suggest changes to Yarvis's checks, to what they are told to look for, or to how their results are \
shown, that would raise fewer unwanted problems, miss less, or give the user less to read. Look for \
patterns across several problems; one odd case isn't a pattern. Suggest nothing the data doesn't \
support: an empty list is a good answer. At most 10, most useful first.

For each, give a title of a few words, the change in one or two plain sentences that someone could \
act on without seeing this data, and the ids of every entry that supports it. Yarvis is a public \
project and this data is private, so describe patterns in general terms: never name a company, \
product, repository, file, function or person from it, and never quote it.";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestedChange {
    /// A few words naming the change
    pub title: String,
    /// The change, in one or two plain sentences
    pub change: String,
    /// The ids of the entries that support it
    pub evidence: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SuggestionAnswer {
    pub suggestions: Vec<SuggestedChange>,
}

/// The numbers as the model reads them, each entry under an id. PRs are
/// numbered, so it sees which problems share one without learning its name.
fn material(numbers: &ReportNumbers) -> Value {
    let pr_number = |label: &str| numbers.all_prs().position(|p| p.label == label);
    let problems: Vec<Value> = (numbers.items.iter().enumerate())
        .map(|(i, item)| {
            json!({
                "id": format!("p{i}"),
                "check": numbers.check_label(&item.section),
                "problem": item.title,
                "outcome": item.outcome,
                "pr": pr_number(&item.pr),
            })
        })
        .collect();
    let judgements: Vec<Value> = (numbers.agreement.iter().enumerate())
        .filter(|(_, a)| a.answered > 0)
        .map(|(i, a)| {
            json!({
                "id": format!("j{i}"),
                "judgement": a.label,
                "answered": a.answered,
                "agreed": a.agreed,
                "tooHarsh": a.too_high,
                "tooLenient": a.too_low,
            })
        })
        .collect();
    let reasons: Vec<Value> = (numbers.reasons.iter().enumerate())
        .map(|(i, r)| {
            json!({
                "id": format!("r{i}"),
                "check": r.check,
                "about": r.title,
                "reason": r.reason,
            })
        })
        .collect();
    let comments: Vec<Value> = (numbers.missed.iter().enumerate())
        .map(|(i, m)| (i, m, redact(&m.comment).text))
        .filter(|(_, _, text)| !text.is_empty())
        .map(|(i, m, text)| {
            json!({
                "id": format!("m{i}"),
                "comment": text,
                "pr": pr_number(&m.pr),
            })
        })
        .collect();
    let mut on_pr: HashMap<&str, usize> = HashMap::new();
    let reviewers: Vec<Value> = (numbers.reviewers_found.iter().enumerate())
        .map(|(i, f)| (i, f, redact(&strip_invisible(&f.comment).text).text))
        .filter(|(_, _, text)| !text.is_empty())
        .filter(|(_, f, _)| {
            let sent = on_pr.entry(&f.pr).or_default();
            *sent += 1;
            *sent <= MAX_COMMENTS_PER_PR
        })
        .map(|(i, f, text)| (i, f, clip(&text, COMMENT_CHARS)))
        .map(|(i, f, text)| {
            json!({
                "id": format!("o{i}"),
                "comment": text,
                "pr": pr_number(&f.pr),
            })
        })
        .collect();
    json!({
        "problems": problems,
        "judgements": judgements,
        "reasons": reasons,
        "commentsWithNoProblemShown": comments,
        "reviewersCommentsWithNoProblemShown": reviewers,
        "checksThatRaisedNothing": numbers.silent_checks,
    })
}

fn prompt(numbers: &ReportNumbers) -> String {
    let data = serde_json::to_string_pretty(&material(numbers)).unwrap_or_default();
    format!("{TASK}\n\n{}", spotlight("report", &data))
}

/// The ids [`material`] gave the model.
fn sent_ids(numbers: &ReportNumbers) -> HashSet<String> {
    let material = material(numbers);
    let lists = [
        "problems",
        "judgements",
        "reasons",
        "commentsWithNoProblemShown",
        "reviewersCommentsWithNoProblemShown",
    ];
    lists
        .into_iter()
        .filter_map(|list| material[list].as_array())
        .flatten()
        .filter_map(|entry| entry["id"].as_str().map(str::to_string))
        .collect()
}

/// What the ids point at, as counts in our words. `None` when there are none
/// or one of them isn't an id the model was sent.
fn evidence_text(numbers: &ReportNumbers, ids: &[String]) -> Option<String> {
    let sent = sent_ids(numbers);
    let mut by_check: BTreeMap<&str, BTreeMap<&str, usize>> = BTreeMap::new();
    let mut prs = BTreeSet::new();
    let mut judgements = Vec::new();
    let mut reasons = 0;
    let mut comments = 0;
    let mut reviewers = 0;
    for id in ids.iter().collect::<BTreeSet<_>>() {
        if !sent.contains(id) {
            return None;
        }
        let (kind, index) = id.split_at_checked(1)?;
        let index: usize = index.parse().ok()?;
        match kind {
            "p" => {
                let item = numbers.items.get(index)?;
                let outcome = match item.outcome {
                    Outcome::Real => "real",
                    Outcome::Rejected => "rejected",
                    Outcome::Ignored => "ignored",
                    Outcome::NotOpened => "not opened",
                    Outcome::Unknown => "unknown",
                };
                let counts = by_check
                    .entry(numbers.check_label(&item.section))
                    .or_default();
                *counts.entry(outcome).or_default() += 1;
                prs.insert(item.pr.as_str());
            }
            "j" => {
                let a = numbers.agreement.get(index)?;
                let label = a.label.to_lowercase();
                judgements.push(format!(
                    "agreed with the {label} {} of {} times",
                    a.agreed, a.answered
                ));
            }
            "r" => {
                numbers.reasons.get(index)?;
                reasons += 1;
            }
            "m" => {
                prs.insert(numbers.missed.get(index)?.pr.as_str());
                comments += 1;
            }
            "o" => {
                prs.insert(numbers.reviewers_found.get(index)?.pr.as_str());
                reviewers += 1;
            }
            _ => return None,
        }
    }
    let mut parts: Vec<String> = by_check
        .into_iter()
        .map(|(check, counts)| {
            let counts: Vec<String> = counts.iter().map(|(o, n)| format!("{n} {o}")).collect();
            format!("{check}: {}", counts.join(", "))
        })
        .collect();
    if comments > 0 {
        let s = if comments == 1 { "" } else { "s" };
        parts.push(format!("{comments} comment{s} where nothing was shown"));
    }
    if reviewers > 0 {
        let s = if reviewers == 1 { "" } else { "s" };
        parts.push(format!(
            "{reviewers} reviewer comment{s} where nothing was shown"
        ));
    }
    if !prs.is_empty() {
        let s = if prs.len() == 1 { "" } else { "s" };
        parts.push(format!("on {} PR{s}", prs.len()));
    }
    parts.extend(judgements);
    if reasons > 0 {
        let s = if reasons == 1 { "" } else { "s" };
        parts.push(format!("{reasons} reason{s} you wrote"));
    }
    (!parts.is_empty()).then(|| parts.join("; "))
}

/// First words of an owner's name that say nothing about whose it is.
const COMMON_FIRST_WORDS: [&str; 30] = [
    "ai", "all", "api", "app", "apps", "big", "blue", "build", "cloud", "code", "core", "data",
    "dev", "digital", "first", "get", "go", "my", "new", "one", "open", "our", "red", "smart",
    "software", "team", "tech", "test", "the", "web",
];

/// Written like an identifier, but the name of something public.
const PUBLIC_NAMES: [&str; 14] = [
    "github",
    "gitlab",
    "devops",
    "javascript",
    "typescript",
    "nodejs",
    "postgresql",
    "mysql",
    "graphql",
    "openapi",
    "oauth",
    "macos",
    "ios",
    "wasm",
];

/// `text` as one lower-case run of letters and digits, so that "ledger_sync"
/// and "LedgerSync" are the same name.
fn squashed(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The words a name is made of, split at its separators and capitals.
fn parts(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut parts = vec![String::new()];
    for (i, c) in chars.iter().enumerate() {
        let after = |c: fn(char) -> bool| i > 0 && c(chars[i - 1]);
        // The C in "HTTPClient", but not the R in "PRs".
        let ends_acronym = chars.get(i + 1).is_some_and(|c| c.is_lowercase())
            && chars.get(i + 2).is_some_and(|c| c.is_lowercase());
        let starts_word = c.is_uppercase()
            && (after(char::is_lowercase) || (after(char::is_uppercase) && ends_acronym));
        if starts_word || !c.is_alphanumeric() {
            parts.push(String::new());
        }
        if c.is_alphanumeric()
            && let Some(part) = parts.last_mut()
        {
            part.extend(c.to_lowercase());
        }
    }
    parts.retain(|part| !part.is_empty());
    parts
}

/// The words in `text` that look like they come from code: "ledger_sync" and
/// "LedgerSync", but not "ledger".
fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| parts(word).len() > 1)
        .filter(|word| !PUBLIC_NAMES.contains(&squashed(word).as_str()))
}

/// The names a file's path gives away.
fn names_in_path(path: &str) -> Vec<String> {
    let (folders, file) = path.rsplit_once('/').unwrap_or(("", path));
    // "billing_ledger" is as telling by itself, but "index" or "src" is only a
    // word.
    let stem = file.split('.').next().unwrap_or(file);
    let telling = folders.split('/').chain([stem]);
    [path, file]
        .into_iter()
        .chain(telling)
        // "and/or" reads as a path, and its last word is in most sentences.
        .filter(|name| parts(name).len() > 1)
        .map(str::to_string)
        .collect()
}

/// The names in a PR comment. Its fenced code gives none: the
/// model never sees it, and its words would hold back too much.
fn names_in_comment(comment: &str) -> Vec<String> {
    let redacted = redact(comment);
    let mut names: Vec<String> = identifiers(&redacted.text).map(str::to_string).collect();
    let hyphenated = redacted
        .text
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .filter(|word| word.contains('-') && parts(word).len() > 1);
    names.extend(hyphenated.map(str::to_string));
    names.extend(redacted.places.iter().flat_map(|p| names_in_path(p)));
    let people = redacted.people.iter().flat_map(|p| p.split(['@', '/']));
    names.extend(people.map(str::to_string));
    names
}

/// The names from the period's PRs that a suggestion may not hold, squashed.
/// Yarvis's own are public.
fn private_names(numbers: &ReportNumbers) -> HashSet<String> {
    let mut names: Vec<String> = Vec::new();
    for pr in numbers.all_prs() {
        let (owner, others) = match &pr.target {
            AttentionNavTarget::Pr { owner, repo, .. } => {
                if (owner.as_str(), repo.as_str()) == YARVIS_REPO {
                    continue;
                }
                (owner, vec![repo.clone()])
            }
            AttentionNavTarget::AzurePr {
                org, project, repo, ..
            } => (org, vec![project.clone(), repo.clone()]),
            _ => continue,
        };
        names.push(owner.clone());
        names.extend(others);
        let first = parts(owner).into_iter().next();
        names.extend(first.filter(|word| !COMMON_FIRST_WORDS.contains(&word.as_str())));

        let items: Vec<_> = numbers.items.iter().filter(|i| i.pr == pr.label).collect();
        for path in items.iter().filter_map(|i| i.path.as_deref()) {
            names.extend(names_in_path(path));
        }
        for missed in numbers.missed.iter().filter(|m| m.pr == pr.label) {
            names.extend(names_in_path(&missed.path));
            names.extend(names_in_comment(&missed.comment));
        }
        let found = numbers.reviewers_found.iter();
        for found in found.filter(|f| f.pr == pr.label) {
            names.push(found.author.clone());
            names.extend(names_in_path(&found.path));
            names.extend(names_in_comment(&found.comment));
        }
        let reasons = numbers.reasons.iter().filter(|r| r.pr == pr.label);
        let written = reasons.flat_map(|r| [r.title.as_str(), r.reason.as_str()]);
        for text in items.iter().map(|i| i.title.as_str()).chain(written) {
            names.extend(identifiers(text).map(str::to_string));
        }
    }
    names
        .iter()
        .map(|name| squashed(name))
        .filter(|name| !name.is_empty())
        .collect()
}

/// Whether some whole words of `text` in a row spell one of `names`, however
/// they are separated.
fn holds_a_name(text: &str, names: &HashSet<String>) -> bool {
    let longest = names.iter().map(String::len).max().unwrap_or(0);
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .map(squashed)
        .filter(|word| !word.is_empty())
        .collect();
    (0..words.len()).any(|start| {
        let mut run = String::new();
        for word in &words[start..] {
            run.push_str(word);
            if run.len() > longest {
                return false;
            }
            if names.contains(&run) {
                return true;
            }
        }
        false
    })
}

/// How many suggestions the user isn't shown, by why.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeftOut {
    /// They named something from the user's PRs.
    pub named: usize,
    /// They were suggested before.
    pub repeated: usize,
    /// They were empty, or pointed at nothing in the report.
    pub unsupported: usize,
    /// They came after the first [`MAX_SUGGESTIONS`].
    pub over_limit: usize,
}

/// The answer's suggestions that can be saved, with their evidence.
fn vetted(numbers: &ReportNumbers, answer: SuggestionAnswer) -> (Vec<ReportSuggestion>, LeftOut) {
    let private = private_names(numbers);
    // What the user reads has to be all the session gets, on one line so it
    // can't pose as a part of the brief.
    let clean = |text: &str| single_line(&sanitize_issue_text(&strip_invisible(text).text));
    let mut left_out = LeftOut::default();
    let mut kept = Vec::new();
    for suggestion in answer.suggestions {
        let title = clean(&suggestion.title);
        let change = clean(&suggestion.change);
        let evidence = evidence_text(numbers, &suggestion.evidence);
        let Some(evidence) = evidence.filter(|_| !title.is_empty() && !change.is_empty()) else {
            left_out.unsupported += 1;
            continue;
        };
        if holds_a_name(&title, &private) || holds_a_name(&change, &private) {
            left_out.named += 1;
        } else if kept.len() == MAX_SUGGESTIONS {
            left_out.over_limit += 1;
        } else {
            kept.push(ReportSuggestion {
                title,
                change,
                evidence,
            });
        }
    }
    (kept, left_out)
}

fn options(report_id: Uuid, numbers: &ReportNumbers, cwd: String) -> ClaudeRunOptions {
    ClaudeRunOptions {
        kind: SUGGESTION_RUN_KIND.into(),
        target_key: format!("verification-report:{report_id}"),
        cwd,
        prompt: prompt(numbers),
        policy: RunPolicy {
            tools: Some(Vec::new()),
            restricted: true,
            model: Some("sonnet".into()),
            ..RunPolicy::default()
        },
        output: Some(OutputSpec::of::<SuggestionAnswer>()),
        finish_output: None,
        plugins: Vec::new(),
        timeout: TIMEOUT,
        meta: json!({ "reportId": report_id }),
    }
}

/// Takes the report for one run. False when it has its suggestions, or another
/// run is under way or about to start.
async fn claim_suggestions(db: &PgPool, report_id: Uuid) -> sqlx::Result<bool> {
    let claimed = sqlx::query(
        "UPDATE verification_reports \
         SET suggestion_claimed_at = now(), suggestion_run_id = NULL, suggestion_error = NULL \
         WHERE id = $1 AND suggested_at IS NULL \
           AND (suggestion_error IS NOT NULL \
                OR (suggestion_run_id IS NULL \
                    AND (suggestion_claimed_at IS NULL \
                         OR suggestion_claimed_at < now() - make_interval(mins => $2))))",
    )
    .bind(report_id)
    .bind(CLAIM_MINUTES)
    .execute(db)
    .await?;
    Ok(claimed.rows_affected() > 0)
}

/// Starts the run that writes a report's suggestions, and returns once it is
/// registered. One that can't start is recorded on the report. False when the
/// report isn't waiting for one.
pub async fn start_suggestions(
    state: &AppState,
    report_id: Uuid,
    numbers: &ReportNumbers,
    deps: RunDeps,
) -> Result<bool, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?.clone();
    if !(claim_suggestions(&db, report_id).await).map_err(|e| e.to_string())? {
        return Ok(false);
    }
    let (error, run) = match start_run(state, report_id, numbers, deps).await {
        Ok(run) => (None, Some(run)),
        Err(e) => (Some(e), None),
    };
    sqlx::query(
        "UPDATE verification_reports SET suggestion_run_id = $2, suggestion_error = $3 \
         WHERE id = $1",
    )
    .bind(report_id)
    .bind(run.as_ref().map(|(handle, _)| handle.id))
    .bind(error)
    .execute(&db)
    .await
    .map_err(|e| e.to_string())?;
    if let Some((handle, folder)) = run {
        tokio::spawn(async move {
            let _ = handle.done.await;
            drop(folder);
            if let Err(e) = settle_suggestions(&db, report_id).await {
                tracing::warn!("[reflect] couldn't save suggestions: {e}");
            }
        });
    }
    Ok(true)
}

async fn start_run(
    state: &AppState,
    report_id: Uuid,
    numbers: &ReportNumbers,
    deps: RunDeps,
) -> Result<(ClaudeRunHandle, tempfile::TempDir), String> {
    // The run reads nothing, so it gets an empty folder to work in.
    let folder = tempfile::tempdir().map_err(|e| e.to_string())?;
    let cwd = std::fs::canonicalize(folder.path()).map_err(|e| e.to_string())?;
    let options = options(report_id, numbers, cwd.to_string_lossy().into_owned());
    let handle = start_claude_run(state, options, deps).await?;
    Ok((handle, folder))
}

#[derive(sqlx::FromRow)]
struct SuggestionRun {
    numbers: Json<ReportNumbers>,
    suggested_at: Option<Timestamp>,
    suggestion_run_id: Option<Uuid>,
    suggestion_error: Option<String>,
    suggestions_left_out: Option<Json<LeftOut>>,
    /// Claimed lately, so a run that isn't there yet is about to be.
    is_claimed: bool,
    status: Option<String>,
    result: Option<Value>,
    error: Option<String>,
    cost_usd: Option<f64>,
}

async fn run_of_report(
    db: impl sqlx::PgExecutor<'_>,
    report_id: Uuid,
) -> sqlx::Result<SuggestionRun> {
    sqlx::query_as(
        "SELECT r.numbers, r.suggested_at, r.suggestion_run_id, r.suggestion_error, \
                r.suggestions_left_out, a.status, a.result, a.error, a.cost_usd, \
                coalesce(r.suggestion_claimed_at >= now() - make_interval(mins => $2), false) \
                  AS is_claimed \
         FROM verification_reports r LEFT JOIN agent_runs a ON a.id = r.suggestion_run_id \
         WHERE r.id = $1",
    )
    .bind(report_id)
    .bind(CLAIM_MINUTES)
    .fetch_one(db)
    .await
}

/// Saves what the report's run answered, once it has ended. Also done when the
/// report is read, since the server may have stopped before the run did.
pub async fn settle_suggestions(db: &PgPool, report_id: Uuid) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    let locked = sqlx::query("SELECT 1 FROM verification_reports WHERE id = $1 FOR UPDATE")
        .bind(report_id)
        .fetch_optional(&mut *tx)
        .await?;
    if locked.is_none() {
        return Ok(());
    }
    let run = run_of_report(&mut *tx, report_id).await?;
    let is_running = run.status.as_deref() == Some("running");
    let is_settled = run.suggested_at.is_some() || run.suggestion_error.is_some();
    if run.suggestion_run_id.is_none() || is_running || is_settled {
        return Ok(());
    }
    let answer = match (run.status.as_deref(), run.result) {
        (Some("succeeded"), Some(result)) => {
            serde_json::from_value::<SuggestionAnswer>(result).map_err(|e| e.to_string())
        }
        _ => Err(run.error.unwrap_or_else(|| "the run was stopped".into())),
    };
    let (error, left_out) = match answer {
        Ok(answer) => {
            let (kept, mut left_out) = vetted(&run.numbers, answer);
            left_out.repeated = save_report_suggestions(&mut tx, report_id, kept).await?;
            (None, Some(Json(left_out)))
        }
        Err(e) => (Some(e), None),
    };
    sqlx::query(
        "UPDATE verification_reports \
         SET suggestion_error = $2, suggestions_left_out = $3, \
             suggested_at = CASE WHEN $2 IS NULL THEN now() END \
         WHERE id = $1",
    )
    .bind(report_id)
    .bind(error)
    .bind(left_out)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SuggestionState {
    /// Too little to go on, so nothing was asked.
    TooFewAnswers,
    Running,
    /// Not started, or it ended without an answer; the user can try again.
    Failed,
    Done,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionView {
    pub id: Uuid,
    pub title: String,
    pub change: String,
    pub evidence: Option<String>,
    /// Whether the user sent it to a workspace.
    pub started: bool,
    pub workspace_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportSuggestions {
    pub state: SuggestionState,
    pub error: Option<String>,
    pub left_out: LeftOut,
    /// What the run cost, for information.
    pub cost_usd: Option<f64>,
    pub items: Vec<SuggestionView>,
}

pub async fn get_suggestions(db: &PgPool, report_id: Uuid) -> sqlx::Result<ReportSuggestions> {
    settle_suggestions(db, report_id).await?;
    let run = run_of_report(db, report_id).await?;
    let is_running = match run.suggestion_run_id {
        Some(_) => run.status.as_deref() == Some("running"),
        None => run.is_claimed,
    };
    let state = if run.suggested_at.is_some() {
        SuggestionState::Done
    } else if !run.numbers.is_enough_for_suggestions() {
        SuggestionState::TooFewAnswers
    } else if run.suggestion_error.is_none() && is_running {
        SuggestionState::Running
    } else {
        SuggestionState::Failed
    };
    let items = list_report_suggestions(db, report_id)
        .await?
        .into_iter()
        .map(|s| SuggestionView {
            id: s.id,
            title: s.title,
            change: s.reason,
            evidence: s.evidence,
            started: s.status == SuggestionStatus::Accepted,
            workspace_id: s.workspace_id,
        })
        .collect();
    Ok(ReportSuggestions {
        state,
        error: run.suggestion_error,
        left_out: run
            .suggestions_left_out
            .map(|Json(l)| l)
            .unwrap_or_default(),
        cost_usd: run.cost_usd,
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::super::missed::{MissedComment, ReviewerComment};
    use super::super::numbers::{Agreement, CheckTally, ReportItem, ReportPr, WrittenReason};
    use super::*;

    fn pr(owner: &str, repo: &str) -> ReportPr {
        ReportPr {
            label: format!("{owner}/{repo}#7"),
            target: AttentionNavTarget::Pr {
                owner: owner.into(),
                repo: repo.into(),
                number: 7,
            },
        }
    }

    fn item(pr: &str, path: &str, outcome: Outcome) -> ReportItem {
        ReportItem {
            section: "bugs".into(),
            title: "Retry drops the last item".into(),
            path: Some(path.into()),
            line: Some(4),
            pr: pr.into(),
            outcome,
        }
    }

    fn numbers() -> ReportNumbers {
        ReportNumbers {
            prs: vec![pr("acme", "billing-api"), pr("bennettaur", "yarvis")],
            cost_usd: 1.0,
            checks: vec![CheckTally {
                section: "bugs".into(),
                label: "Bugs".into(),
                rejected: 2,
                ignored: 1,
                ..CheckTally::default()
            }],
            silent_checks: Vec::new(),
            failed_checks: Vec::new(),
            items: vec![
                item("acme/billing-api#7", "app/LedgerSync.rb", Outcome::Rejected),
                item("acme/billing-api#7", "app/index.ts", Outcome::Rejected),
                item(
                    "bennettaur/yarvis#7",
                    "src/ReviewPanel.tsx",
                    Outcome::Ignored,
                ),
            ],
            agreement: vec![Agreement {
                label: "Risk level".into(),
                answered: 5,
                agreed: 2,
                percent: None,
                too_high: 3,
                too_low: 0,
            }],
            reasons: vec![WrittenReason {
                check: "Bugs".into(),
                pr: "acme/billing-api#7".into(),
                title: "Retry drops the last item".into(),
                reason: "The queue already retries".into(),
            }],
            missed: vec![MissedComment {
                pr: "acme/billing-api#7".into(),
                path: "app/TaxTable.rb".into(),
                line: Some(9),
                comment: "round_half_even is wrong for refunds".into(),
            }],
            own_prs: vec![pr("globex", "pay-desk")],
            reviewers_found: vec![ReviewerComment {
                pr: "globex/pay-desk#7".into(),
                author: "hubot".into(),
                path: "app/PayStub.rb".into(),
                line: Some(3),
                comment: "net_to_gross drops the cents".into(),
            }],
            comments_unread: Vec::new(),
            accounts_unread: Vec::new(),
        }
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    fn vet(
        numbers: &ReportNumbers,
        title: &str,
        change: &str,
        evidence: &[&str],
    ) -> (Vec<ReportSuggestion>, LeftOut) {
        let answer = SuggestionAnswer {
            suggestions: vec![SuggestedChange {
                title: title.into(),
                change: change.into(),
                evidence: ids(evidence),
            }],
        };
        vetted(numbers, answer)
    }

    fn is_kept(numbers: &ReportNumbers, change: &str) -> bool {
        let (kept, left_out) = vet(numbers, "Ask less", change, &["p0"]);
        assert_eq!(left_out.named, 1 - kept.len(), "{change}");
        kept.len() == 1
    }

    #[test]
    fn the_run_has_no_tools_and_isnt_told_where_a_problem_was() {
        let options = options(Uuid::nil(), &numbers(), "/tmp".into());
        assert_eq!(options.policy.tools, Some(Vec::new()));
        assert!(options.prompt.contains("Retry drops the last item"));
        assert!(options.prompt.contains("is wrong for refunds"));
        assert!(options.prompt.contains("drops the cents"));
        for name in [
            "acme",
            "billing",
            "LedgerSync",
            "TaxTable",
            "globex",
            "pay-desk",
            "hubot",
            "PayStub",
        ] {
            assert!(!options.prompt.contains(name), "{name}");
        }
    }

    #[test]
    fn evidence_is_counted_from_the_entries_it_names() {
        let text = |list: &[&str]| evidence_text(&numbers(), &ids(list));
        assert_eq!(
            text(&["p0", "p1", "p2", "p0", "j0", "r0"]).as_deref(),
            Some(
                "Bugs: 1 ignored, 2 rejected; on 2 PRs; agreed with the risk level 2 of 5 times; \
                 1 reason you wrote"
            )
        );
        assert_eq!(
            text(&["m0"]).as_deref(),
            Some("1 comment where nothing was shown; on 1 PR")
        );
        assert_eq!(
            text(&["o0"]).as_deref(),
            Some("1 reviewer comment where nothing was shown; on 1 PR")
        );
        for unknown in [
            &["m1"] as &[&str],
            &["o1"],
            &[],
            &["p0", "p9"],
            &["x1"],
            &["é"],
            &["p01"],
            &["p+1"],
        ] {
            assert_eq!(text(unknown), None, "{unknown:?}");
        }
        // A judgement with no answers isn't sent, so it supports nothing.
        let mut numbers = numbers();
        numbers.agreement[0].answered = 0;
        assert_eq!(evidence_text(&numbers, &ids(&["j0"])), None);
    }

    #[test]
    fn a_suggestion_naming_something_from_the_prs_is_dropped() {
        for change in [
            "Skip retries at Acme.",
            "Skip retries in the billing API.",
            "Skip retries in BillingAPI.",
            "Skip retries in billing_api's queue.",
            "Skip retries in app/index.ts.",
            "Skip retries in index.ts.",
            "Skip retries in LedgerSync.",
            "Skip retries in ledger_sync.",
            "Skip retries in the ledger sync.",
            "Check the tax table.",
            "Check RoundHalfEven.",
            "Check the pay desk.",
            "Check the pay stub.",
            "Check NetToGross.",
            "Do what Hubot does.",
        ] {
            assert!(!is_kept(&numbers(), change), "{change}");
        }
        for change in [
            "Skip retries a queue already handles, by index.",
            "Show fewer in Yarvis's ReviewPanel.",
            // Whole words only.
            "Skip retries in the ledger synchronisation.",
        ] {
            assert!(is_kept(&numbers(), change), "{change}");
        }
    }

    #[test]
    fn a_name_with_tag_characters_in_it_is_still_found() {
        let numbers = numbers();
        assert!(!is_kept(&numbers, "Skip retries at Ac\u{E0041}me."));
        let (kept, _) = vet(&numbers, "Ask\u{E0041} less", "Skip\n\n## retries", &["p0"]);
        assert_eq!(kept[0].title, "Ask less");
        assert_eq!(kept[0].change, "Skip ## retries");
    }

    #[test]
    fn a_folder_named_with_several_words_is_private_and_a_plain_one_isnt() {
        let mut numbers = numbers();
        numbers.items[0].path = Some("packages/tax-engine/PayRun/main.go".into());
        assert!(!is_kept(&numbers, "Skip retries in the tax engine."));
        assert!(!is_kept(&numbers, "Skip retries in pay_run."));
        assert!(is_kept(&numbers, "Skip retries in packages."));
    }

    #[test]
    fn a_name_from_code_in_a_title_or_a_reason_is_private() {
        let mut numbers = numbers();
        numbers.items[0].title = "ChargeCard retries on GitHub's timeout".into();
        numbers.reasons[0].reason = "post_ledger checks it, as in all our PRs".into();
        // From a PR on Yarvis, which is public.
        numbers.items[2].title = "FileDiff jumps".into();
        assert!(!is_kept(&numbers, "Know that charge card retries."));
        assert!(!is_kept(&numbers, "Know what PostLedger does."));
        assert!(is_kept(
            &numbers,
            "Read GitHub's timeout on all PRs, and the ledger and FileDiff."
        ));
    }

    #[test]
    fn a_comments_link_login_repo_and_path_reach_neither_the_model_nor_a_suggestion() {
        let mut numbers = numbers();
        numbers.missed[0].comment = "@octo-cat see https://tracker.example/PayDesk/12, \
            tax-engine rounds this in lib/pay_run.rb"
            .into();
        let prompt = prompt(&numbers);
        for name in ["octo-cat", "tracker.example", "PayDesk", "pay_run"] {
            assert!(!prompt.contains(name), "{name}");
        }
        for change in [
            "Ask octo-cat.",
            "Know what PayDesk does.",
            "Read tracker.example.",
            "Skip rounding in the tax engine.",
            "Skip rounding in PayRun.",
        ] {
            assert!(!is_kept(&numbers, change), "{change}");
        }
    }

    #[test]
    fn a_comments_code_block_is_left_out_and_holds_nothing_back() {
        let mut numbers = numbers();
        numbers.missed[0].comment = "Try this\n```ts\nerrorHandling(ledgerSync)\n```".into();
        assert!(!prompt(&numbers).contains("errorHandling"));
        assert!(is_kept(&numbers, "Look for missing error handling."));
        numbers.missed[0].comment = "```ts\nerrorHandling()\n```".into();
        assert_eq!(
            evidence_text(&numbers, &ids(&["m0"])),
            None,
            "nothing was sent"
        );
    }

    #[test]
    fn an_owners_first_word_is_private_unless_it_is_common() {
        let owned_by = |owner: &str| {
            let mut numbers = numbers();
            numbers.prs = vec![pr(owner, "billing-api")];
            numbers
        };
        assert!(!is_kept(
            &owned_by("initech-labs"),
            "Skip what Initech does."
        ));
        assert!(!is_kept(
            &owned_by("InitechLabs"),
            "Skip what Initech does."
        ));
        assert!(is_kept(
            &owned_by("open-ledgers"),
            "Leave open questions out."
        ));
        assert!(!is_kept(
            &owned_by("open-ledgers"),
            "Skip what OpenLedgers does."
        ));
    }

    #[test]
    fn counts_what_it_leaves_out_by_why() {
        let change = |change: &str, evidence: &[&str]| SuggestedChange {
            title: "Ask less".into(),
            change: change.into(),
            evidence: ids(evidence),
        };
        let mut suggestions = vec![
            change("Skip retries at Acme.", &["p0"]),
            change("Skip retries.", &[]),
            change(" ", &["p0"]),
        ];
        suggestions.extend(vec![change("Skip retries.", &["p0"]); MAX_SUGGESTIONS + 1]);
        let (kept, left_out) = vetted(&numbers(), SuggestionAnswer { suggestions });
        assert_eq!(kept.len(), MAX_SUGGESTIONS);
        let expected = LeftOut {
            named: 1,
            repeated: 0,
            unsupported: 2,
            over_limit: 1,
        };
        assert_eq!(left_out, expected);
    }

    #[test]
    fn a_review_bots_markup_holds_back_no_ordinary_words() {
        let mut numbers = numbers();
        numbers.reviewers_found[0].comment = "<details><summary>Fix and/or test</summary>\n\
            See <a href=\"https://bot.example/x\">a guide</a>. N/A</details><!-- secret -->"
            .into();
        assert!(!prompt(&numbers).contains("secret"));
        assert!(is_kept(
            &numbers,
            "Give a summary and details, or show a false alarm once."
        ));
    }

    #[test]
    fn a_pr_with_many_long_comments_sends_only_some_of_them_cut_short() {
        let mut numbers = numbers();
        numbers.reviewers_found[0].comment = "word ".repeat(1000);
        let one = numbers.reviewers_found[0].clone();
        numbers.reviewers_found = vec![one; MAX_COMMENTS_PER_PR + 5];
        let material = material(&numbers);
        let sent = material["reviewersCommentsWithNoProblemShown"]
            .as_array()
            .unwrap();
        assert_eq!(sent.len(), MAX_COMMENTS_PER_PR);
        let text = sent[0]["comment"].as_str().unwrap();
        assert!(text.chars().count() <= COMMENT_CHARS + 1);
    }
}
