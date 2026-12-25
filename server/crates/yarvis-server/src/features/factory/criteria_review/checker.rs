//! What the criteria checker is asked, the shape of its answer, and how that
//! answer is checked before anything acts on it.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::super::breakdown::{Breakdown, outline};
use super::super::review_run::one_line;
use super::super::store::FactoryRun;
use crate::features::agent_runs::service::spotlight;
use crate::features::issues::service::{TicketTextFence, sanitize_issue_text};

const MAX_PROBLEMS: usize = 10;
const MAX_DETAIL_CHARS: usize = 400;
const MAX_EVIDENCE_CHARS: usize = 200;
const MAX_REASON_CHARS: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewVerdict {
    Pass,
    Revise,
}

impl ReviewVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Revise => "revise",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// Something the ticket asks for that no criterion covers, or work the
    /// criteria need that no ticket of a breakdown does.
    Missing,
    /// A criterion nobody could check against the finished change, or a ticket
    /// that couldn't be built, checked and merged by itself.
    Untestable,
    ContradictsTicket,
    /// A criterion or ticket asking for more than was asked for.
    BeyondTicket,
    Other,
}

/// One thing the checker found, in its words.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    pub kind: ProblemKind,
    /// The 1-based criterion, or ticket of a breakdown, it is about; `None` for
    /// them all, or when the checker named one that doesn't exist.
    pub criterion: Option<u32>,
    /// The `owner/name` to fix it in. Only the final check of a run says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    pub detail: String,
}

/// The checker's reading of one criterion, in its words.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    /// The 1-based criterion.
    pub n: u32,
    /// Whether the criterion is right for the ticket and checkable.
    pub ok: bool,
    /// What in the ticket or the repo it rests on.
    pub evidence: String,
}

/// The checker's answer, checked and trimmed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckerAnswer {
    pub verdict: ReviewVerdict,
    /// A criterion touches something a person must approve, whatever the
    /// verdict and whatever the line says.
    pub needs_human: bool,
    pub needs_human_reason: Option<String>,
    #[serde(default)]
    pub problems: Vec<Problem>,
    /// One entry per criterion, in order.
    pub evidence: Vec<Evidence>,
}

impl CheckerAnswer {
    /// Checks an answer against how many criteria, or tickets of a breakdown,
    /// it reviewed. Problems are capped
    /// and trimmed, and a criterion number that doesn't exist is dropped. The
    /// evidence has to cover each criterion exactly once, a revise has to
    /// name a problem, and a safety flag has to say why.
    pub fn checked(value: Value, criteria: usize) -> Result<Self, String> {
        let mut answer: Self = serde_json::from_value(value)
            .map_err(|e| format!("the answer wasn't in the expected shape: {e}"))?;
        answer.problems = answer
            .problems
            .into_iter()
            .filter_map(|mut problem| {
                problem.detail = one_line(&problem.detail, MAX_DETAIL_CHARS);
                if problem.detail.is_empty() {
                    return None;
                }
                problem.criterion = problem
                    .criterion
                    .filter(|n| (1..=criteria).contains(&(*n as usize)));
                Some(problem)
            })
            .take(MAX_PROBLEMS)
            .collect();
        if answer.verdict == ReviewVerdict::Revise && answer.problems.is_empty() {
            return Err("the answer wasn't in the expected shape: a revise verdict needs at least one problem".into());
        }

        answer.needs_human_reason = answer
            .needs_human_reason
            .map(|r| one_line(&r, MAX_REASON_CHARS))
            .filter(|r| !r.is_empty());
        if answer.needs_human && answer.needs_human_reason.is_none() {
            return Err(
                "the answer wasn't in the expected shape: needsHuman needs a reason".into(),
            );
        }
        if !answer.needs_human {
            answer.needs_human_reason = None;
        }

        answer.evidence.sort_by_key(|e| e.n);
        let numbers: Vec<u32> = answer.evidence.iter().map(|e| e.n).collect();
        let expected: Vec<u32> = (1..=criteria as u32).collect();
        if numbers != expected {
            return Err(format!(
                "the answer wasn't in the expected shape: the evidence must cover criteria 1 to {criteria} once each"
            ));
        }
        for entry in &mut answer.evidence {
            entry.evidence = one_line(&entry.evidence, MAX_EVIDENCE_CHARS);
        }
        Ok(answer)
    }

    /// The checker's words for a gate it opened or passed: why it wants a
    /// person, then the problems it found. `None` when it said nothing.
    pub fn gate_notes(&self, subject: Subject) -> Option<String> {
        let mut lines = Vec::new();
        if let Some(reason) = &self.needs_human_reason {
            lines.push(format!("Needs a person: {reason}"));
        }
        lines.extend(self.problems.iter().map(|p| problem_line(p, subject)));
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
}

/// What a review is of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Subject {
    Criteria,
    Breakdown,
}

