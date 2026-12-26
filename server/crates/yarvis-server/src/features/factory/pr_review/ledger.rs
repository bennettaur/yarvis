//! What the PR's code does that nobody asked for. The reviewer reads the ticket
//! first, so it finds what it expects. Agents that never see the ticket or the
//! builder's words (`review_workspaces/verification/blind_side.rs`) list what
//! the code does, the reviewer ties each behaviour to a criterion or to the
//! user's words, and this works out what is left.

use serde::Serialize;
use serde_json::json;
use sqlx::PgPool;

use super::super::notes::NOTE_EVENT;
use super::super::requests::{FIX_AGAIN_OPTION, RequestPurpose};
use super::super::store::FactoryRun;
use super::reviewer::{Covered, Finding, FindingKind, PrVerdict, ReviewerAnswer, split_scope};
use crate::features::issues::service::sanitize_issue_text;
use crate::features::review_workspaces::verification::blind_side::{Seen, fenced};

/// The app's reason a person must look at a pass whose blind readers left
/// something out.
pub const NOT_ALL_CHECKED: &str = "Part of the change wasn't checked against the ticket.";

/// Fewer words than this turn up in any text, so they show nothing.
const MIN_QUOTE_WORDS: usize = 3;

/// One thing the user told the builder.
#[derive(Debug, Default, Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
pub struct Said {
    /// What the builder had asked: the builder's words, shown for context only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub builder_asked: Option<String>,
    /// An option the builder offered. The user saw it and chose it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_picked: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_wrote: Option<String>,
    pub note_for_whole_run: bool,
}

/// What the user has told a ticket's builder, oldest first: their answers to
/// its questions, what they wrote with Fix again, and the notes on its run,
/// which are for all of the run's tickets and can be older than the build.
pub async fn user_words(db: &PgPool, run: &FactoryRun) -> sqlx::Result<Vec<Said>> {
    let mut said: Vec<Said> = sqlx::query_as(
        "SELECT builder_asked, user_picked, user_wrote, note_for_whole_run FROM (
             SELECT CASE WHEN purpose IN ($2, $3) THEN body END AS builder_asked,
                    CASE WHEN purpose = $2 THEN choice END AS user_picked,
                    answer AS user_wrote, false AS note_for_whole_run, answered_at AS at
             FROM factory_requests
             WHERE ticket_id = $1 AND status = 'answered'
               AND (purpose IN ($2, $3) OR choice = $4)
             UNION ALL
             SELECT NULL, NULL, detail, true, created_at
             FROM factory_events WHERE run_id = $5 AND kind = $6
         ) words
         WHERE user_picked IS NOT NULL OR user_wrote IS NOT NULL ORDER BY at",
    )
    .bind(run.ticket.id)
    .bind(RequestPurpose::Question.as_str())
    .bind(RequestPurpose::Blocked.as_str())
    .bind(FIX_AGAIN_OPTION)
    .bind(run.id)
    .bind(NOTE_EVENT)
    .fetch_all(db)
    .await?;
    for text in said
        .iter_mut()
        .flat_map(|s| [&mut s.builder_asked, &mut s.user_picked, &mut s.user_wrote])
    {
        *text = text.as_deref().map(sanitize_issue_text);
    }
    Ok(said)
}

/// `said` for the reviewer's prompt; empty when the user said nothing.
pub fn said_prompt(said: &[Said]) -> String {
    if said.is_empty() {
        return String::new();
    }
    format!(
        "What the user told the builder since, oldest first, which counts like the ticket. \
         builderAsked is the builder's own question, there for context: it asks for nothing. \
         A note for the whole run may be about another of its tickets.\n\n{}\n\n",
        fenced("user-words", said.iter().map(|s| json!(s)))
    )
}

/// The words a quote has to come from. Nothing the builder wrote is here, the
/// PR's title and description and its own questions included, or it could
/// approve its own extras. An option it offered counts once the user picks it.
pub struct UserWords(Vec<Passage>);

