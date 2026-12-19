//! Factory lines: named profiles that decide which repos a queued ticket may
//! build in, which harness builds it and how many build at once.
//!
//! A line decides what runs unattended, so the core owns them like
//! `allowedSlashCommands`: they are written only through the admin
//! `set_factory_lines` core command, never through a feature route or an
//! agent tool. That keeps the assistant and the factory's own sessions from
//! changing what the factory may run.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// The most lines Settings keeps. Each is a queue the user tends by hand.
pub const MAX_LINES: usize = 32;

/// The highest `inFlight.limit` a line takes. Each build is a workspace and
/// an agent session, so a typo like 100 shouldn't allow that many.
pub const MAX_LINE_IN_FLIGHT: u32 = 8;

/// The most a `warn` line builds at once, however far past its limit. The
/// same as the highest limit, so `warn` never allows more than `hold` could.
pub const WARN_MAX_IN_FLIGHT: u32 = MAX_LINE_IN_FLIGHT;

/// The most builds running at once across every line, to protect the machine.
pub const MAX_FACTORY_IN_FLIGHT: u32 = 16;

/// The most question rounds a line lets refine ask. Each one waits on the
/// user, so a line that needs more is better refined by hand.
pub const MAX_QUESTION_ROUNDS: u32 = 10;

/// The most rounds the criteria checker may send criteria back to the
/// planner before the user decides. Each round is a checker run and a refine.
pub const MAX_CRITERIA_REVIEW_ROUNDS: u32 = 5;

/// The most times the PR reviewer may send a PR back to the builder before
/// the user decides. Each round is a builder turn and a review run.
pub const MAX_FIX_ROUNDS: u32 = 5;

const MAX_ID_CHARS: usize = 40;
const MAX_NAME_CHARS: usize = 80;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinePriority {
    Low,
    Normal,
    High,
    Urgent,
}