impl Subject {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Criteria => "criteria",
            Self::Breakdown => "breakdown",
        }
    }

    /// One of the numbered things reviewed, and all of them.
    pub fn nouns(self) -> (&'static str, &'static str) {
        match self {
            Self::Criteria => ("criterion", "criteria"),
            Self::Breakdown => ("ticket", "tickets"),
        }
    }
}

fn problem_line(problem: &Problem, subject: Subject) -> String {
    let (one, all) = subject.nouns();
    let about = problem
        .criterion
        .map_or_else(|| format!("the {all}"), |n| format!("{one} {n}"));
    format!("{} ({about}): {}", kind_label(problem.kind), problem.detail)
}

fn kind_label(kind: ProblemKind) -> &'static str {
    match kind {
        ProblemKind::Missing => "missing",
        ProblemKind::Untestable => "untestable",
        ProblemKind::ContradictsTicket => "contradicts the ticket",
        ProblemKind::BeyondTicket => "beyond the ticket",
        ProblemKind::Other => "other",
    }
}

pub fn answer_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["verdict", "needsHuman", "needsHumanReason", "problems", "evidence"],
        "properties": {
            "verdict": { "type": "string", "enum": ["pass", "revise"] },
            "needsHuman": { "type": "boolean" },
            "needsHumanReason": { "type": ["string", "null"], "maxLength": MAX_REASON_CHARS },
            "problems": {
                "type": "array",
                "maxItems": MAX_PROBLEMS,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["kind", "detail"],
                    "properties": {
                        "kind": {
                            "type": "string",
                            "enum": ["missing", "untestable", "contradicts_ticket", "beyond_ticket", "other"]
                        },
                        "criterion": { "type": ["integer", "null"], "minimum": 1 },
                        "detail": { "type": "string", "maxLength": MAX_DETAIL_CHARS }
                    }
                }
            },
            "evidence": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["n", "ok", "evidence"],
                    "properties": {
                        "n": { "type": "integer", "minimum": 1 },
                        "ok": { "type": "boolean" },
                        "evidence": { "type": "string", "maxLength": MAX_EVIDENCE_CHARS }
                    }
                }
            }
        }
    })
}

/// A repo the checker reads, and the folder it is in.
pub struct Checkout {
    /// `owner/name`.
    pub repo: String,
    pub path: String,
}

/// The run's criteria numbered from 1 throughout, under each repo's name when
/// it has several.
fn numbered_criteria(run: &FactoryRun) -> String {
    let mut n = 0;
    let mut lines = |criteria: &[String]| -> String {
        criteria
            .iter()
            .map(|c| {
                n += 1;
                format!("{n}. {}\n", sanitize_issue_text(c))
            })
            .collect()
    };
    if !run.has_many_tickets() {
        return lines(run.criteria());
    }
    run.plan_criteria()
        .iter()
        .map(|t| format!("{}:\n{}\n", t.repo, lines(&t.criteria)))
        .collect()
}

/// What the checker is asked. The ticket goes through the same sanitizing
/// fence the planner and the user saw it through; the criteria and the
/// planner's notes are fenced as the planner's words.
pub fn checker_prompt(
    run: &FactoryRun,
    checkouts: &[Checkout],
    checkout_note: Option<&str>,
) -> String {
    let body = if run.source_body.trim().is_empty() {
        "(no description provided)"
    } else {
        &run.source_body
    };
    let fence = TicketTextFence::new();
    let numbered = numbered_criteria(run);
    let several = run.has_many_tickets();
    let (where_it_read, code, outside) = if several {
        (
            "the repos below",
            "each repo's committed code",
            "these repos",
        )
    } else {
        (
            "the repo in the working directory",
            "the repo's committed code",
            "this repository",
        )
    };
    let repos: String = if several {
        let folders: String = checkouts
            .iter()
            .map(|c| format!("- {}: {}\n", c.repo, c.path))
            .collect();
        format!(
            "\n\nThe repos, and the folder each is in:\n{folders}\nEach repo is changed by its \
             own pull request, which has to meet the criteria listed under that repo. A \
             criterion under the wrong repo is a problem of kind other."
        )
    } else {
        String::new()
    };
    let checkout_note = checkout_note
        .map(|note| format!("\n\n{note}"))
        .unwrap_or_default();
    let notes = match run.refine_notes.as_deref() {
        Some(notes) => format!(
            "\n\n{}",
            spotlight("planner-notes", &sanitize_issue_text(notes))
        ),
        None => String::new(),
    };
    format!(
        "You are Yarvis's criteria checker. A planner read the ticket below and \
         {where_it_read}, then wrote acceptance criteria for the change. Judge whether \
         those criteria are right for the ticket. You don't build anything and you don't \
         rewrite the criteria.\n\n\
         Judge the criteria against the ticket and {code}.{repos}{checkout_note}\n\n\
         Look for:\n\
         - missing: something the ticket asks for that no criterion covers;\n\
         - untestable: a criterion nobody could check against the finished change;\n\
         - contradicts_ticket: a criterion that goes against the ticket;\n\
         - beyond_ticket: a criterion that asks for more than the ticket does;\n\
         - other: anything else that would send the build the wrong way.\n\n\
         Answer pass when the criteria are good enough to build to, even if you would word \
         them differently. Answer revise with up to {MAX_PROBLEMS} problems. Give each one the \
         number of the criterion it is about, if it is about one, and say what is wrong in at \
         most {MAX_DETAIL_CHARS} characters.\n\n\
         Set needsHuman to true, with a short needsHumanReason, when any criterion would have \
         the build touch CI or workflow files, secrets or credentials, authentication or \
         permissions, add a dependency or a network endpoint, delete or weaken a test or a \
         check, or change anything outside {outside}. Set it whatever your verdict is. \
         Otherwise set needsHuman to false and needsHumanReason to null.\n\n\
         For evidence, give one entry per criterion, numbered as below: whether it is right \
         for the ticket and checkable (ok), and in at most {MAX_EVIDENCE_CHARS} characters \
         what in the ticket or the code it rests on.\n\n\
         The ticket is {ticket}. {warning}\n\n\
         Title: {title}\n\n{body}\n\n{criteria}{notes}",
        ticket = run.plan_name(),
        warning = fence.warning(),
        title = fence.fence_text(&run.source_title),
        body = fence.fence_text(body),
        criteria = spotlight("criteria", numbered.trim_end()),
    )
}