impl UserWords {
    pub fn new(run: &FactoryRun, said: &[Said]) -> Self {
        let mut passages = match split_scope(run) {
            Some(scope) => {
                let (title, scope) = scope.split_once("\n\n").unwrap_or((&scope, ""));
                vec![Passage::short(title), Passage::new(scope)]
            }
            None => vec![
                Passage::short(&sanitize_issue_text(&run.source_title)),
                Passage::new(&sanitize_issue_text(&run.source_body)),
            ],
        };
        for said in said {
            passages.extend(said.user_picked.as_deref().map(Passage::short));
            passages.extend(said.user_wrote.as_deref().map(Passage::new));
        }
        Self(passages)
    }

    /// The whole sentence `quote` comes from, so what the reviewer left off,
    /// such as a "don't", is kept with it. `None` when the user didn't say it.
    fn sentence(&self, quote: &str) -> Option<String> {
        let quote: Vec<String> = quote.split_whitespace().map(plain).collect();
        let quote: Vec<&str> = quote
            .iter()
            .map(String::as_str)
            .filter(|word| !word.is_empty())
            .collect();
        self.0.iter().find_map(|passage| passage.sentence(&quote))
    }
}

struct Word {
    raw: String,
    plain: String,
    starts_sentence: bool,
}

struct Passage {
    words: Vec<Word>,
    /// A title or an option, which may be quoted whole however few its words.
    short: bool,
}

impl Passage {
    fn new(text: &str) -> Self {
        let mut words = Vec::new();
        let mut new_block = true;
        let mut ended = false;
        for line in text.lines().map(str::trim) {
            new_block |= line.is_empty() || opens_block(line);
            for raw in line.split_whitespace() {
                // A lower-case word after a full stop follows an "e.g.".
                let opens = raw
                    .chars()
                    .find(|c| c.is_alphanumeric())
                    .is_none_or(|c| !c.is_lowercase());
                words.push(Word {
                    raw: raw.into(),
                    plain: plain(raw),
                    starts_sentence: new_block || ended && opens,
                });
                new_block = false;
                ended = raw
                    .trim_end_matches(['"', '\'', '”', '’', ')', ']', '*', '_', '`'])
                    .ends_with(['.', '!', '?']);
            }
        }
        Self {
            words,
            short: false,
        }
    }

    fn short(text: &str) -> Self {
        Self {
            short: true,
            ..Self::new(text)
        }
    }

    fn sentence(&self, quote: &[&str]) -> Option<String> {
        let words = &self.words;
        let said: Vec<(usize, &str)> = words
            .iter()
            .enumerate()
            .map(|(i, word)| (i, word.plain.as_str()))
            .filter(|(_, word)| !word.is_empty())
            .collect();
        let whole = self.short && said.len() == quote.len();
        if quote.is_empty() || quote.len() < MIN_QUOTE_WORDS && !whole {
            return None;
        }
        let found = said
            .windows(quote.len())
            .find(|at| at.iter().map(|(_, word)| word).eq(quote))?;
        let (first, last) = (found[0].0, found[quote.len() - 1].0);
        let start = (0..=first).rev().find(|i| words[*i].starts_sentence);
        let end = (last + 1..words.len()).find(|i| words[*i].starts_sentence);
        let sentence: Vec<&str> = words[start.unwrap_or(0)..end.unwrap_or(words.len())]
            .iter()
            .map(|word| word.raw.as_str())
            .collect();
        Some(sentence.join(" "))
    }
}

/// Whether a line starts a heading or a list item rather than carrying on the
/// sentence before it.
fn opens_block(line: &str) -> bool {
    let after_number = line.trim_start_matches(|c: char| c.is_ascii_digit());
    ["#", "- ", "* ", "+ "].iter().any(|m| line.starts_with(m))
        || after_number.len() < line.len()
            && (after_number.starts_with(". ") || after_number.starts_with(") "))
}

/// A word without what a copied quote can get wrong: its case, the punctuation
/// around it and curly apostrophes.
fn plain(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .replace('’', "'")
        .to_lowercase()
}