impl LinePriority {
    /// The run priority a ticket queued on this line gets. Normal is 0, the
    /// priority a run had before lines existed.
    pub fn run_priority(self) -> i32 {
        match self {
            Self::Low => -1,
            Self::Normal => 0,
            Self::High => 1,
            Self::Urgent => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineMerge {
    /// The user merges every PR the line produces.
    Ask,
    /// Merge once the repo's gates pass. Refused on save until the factory
    /// can check those gates.
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InFlightMode {
    /// A queued run waits while the line already has `limit` building.
    Hold,
    /// A queued run starts anyway; the Factory page shows the line over its
    /// limit.
    Warn,
}

/// What happens when refine finds a ticket too vague to build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnVague {
    /// The run fails with the planner's reason.
    #[default]
    Stop,
    /// The run waits for the user to fill the gap.
    Ask,
}

/// Run gate A: whether the user approves the criteria before the build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GateMode {
    /// The build starts once the criteria are written and reviewed.
    #[default]
    Auto,
    /// The run waits for the user to approve the criteria.
    Ask,
}

/// Whether the criteria checker reviews refine's criteria.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CriteriaReviewMode {
    #[default]
    On,
    Skip,
}

/// Questions refine may ask when a line doesn't say.
pub const DEFAULT_MAX_QUESTION_ROUNDS: u32 = 3;
/// Times the criteria checker may send the criteria back when a line doesn't
/// say.
pub const DEFAULT_CRITERIA_REVIEW_ROUNDS: u32 = 2;
/// Times the PR reviewer may send the PR back for a fix when a line doesn't
/// say.
pub const DEFAULT_FIX_ROUNDS: u32 = 2;

fn default_max_question_rounds() -> u32 {
    DEFAULT_MAX_QUESTION_ROUNDS
}

fn default_criteria_review_rounds() -> u32 {
    DEFAULT_CRITERIA_REVIEW_ROUNDS
}

fn default_fix_rounds() -> u32 {
    DEFAULT_FIX_ROUNDS
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InFlight {
    pub limit: u32,
    pub mode: InFlightMode,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryLine {
    /// Lower-case letters, digits and dashes. Runs record it, so renaming a
    /// line keeps its runs.
    pub id: String,
    pub name: String,
    pub priority: LinePriority,
    /// Registered repo ids. Whether each still exists is checked against the
    /// database by the factory before a save (`features::factory::lines`).
    pub repos: Vec<Uuid>,
    /// The harness its builder sessions start with.
    pub harness: String,
    pub merge: LineMerge,
    pub in_flight: InFlight,
    /// How many questions refine may ask the user before it has to write
    /// criteria from what it has. The fields below default, so lines saved
    /// before refine existed still parse.
    #[serde(default = "default_max_question_rounds")]
    pub max_question_rounds: u32,
    #[serde(default)]
    pub on_vague: OnVague,
    #[serde(default, rename = "gateA")]
    pub gate_a: GateMode,
    #[serde(default)]
    pub criteria_review: CriteriaReviewMode,
    /// How many times the checker may send the criteria back to the planner.
    /// Past that, the user decides at gate A whatever `gate_a` says.
    #[serde(default = "default_criteria_review_rounds")]
    pub criteria_review_rounds: u32,
    /// How many times the PR reviewer may send the PR back to the builder.
    /// Past that, the user decides. 0 sends the first fix verdict to them.
    #[serde(default = "default_fix_rounds")]
    pub fix_rounds: u32,
}

/// Parses `factoryLines` one entry at a time, dropping any that doesn't fit,
/// for the same reason as [`crate::harness::deserialize_lenient`]: one bad
/// entry in a hand-edited file must not fail the whole settings parse.
pub fn deserialize_lenient<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<FactoryLine>>, D::Error> {
    let raw = Option::<Value>::deserialize(deserializer)?;
    let Some(Value::Array(entries)) = raw else {
        return Ok(None);
    };
    Ok(Some(
        entries
            .into_iter()
            .filter_map(|entry| serde_json::from_value(entry).ok())
            .take(MAX_LINES)
            .collect(),
    ))
}

pub fn is_valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    id.len() <= MAX_ID_CHARS
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Checks what can be checked without the database or the harness list, and
/// trims each name. The error names the line, for the user to fix.
pub fn validate_shape(lines: &mut [FactoryLine]) -> Result<(), String> {
    if lines.len() > MAX_LINES {
        return Err(format!("at most {MAX_LINES} factory lines"));
    }
    let mut seen: Vec<&str> = Vec::new();
    for line in lines.iter_mut() {
        line.name = line.name.trim().to_string();
        line.harness = line.harness.trim().to_string();
    }
    for line in lines.iter() {
        if !is_valid_id(&line.id) {
            return Err(format!(
                "\"{}\" isn't a line id: use lower-case letters, digits and dashes",
                line.id
            ));
        }
        if seen.contains(&line.id.as_str()) {
            return Err(format!("two lines share the id \"{}\"", line.id));
        }
        seen.push(&line.id);
        if line.name.is_empty() {
            return Err(format!("line \"{}\" needs a name", line.id));
        }
        if line.name.chars().count() > MAX_NAME_CHARS || line.name.chars().any(char::is_control) {
            return Err(format!(
                "line \"{}\"'s name must be one line of at most {MAX_NAME_CHARS} characters",
                line.id
            ));
        }
        if line.repos.is_empty() {
            return Err(format!("line \"{}\" needs at least one repo", line.id));
        }
        if !crate::harness::is_valid_id(&line.harness) {
            return Err(format!(
                "line \"{}\" names \"{}\", which isn't a harness id",
                line.id, line.harness
            ));
        }
        if line.merge == LineMerge::Auto {
            return Err(format!(
                "line \"{}\": the factory can't merge on its own yet, so merge must be \"ask\"",
                line.id
            ));
        }
        if line.max_question_rounds > MAX_QUESTION_ROUNDS {
            return Err(format!(
                "line \"{}\": refine may ask at most {MAX_QUESTION_ROUNDS} question rounds",
                line.id
            ));
        }
        if !(1..=MAX_CRITERIA_REVIEW_ROUNDS).contains(&line.criteria_review_rounds) {
            return Err(format!(
                "line \"{}\": the criteria checker's rounds must be between 1 and \
                 {MAX_CRITERIA_REVIEW_ROUNDS}",
                line.id
            ));
        }
        if line.fix_rounds > MAX_FIX_ROUNDS {
            return Err(format!(
                "line \"{}\": the PR reviewer may send a PR back at most {MAX_FIX_ROUNDS} times",
                line.id
            ));
        }
        if !(1..=MAX_LINE_IN_FLIGHT).contains(&line.in_flight.limit) {
            return Err(format!(
                "line \"{}\": the in-flight limit must be between 1 and {MAX_LINE_IN_FLIGHT}",
                line.id
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line() -> FactoryLine {
        serde_json::from_value(json!({
            "id": "self-improve",
            "name": " Self improve ",
            "priority": "low",
            "repos": [Uuid::nil()],
            "harness": "claude",
            "merge": "ask",
            "inFlight": { "limit": 1, "mode": "hold" }
        }))
        .unwrap()
    }

    #[test]
    fn a_good_line_passes_with_its_name_trimmed() {
        let mut lines = vec![line()];
        validate_shape(&mut lines).unwrap();
        assert_eq!(lines[0].name, "Self improve");
    }

    #[test]
    fn refuses_what_the_engine_cannot_honour() {
        type Edit = Box<dyn Fn(&mut FactoryLine)>;
        let cases: Vec<(&str, Edit)> = vec![
            (
                "isn't a line id",
                Box::new(|l| l.id = "Self Improve".into()),
            ),
            ("needs a name", Box::new(|l| l.name = "  ".into())),
            ("at least one repo", Box::new(|l| l.repos.clear())),
            ("isn't a harness id", Box::new(|l| l.harness = "a b".into())),
            ("merge must be", Box::new(|l| l.merge = LineMerge::Auto)),
            ("between 1 and 8", Box::new(|l| l.in_flight.limit = 9)),
            ("between 1 and 8", Box::new(|l| l.in_flight.limit = 0)),
            (
                "at most 10 question rounds",
                Box::new(|l| l.max_question_rounds = 11),
            ),
            (
                "rounds must be between 1 and 5",
                Box::new(|l| l.criteria_review_rounds = 0),
            ),
            (
                "rounds must be between 1 and 5",
                Box::new(|l| l.criteria_review_rounds = 6),
            ),
            (
                "send a PR back at most 5 times",
                Box::new(|l| l.fix_rounds = 6),
            ),
        ];
        for (message, edit) in cases {
            let mut bad = line();
            edit(&mut bad);
            let error = validate_shape(&mut [bad]).unwrap_err();
            assert!(error.contains(message), "{error}");
        }
    }

    #[test]
    fn a_line_saved_before_refine_gets_the_refine_defaults() {
        let line = line();
        assert_eq!(line.max_question_rounds, 3);
        assert_eq!(line.on_vague, OnVague::Stop);
        assert_eq!(line.gate_a, GateMode::Auto);
        assert_eq!(line.criteria_review, CriteriaReviewMode::On);
        assert_eq!(line.criteria_review_rounds, 2);
        let saved = serde_json::to_value(&line).unwrap();
        assert_eq!(saved["criteriaReview"], "on");
        assert_eq!(saved["criteriaReviewRounds"], 2);
        assert_eq!(line.fix_rounds, 2);
        assert_eq!(saved["fixRounds"], 2);
        assert_eq!(saved["gateA"], "auto");
        assert_eq!(saved["onVague"], "stop");
        assert_eq!(saved["maxQuestionRounds"], 3);
    }

    #[test]
    fn refuses_two_lines_with_one_id() {
        let error = validate_shape(&mut [line(), line()]).unwrap_err();
        assert!(error.contains("share the id"), "{error}");
    }

    #[test]
    fn a_bad_stored_entry_is_dropped_rather_than_failing_the_rest() {
        #[derive(Deserialize)]
        struct Doc {
            #[serde(default, deserialize_with = "deserialize_lenient")]
            lines: Option<Vec<FactoryLine>>,
        }
        let doc: Doc = serde_json::from_value(json!({
            "lines": [serde_json::to_value(line()).unwrap(), { "id": "half" }]
        }))
        .unwrap();
        assert_eq!(doc.lines.unwrap().len(), 1);
    }
}