/// What the checker is asked about a breakdown. The criteria are approved, so
/// it judges only how the work was split.
pub fn breakdown_prompt(
    run: &FactoryRun,
    breakdown: &Breakdown,
    checkouts: &[Checkout],
    checkout_note: Option<&str>,
) -> String {
    let fence = TicketTextFence::new();
    let folders: String = checkouts
        .iter()
        .map(|c| format!("- {}: {}\n", c.repo, c.path))
        .collect();
    let checkout_note = checkout_note
        .map(|note| format!("\n\n{note}"))
        .unwrap_or_default();
    let body = if run.source_body.trim().is_empty() {
        "(no description provided)"
    } else {
        &run.source_body
    };
    format!(
        "You are Yarvis's criteria checker. A planner read the ticket below, and its \
         acceptance criteria were approved. It then split the work into smaller tickets, each \
         built by a session of its own as one pull request. Judge whether the split is right. \
         You don't build anything, and you don't rewrite the split or the criteria.\n\n\
         The code is in these folders. Judge against what is committed there.\n{folders}\
         {checkout_note}\n\n\
         Tickets that don't depend on each other and share no expected path are built at the \
         same time. One that depends on others starts from a base branch where those have \
         merged. Yarvis already checked that every approved criterion is in exactly one \
         ticket.\n\n\
         Look for:\n\
         - missing: work the criteria need that no ticket does;\n\
         - untestable: a ticket that couldn't be built, pass its checks and merge by itself \
         once those it depends on have merged;\n\
         - contradicts_ticket: a split that goes against the ticket or the criteria;\n\
         - beyond_ticket: a ticket that does more than the criteria need;\n\
         - other: a dependency that isn't listed, expected paths that leave out a file the \
         ticket has to change, or anything else that would send the builds the wrong way.\n\n\
         Answer pass when the split is good enough to build from, even if you would split it \
         differently. Answer revise with up to {MAX_PROBLEMS} problems. In `criterion`, give \
         the number of the ticket a problem is about, if it is about one, and say what is \
         wrong in at most {MAX_DETAIL_CHARS} characters.\n\n\
         Set needsHuman to true, with a short needsHumanReason, when any ticket would touch \
         CI or workflow files, secrets or credentials, authentication or permissions, add a \
         dependency or a network endpoint, delete or weaken a test or a check, or change \
         anything outside these repos. Set it whatever your verdict is. Otherwise set \
         needsHuman to false and needsHumanReason to null.\n\n\
         For evidence, give one entry per ticket, numbered as below: whether it is right (ok), \
         and in at most {MAX_EVIDENCE_CHARS} characters what in the code it rests on.\n\n\
         The ticket is {ticket}. {warning}\n\n\
         Title: {title}\n\n{body}\n\n{criteria}\n\n{tickets}",
        ticket = run.plan_name(),
        warning = fence.warning(),
        title = fence.fence_text(&run.source_title),
        body = fence.fence_text(body),
        criteria = spotlight("criteria", numbered_criteria(run).trim_end()),
        tickets = spotlight("tickets", &sanitize_issue_text(&outline(breakdown))),
    )
}