/// The end of the reviewer's prompt: the behaviours it has to account for.
/// `split` when the ticket is one part of a larger one.
pub fn ledger_prompt(seen: &Seen, split: bool) -> String {
    if seen.behaviours.is_empty() {
        return "Leave covers and askedByTicket empty: there are no listed behaviours to account \
                for."
            .into();
    }
    let own_part = if split {
        " This ticket is one part of a larger one, so quote what this ticket covers, not the \
         rest of the larger one."
    } else {
        ""
    };
    let behaviours = seen.behaviours.iter().map(|(id, b)| {
        json!({
            "id": id, "behaviour": b.behaviour, "path": b.path, "line": b.line, "minor": b.minor,
        })
    });
    format!(
        "Other agents read the code without being told what it is for, and listed what the \
         change does, each behaviour under an id. Account for each one:\n\
         - Put its id in the covers of every criterion it belongs to, met or not. What a \
         criterion needs in order to work belongs to it.\n\
         - If no criterion covers it but the ticket, or what the user told the builder since, \
         does ask for it, put it in askedByTicket with the words that ask, copied exactly: at \
         least {MIN_QUOTE_WORDS} words in a row, or a whole title or picked option.{own_part}\n\
         Leave a behaviour out of both when nobody asked for it. Yarvis sends those back to the \
         builder itself, but only the ones not marked minor, so don't add a finding for them or \
         let them change your verdict. minor is the other agents' word: when nobody asked for a \
         behaviour marked minor and it isn't, answer fix with an out_of_scope finding for it. \
         The builder's words, such as a comment or the docs, don't ask for anything.\n\n{}",
        fenced("behaviours", behaviours)
    )
}

