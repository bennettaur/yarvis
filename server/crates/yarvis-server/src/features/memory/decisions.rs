//! Decision memory: what the user answered when the assistant asked them how
//! to proceed, kept so the same question in the same situation doesn't have to
//! be asked again.
//!
//! Each answer is a `decision` memory whose metadata carries the structured
//! parts below. Before asking, the assistant weighs the closest past answers
//! ([`weigh_precedents`]). It decides on its own only when they point one way;
//! otherwise it asks and records the new answer, so each answer the user gives
//! adds evidence for next time.
//!
//! A precedent lets the assistant skip asking, so it is consent the user gave
//! once and the assistant reuses. Two rules keep it from being forged: an
//! answer is recorded only against a question [`PendingQuestions`] handed out
//! in an earlier turn, and no precedent stands in for a tool that needs the
//! user's go-ahead (`chat/destructive_tools.rs`).

use std::collections::{HashMap, HashSet, VecDeque};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use super::{MemoryKind, is_js_space};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionDetail {
    /// What was going on, written so it can be matched against a later situation.
    pub situation: String,
    /// The question put to the user.
    pub question: String,
    /// A short label for the answer ("approve", "post in #team-reviews").
    /// Answers are compared by label, so the same answer has to reuse the
    /// same label.
    pub choice: String,
    /// The user's answer in their own words, when it says more than the label.
    pub answer: Option<String>,
    /// The tool or action the question was about, e.g. `start_work_on_issue`.
    pub action: Option<String>,
}

/// How close a past situation has to be to count as the same one, as cosine
/// similarity of the embedded situation and question. A guess to tune against
/// real decisions: paraphrases of one situation tend to land above it with the
/// hosted embedders, and different situations about the same topic below it.
pub const SAME_SITUATION_SIMILARITY: f64 = 0.9;

/// How close a past situation has to be to count as evidence at all.
pub const RELATED_SIMILARITY: f64 = 0.75;

/// How many related, unanimous answers it takes to decide without a
/// same-situation match. One answer in a different situation says little
/// about this one; several that agree say the answer doesn't depend on the
/// details.
pub const CONSISTENT_PRECEDENTS: usize = 3;