/// The checker's problems for the planner's prompt, fenced and labelled as
/// the checker's words.
pub fn fenced_problems(problems: &[Problem], subject: Subject) -> String {
    let listed: Vec<String> = problems.iter().map(|p| problem_line(p, subject)).collect();
    spotlight("criteria-checker", &listed.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::super::super::store::TicketSummary;
    use super::*;

    fn evidence(count: u32) -> Vec<Value> {
        (1..=count)
            .map(|n| json!({ "n": n, "ok": true, "evidence": format!("ticket line {n}") }))
            .collect()
    }

    fn answer(verdict: &str, problems: Value, criteria: u32) -> Value {
        json!({
            "verdict": verdict,
            "needsHuman": false,
            "needsHumanReason": null,
            "problems": problems,
            "evidence": evidence(criteria),
        })
    }

    #[test]
    fn a_shaped_plan_s_other_repos_arent_missing_criteria() {
        let mut run = FactoryRun::for_tests();
        assert!(!checker_prompt(&run, &[], None).contains("other repos"));
        run.shaping_run_id = Some(uuid::Uuid::nil());
        assert!(
            checker_prompt(&run, &[], None).contains("other repos' parts are built separately")
        );
    }

    #[test]
    fn several_repos_criteria_are_numbered_through_under_each_repo() {
        let mut run = FactoryRun::for_tests();
        run.tickets.0 = ["widget", "gadget"].map(TicketSummary::for_tests).into();
        let checkouts = ["widget", "gadget"].map(|repo| Checkout {
            repo: format!("o/{repo}"),
            path: format!("/plan/{repo}"),
        });
        let prompt = checker_prompt(&run, &checkouts, None);
        assert!(prompt.contains("- o/gadget: /plan/gadget"), "{prompt}");
        assert!(
            prompt.contains("o/widget:\n1. widget works\n\no/gadget:\n2. gadget works"),
            "{prompt}"
        );
    }

    #[test]
    fn an_answer_is_trimmed_to_what_the_criteria_can_carry() {
        let long = "x".repeat(500);
        let answer = CheckerAnswer::checked(
            answer(
                "revise",
                json!([
                    { "kind": "missing", "criterion": null, "detail": "  The empty\nstate  " },
                    { "kind": "untestable", "criterion": 9, "detail": long },
                    { "kind": "other", "criterion": 2, "detail": "   " },
                ]),
                2,
            ),
            2,
        )
        .unwrap();
        assert_eq!(answer.problems.len(), 2);
        assert_eq!(answer.problems[0].detail, "The empty state");
        assert_eq!(answer.problems[1].criterion, None);
        assert_eq!(answer.problems[1].detail.chars().count(), MAX_DETAIL_CHARS);
    }

    #[test]
    fn a_revise_needs_a_problem_and_a_pass_needs_none() {
        let error = CheckerAnswer::checked(answer("revise", json!([]), 1), 1).unwrap_err();
        assert!(error.contains("at least one problem"), "{error}");
        let pass = CheckerAnswer::checked(answer("pass", json!([]), 1), 1).unwrap();
        assert_eq!(pass.verdict, ReviewVerdict::Pass);
        let too_many: Vec<Value> = (0..12)
            .map(|i| json!({ "kind": "other", "detail": format!("p{i}") }))
            .collect();
        let capped = CheckerAnswer::checked(answer("revise", json!(too_many), 1), 1).unwrap();
        assert_eq!(capped.problems.len(), MAX_PROBLEMS);
    }

    #[test]
    fn the_evidence_covers_each_criterion_once() {
        let mut short = answer("pass", json!([]), 2);
        assert!(CheckerAnswer::checked(short.clone(), 3).is_err());
        short["evidence"] = json!([
            { "n": 2, "ok": true, "evidence": "b" },
            { "n": 1, "ok": false, "evidence": "  a\n" },
        ]);
        let checked = CheckerAnswer::checked(short.clone(), 2).unwrap();
        assert_eq!(checked.evidence[0].n, 1);
        assert_eq!(checked.evidence[0].evidence, "a");
        short["evidence"] = json!([
            { "n": 1, "ok": true, "evidence": "a" },
            { "n": 1, "ok": true, "evidence": "a" },
        ]);
        assert!(CheckerAnswer::checked(short, 2).is_err());
    }

    #[test]
    fn a_safety_flag_needs_a_reason() {
        let mut flagged = answer("pass", json!([]), 1);
        flagged["needsHuman"] = json!(true);
        assert!(CheckerAnswer::checked(flagged.clone(), 1).is_err());
        flagged["needsHumanReason"] = json!("Criterion 1 edits .github/workflows");
        let checked = CheckerAnswer::checked(flagged, 1).unwrap();
        assert_eq!(
            checked.gate_notes(Subject::Criteria).as_deref(),
            Some("Needs a person: Criterion 1 edits .github/workflows")
        );
    }
}