/// The reviewer's `answer` with what nobody asked for worked out: anything not
/// minor becomes a finding, and turns a pass into a fix. So does an out of
/// scope finding of the reviewer's own.
pub fn settle(mut answer: ReviewerAnswer, seen: Seen, asked: &UserWords) -> ReviewerAnswer {
    answer.ledger_notes = seen.notes();
    // Past its limit is said already.
    if seen.may_have_more && seen.left_out == 0 {
        answer
            .ledger_notes
            .push("The blind reader's list was full, so it may have left something out.".into());
    }
    let (mut covered, mut uncovered) = (Vec::new(), Vec::new());
    for (id, behaviour) in seen.behaviours {
        let criteria: Vec<u32> = answer
            .criteria_results
            .iter()
            .filter(|c| c.covers.contains(&id))
            .map(|c| c.n)
            .collect();
        let mut quotes = answer.asked_by_ticket.iter().filter(|a| a.id == id);
        let quote = if criteria.is_empty() {
            quotes.find_map(|a| asked.sentence(&a.quote))
        } else {
            None
        };
        if criteria.is_empty() && quote.is_none() {
            uncovered.push(behaviour);
        } else {
            covered.push(Covered {
                behaviour,
                criteria,
                quote,
            });
        }
    }
    let unasked = uncovered.iter().filter(|b| !b.minor).map(Finding::unasked);
    answer.findings.extend(unasked);
    answer.covered = covered;
    answer.uncovered = uncovered;
    if answer
        .findings
        .iter()
        .any(|f| f.kind == FindingKind::OutOfScope)
    {
        answer.verdict = PrVerdict::Fix;
    }
    answer
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use sqlx::types::Json;

    use super::super::super::store::TicketSummary;
    use super::*;
    use crate::features::review_workspaces::verification::answer::SeenBehaviour;

    fn seen(behaviours: &[(&str, bool)]) -> Seen {
        let behaviours = behaviours.iter().zip(1..).map(|((text, minor), i)| {
            let behaviour = SeenBehaviour {
                behaviour: (*text).into(),
                path: "src/a.rs".into(),
                line: Some(i),
                minor: *minor,
            };
            (format!("B{i}"), behaviour)
        });
        Seen {
            behaviours: behaviours.collect(),
            left_out: 0,
            may_have_more: false,
            unplaced: vec![],
        }
    }

    fn pass(covers: Value, asked: Value) -> ReviewerAnswer {
        let answer = json!({
            "verdict": "pass",
            "needsHuman": false,
            "needsHumanReason": null,
            "findings": [],
            "criteria": [{ "n": 1, "met": true, "evidence": "src/a.rs:1", "covers": covers }],
            "askedByTicket": asked,
        });
        ReviewerAnswer::checked(answer, 1).unwrap()
    }

    fn details(answer: &ReviewerAnswer) -> Vec<&str> {
        answer.findings.iter().map(|f| f.detail.as_str()).collect()
    }

    /// The ticket is "Fix the thing", "It is broken."
    fn settled(answer: ReviewerAnswer, behaviours: &[(&str, bool)]) -> ReviewerAnswer {
        let run = FactoryRun::for_tests();
        settle(answer, seen(behaviours), &UserWords::new(&run, &[]))
    }

    #[test]
    fn a_behaviour_nobody_asked_for_turns_a_pass_into_a_fix() {
        let answer = settled(
            pass(json!(["B1", "B9"]), json!([])),
            &[("Lists devices", false), ("Refuses big uploads", false)],
        );
        assert_eq!(answer.verdict, PrVerdict::Fix);
        assert_eq!(
            details(&answer),
            ["Nobody asked for this: Refuses big uploads"]
        );
        assert_eq!(answer.findings[0].location.as_deref(), Some("src/a.rs:2"));
        assert_eq!(answer.uncovered.len(), 1);
    }

    #[test]
    fn a_minor_one_is_kept_but_not_sent_back() {
        let answer = settled(pass(json!([]), json!([])), &[("Rewords a log line", true)]);
        assert_eq!(answer.verdict, PrVerdict::Pass);
        assert!(answer.findings.is_empty());
        assert_eq!(answer.uncovered.len(), 1);
    }

    #[test]
    fn only_words_the_user_wrote_ask_for_a_behaviour() {
        let quoting = |quote: &str| {
            let asked = json!([{ "id": "B1", "quote": quote }]);
            settled(pass(json!([]), asked), &[("Fixes it", false)]).verdict
        };
        assert_eq!(quoting("it IS\n broken"), PrVerdict::Pass);
        for not_said in ["It is slow", "it is broke", "is broken", " "] {
            assert_eq!(quoting(not_said), PrVerdict::Fix, "{not_said:?}");
        }
        // Two words, but the whole title.
        let mut run = FactoryRun::for_tests();
        run.source_title = "Retry uploads".into();
        let words = UserWords::new(&run, &[]);
        assert_eq!(
            words.sentence("retry uploads").as_deref(),
            Some("Retry uploads")
        );
        assert_eq!(words.sentence("uploads"), None);
    }

    #[test]
    fn what_the_user_asked_for_later_counts() {
        let run = FactoryRun::for_tests();
        let said = Said {
            builder_asked: Some("Should I add a metrics page?".into()),
            user_picked: Some("Drop it".into()),
            user_wrote: Some("Add a retry too.".into()),
            note_for_whole_run: false,
        };
        let shown = said_prompt(std::slice::from_ref(&said));
        assert!(shown.contains("Should I add a metrics page?"), "{shown}");
        let words = UserWords::new(&run, &[said]);
        let sentence = |quote: &str| words.sentence(quote);
        assert_eq!(sentence("add a retry").as_deref(), Some("Add a retry too."));
        assert_eq!(sentence("Drop it").as_deref(), Some("Drop it"));
        // The builder's own question.
        assert_eq!(sentence("add a metrics page"), None);
    }

    #[test]
    fn a_quote_is_kept_with_the_whole_sentence_it_comes_from() {
        let mut run = FactoryRun::for_tests();
        run.source_body = "Add the page. Don't, e.g. for speed,\nrefuse big uploads. Ship it.\n\
                           - Keep the old\n  upload route\n- Log each upload"
            .into();
        let words = UserWords::new(&run, &[]);
        assert_eq!(
            words.sentence("refuse big uploads").as_deref(),
            Some("Don't, e.g. for speed, refuse big uploads.")
        );
        assert_eq!(
            words.sentence("old upload route").as_deref(),
            Some("- Keep the old upload route")
        );
    }

    #[test]
    fn what_covers_a_behaviour_is_kept_with_it() {
        let asked = json!([
            { "id": "B1", "quote": "it is broken" },
            { "id": "B2", "quote": "it is broken" },
        ]);
        let answer = settled(
            pass(json!(["B1"]), asked),
            &[("Lists devices", false), ("Fixes it", false)],
        );
        let kept: Vec<_> = answer
            .covered
            .iter()
            .map(|c| {
                (
                    c.behaviour.behaviour.as_str(),
                    &c.criteria[..],
                    c.quote.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            kept,
            [
                ("Lists devices", &[1][..], None),
                ("Fixes it", &[][..], Some("It is broken."))
            ]
        );
        let stored = serde_json::to_value(&answer).unwrap();
        assert_eq!(ReviewerAnswer::stored(stored).unwrap().covered.len(), 2);
    }

    #[test]
    fn the_reviewer_can_send_back_one_marked_minor() {
        let behaviours = [("Drops the retry", true)];
        let prompt = ledger_prompt(&seen(&behaviours), false);
        assert!(prompt.contains(r#""minor":true"#), "{prompt}");
        assert!(
            prompt.contains("only the ones not marked minor"),
            "{prompt}"
        );
        let mut answer = pass(json!([]), json!([]));
        answer.findings.push(Finding {
            criterion: None,
            kind: FindingKind::OutOfScope,
            location: None,
            detail: "The retry is gone".into(),
        });
        let answer = settled(answer, &behaviours);
        assert_eq!(answer.verdict, PrVerdict::Fix);
        assert_eq!(details(&answer), ["The retry is gone"]);
    }

    #[test]
    fn what_the_readers_left_out_is_noted() {
        let notes = |seen: Seen| {
            let run = FactoryRun::for_tests();
            let answer = pass(json!([]), json!([]));
            settle(answer, seen, &UserWords::new(&run, &[])).ledger_notes
        };
        assert!(notes(seen(&[])).is_empty());
        let full = Seen {
            may_have_more: true,
            ..seen(&[])
        };
        assert_eq!(
            notes(full),
            ["The blind reader's list was full, so it may have left something out."]
        );
        let past = Seen {
            left_out: 2,
            may_have_more: true,
            unplaced: vec!["Deletes".into()],
            ..seen(&[])
        };
        assert_eq!(
            notes(past),
            [
                "The blind reader listed 2 behaviours more than there is room for.",
                "The blind reader listed 1 behaviour in files that aren't there.",
            ]
        );
    }

    #[test]
    fn a_split_ticket_is_held_to_its_own_part() {
        let mut run = FactoryRun::for_tests();
        let holds =
            |run: &FactoryRun, quote: &str| UserWords::new(run, &[]).sentence(quote).is_some();
        assert!(holds(&run, "It is broken."));
        run.ticket.number = Some(1);
        run.ticket.title = Some("The store".into());
        run.ticket.scope = Some("Keep the devices.".into());
        run.tickets = Json(["r", "r"].map(TicketSummary::for_tests).into());
        assert!(run.is_split());
        assert!(holds(&run, "Keep the devices."));
        assert!(!holds(&run, "It is broken."));
        let behaviours = [("Lists devices", false)];
        let prompt = |split| ledger_prompt(&seen(&behaviours), split);
        assert!(prompt(true).contains("quote what this ticket covers"));
        assert!(!prompt(false).contains("quote what this ticket covers"));
    }

    #[test]
    fn unasked_findings_are_added_past_the_reviewers_cap() {
        let findings: Vec<Value> = (0..20)
            .map(|i| json!({ "kind": "bug", "detail": format!("Bug {i}") }))
            .collect();
        let answer = json!({
            "verdict": "fix",
            "needsHuman": false,
            "needsHumanReason": null,
            "findings": findings,
            "criteria": [{ "n": 1, "met": true, "evidence": "" }],
        });
        let answer = ReviewerAnswer::checked(answer, 1).unwrap();
        let answer = settled(answer, &[("Refuses big uploads", false)]);
        let stored = ReviewerAnswer::stored(serde_json::to_value(&answer).unwrap()).unwrap();
        assert_eq!(stored.findings.len(), 16);
        assert_eq!(
            stored.findings[15].detail,
            "Nobody asked for this: Refuses big uploads"
        );
    }
}