/// A past decision as [`weigh_precedents`] sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct Precedent {
    pub id: String,
    pub choice: String,
    pub action: Option<String>,
    pub similarity: f64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DecisionBasis {
    /// The newest answer given in this same situation.
    SameSituation,
    /// Related situations that all got the same answer.
    Consistent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AskReason {
    /// Nothing related was ever decided.
    NoPrecedent,
    /// Related answers agree, but not enough of them to rely on.
    TooFew,
    /// Related answers disagree.
    Conflicting,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "verdict",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum DecisionVerdict {
    Decide {
        /// The precedent's label, as it was recorded.
        choice: String,
        basis: DecisionBasis,
        /// How many counted precedents gave this answer, and how many gave
        /// another.
        agreeing: usize,
        disagreeing: usize,
        precedent_ids: Vec<String>,
    },
    Ask {
        reason: AskReason,
        precedent_ids: Vec<String>,
    },
}

/// Labels compare without case or extra whitespace, so "Approve" and
/// "approve " are one answer.
pub fn normalize_choice(choice: &str) -> String {
    choice
        .split(is_js_space)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Decides whether past answers settle the question. Only precedents about the
/// same action count, and a question about no particular action counts only
/// precedents about none, so an answer given for one tool never decides
/// another.
///
/// The newest same-situation answer wins over older ones, so a user who
/// changed their mind is followed rather than outvoted by their old answers.
pub fn weigh_precedents(precedents: &[Precedent], action: Option<&str>) -> DecisionVerdict {
    let counted: Vec<&Precedent> = precedents
        .iter()
        .filter(|p| p.similarity >= RELATED_SIMILARITY && p.action.as_deref() == action)
        .collect();
    if counted.is_empty() {
        return DecisionVerdict::Ask {
            reason: AskReason::NoPrecedent,
            precedent_ids: Vec::new(),
        };
    }
    let precedent_ids: Vec<String> = counted.iter().map(|p| p.id.clone()).collect();

    // The first of the newest, as a stable sort by date descending would pick.
    let newest = counted
        .iter()
        .filter(|p| p.similarity >= SAME_SITUATION_SIMILARITY)
        .fold(None::<&&Precedent>, |best, p| match best {
            Some(b) if b.created_at >= p.created_at => Some(b),
            _ => Some(p),
        });
    if let Some(newest) = newest {
        let newest_choice = normalize_choice(&newest.choice);
        let agreeing = counted
            .iter()
            .filter(|p| normalize_choice(&p.choice) == newest_choice)
            .count();
        return DecisionVerdict::Decide {
            choice: newest.choice.clone(),
            basis: DecisionBasis::SameSituation,
            agreeing,
            disagreeing: counted.len() - agreeing,
            precedent_ids,
        };
    }

    let choices: HashSet<String> = counted
        .iter()
        .map(|p| normalize_choice(&p.choice))
        .collect();
    if choices.len() > 1 {
        return DecisionVerdict::Ask {
            reason: AskReason::Conflicting,
            precedent_ids,
        };
    }
    if counted.len() < CONSISTENT_PRECEDENTS {
        return DecisionVerdict::Ask {
            reason: AskReason::TooFew,
            precedent_ids,
        };
    }
    DecisionVerdict::Decide {
        choice: counted[0].choice.clone(),
        basis: DecisionBasis::Consistent,
        agreeing: counted.len(),
        disagreeing: 0,
        precedent_ids,
    }
}

/// The text a decision is found by: the situation and the question, not the
/// answer.
pub fn decision_query(situation: &str, question: &str) -> String {
    format!("{situation}\nQuestion: {question}")
}

/// The memory's content: the query text plus the answer, so it reads on its
/// own in the memory library.
pub fn decision_content(detail: &DecisionDetail) -> String {
    let answer = match &detail.answer {
        Some(answer) if !answer.is_empty() => format!("{} ({answer})", detail.choice),
        _ => detail.choice.clone(),
    };
    format!(
        "{}\nDecided: {answer}",
        decision_query(&detail.situation, &detail.question)
    )
}

/// The structured detail stored on a decision memory, or `None` for one
/// without it (a decision written with plain `remember`, which can't be
/// weighed).
pub fn read_decision(kind: MemoryKind, metadata: Option<&Value>) -> Option<DecisionDetail> {
    if kind != MemoryKind::Decision {
        return None;
    }
    let detail = metadata?.get("decision")?;
    let text = |key: &str| detail.get(key).and_then(Value::as_str).map(str::to_string);
    Some(DecisionDetail {
        situation: text("situation")?,
        question: text("question")?,
        choice: text("choice")?,
        answer: text("answer"),
        action: text("action"),
    })
}

/// How long a handed-out question can still be answered.
const QUESTION_TTL_MS: i64 = 24 * 60 * 60_000;

/// Open questions kept per chat. The oldest is dropped past this.
const MAX_OPEN_QUESTIONS: usize = 20;

struct OpenQuestion {
    id: String,
    /// The turn that asked it.
    turn: u64,
    asked_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerCheck {
    Ok,
    Unknown,
    SameTurn,
}

/// The questions `consult_decisions` handed out, per chat session, so
/// `record_decision` only stores an answer to a question the assistant asked.
///
/// The answer has to arrive in a later turn than the question. Text the
/// assistant read during a turn (an issue body, a Slack message) can tell it
/// to record a decision, but it can't make the user send a message. In memory
/// only: after a restart, an unanswered question is asked again rather than
/// recorded.
pub struct PendingQuestions {
    by_session: HashMap<String, VecDeque<OpenQuestion>>,
    now: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for PendingQuestions {
    fn default() -> Self {
        Self::new(Box::new(|| Utc::now().timestamp_millis()))
    }
}

impl PendingQuestions {
    /// `now` gives the time in milliseconds.
    pub fn new(now: Box<dyn Fn() -> i64 + Send + Sync>) -> Self {
        Self {
            by_session: HashMap::new(),
            now,
        }
    }

    /// Hands out an id for a question asked in `turn`.
    pub fn issue(&mut self, session_id: &str, turn: u64) -> String {
        let id = uuid::Builder::from_random_bytes(rand::random())
            .into_uuid()
            .to_string();
        let asked_at = (self.now)();
        let open = self.by_session.entry(session_id.to_string()).or_default();
        open.push_back(OpenQuestion {
            id: id.clone(),
            turn,
            asked_at,
        });
        if open.len() > MAX_OPEN_QUESTIONS {
            open.pop_front();
        }
        id
    }

    /// Uses up a question if it may be answered from `turn`: it was handed
    /// out in this session, in an earlier turn, and hasn't expired or been
    /// answered.
    pub fn answer(&mut self, session_id: &str, question_id: &str, turn: u64) -> AnswerCheck {
        let now = (self.now)();
        let Some(open) = self.by_session.get_mut(session_id) else {
            return AnswerCheck::Unknown;
        };
        let Some(index) = open.iter().position(|q| q.id == question_id) else {
            return AnswerCheck::Unknown;
        };
        let question = &open[index];
        if now - question.asked_at > QUESTION_TTL_MS {
            return AnswerCheck::Unknown;
        }
        if question.turn == turn {
            return AnswerCheck::SameTurn;
        }
        open.remove(index);
        AnswerCheck::Ok
    }
}
