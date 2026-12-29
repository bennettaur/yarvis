//! The shape each section's agent answers in, and the limits the server holds
//! that answer to. Limits reach the model as descriptions, never as
//! `maxLength`/`maxItems`: Claude Code rejects structured output that breaks a
//! JSON Schema bound, and a model told its answer is too long can refuse to
//! shorten it and finish with no structured output at all. What the model
//! writes past a limit is cut off here instead.
//!
//! Each type deserializes an answer (a part's, or the combined one) and
//! serializes what the report keeps. Optional fields accept `null` as often as
//! a missing key, since models write either for "none".

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize};

use crate::features::review_workspaces::agent_context::{clip, positive_int};
use crate::features::verify::impact::{ChangeKind, Evidence, Reach};

/// Titles and details: a finding's are asked for at most 10 and 25 words, so these only cut what overran.
pub const TITLE_CHARS: usize = 100;
pub const DETAIL_CHARS: usize = 280;
/// A fix is posted on the PR as written, so it gets room for the words asked (40 at most, for a risk change) rather than being cut.
pub const FIX_CHARS: usize = 360;
/// The cited line a finding keeps; a longer one is cut.
pub const QUOTE_CHARS: usize = 200;

/// Most findings a check reports, but for the severe ones it always keeps.
pub const MAX_FINDINGS: usize = 8;
/// Most findings read before they are ranked and cut: every reading group's, so a severe one listed late isn't lost.
pub const MAX_FINDINGS_READ: usize = 100;
/// Most must-read files a report lists.
pub const MAX_MUST_READ: usize = 4;
/// Most things a must-read flags as already looking off or unclear.
pub const MAX_MUST_READ_FLAGS: usize = 3;
/// Most flags read from one must-read before duplicates are dropped: room for
/// a few duplicates, while keeping the audit of dropped ones small.
pub const MAX_MUST_READ_FLAGS_READ: usize = 2 * MAX_MUST_READ_FLAGS;
/// Most steps a repo or playbook check lists as not done.
pub const MAX_SKIPPED: usize = 5;
/// Most mitigations a risk answer keeps, across every reading group.
pub const MAX_MITIGATIONS: usize = 5;
/// Most steps a flow diagram is asked for; past this it is hard to read.
pub const MAX_FLOW_STEPS: usize = 25;
/// A flow step's name, and its kind or an arrow's label: the guided review's graph has the same limits.
pub const FLOW_ID_CHARS: usize = 200;
pub const FLOW_KIND_CHARS: usize = 60;
/// Most themes a change map has; past this the themes stop helping a reader.
pub const MAX_THEMES: usize = 8;
/// Most files listed under one theme.
pub const MAX_THEME_FILES: usize = 40;
/// Most proofs listed against one theme's risk.
pub const MAX_THEME_PROOFS: usize = 4;
/// Most claims checked; a description that makes more is read on the PR.
pub const MAX_CLAIMS: usize = 12;
/// Most things one reading group's blind reader says its code does.
pub const MAX_BEHAVIOURS: usize = 12;
/// Most commands one repo verification asks to run.
pub const MAX_REPO_COMMANDS: usize = 5;
/// Most first-pass findings a second opinion judges: above what every list can hold together.
pub const MAX_JUDGED_FINDINGS: usize = 128;

// ---------------------------------------------------------------------------
// Deserializers that hold a value to its limit
// ---------------------------------------------------------------------------

pub(crate) fn bounded_text<'de, D: Deserializer<'de>, const N: usize>(
    d: D,
) -> Result<String, D::Error> {
    Ok(clip(&String::deserialize(d)?, N))
}

/// Optional, so an answer or a stored report from before the field still parses as empty.
pub(crate) fn optional_text<'de, D: Deserializer<'de>, const N: usize>(
    d: D,
) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .map(|s| clip(&s, N))
        .unwrap_or_default())
}

pub(crate) fn bounded_list<'de, D, T, const N: usize>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let mut items = Vec::<T>::deserialize(d)?;
    items.truncate(N);
    Ok(items)
}

/// A list that may be missing or null, read as empty, then cut to `N`.
pub(crate) fn optional_list<'de, D, T, const N: usize>(d: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let mut items = Option::<Vec<T>>::deserialize(d)?.unwrap_or_default();
    items.truncate(N);
    Ok(items)
}

pub(crate) fn optional_path<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .filter(|p| !p.trim().is_empty())
        .map(|p| clip(&p, 500)))
}

pub(crate) fn optional_line<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<f64>::deserialize(d)?.and_then(positive_int))
}

#[derive(Deserialize)]
struct RawRange {
    #[serde(default)]
    start: Option<f64>,
    #[serde(default)]
    end: Option<f64>,
}

/// A range with either end missing or invalid reads as the other end; with neither, no range.
pub(crate) fn line_range<'de, D: Deserializer<'de>>(d: D) -> Result<Option<LineRange>, D::Error> {
    let Some(raw) = Option::<RawRange>::deserialize(d)? else {
        return Ok(None);
    };
    let start = raw.start.and_then(positive_int);
    let end = raw.end.and_then(positive_int);
    Ok(match (start.or(end), end.or(start)) {
        (Some(a), Some(b)) => Some(LineRange {
            start: a.min(b),
            end: a.max(b),
        }),
        _ => None,
    })
}

#[derive(JsonSchema)]
#[allow(dead_code)]
struct RangeInput {
    start: Option<f64>,
    end: Option<f64>,
}

fn description(schema: &mut Schema, text: String) {
    schema.insert("description".into(), text.into());
}

fn text_schema<const N: usize>(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "string", "description": format!("At most {N} characters.") })
}

fn finding_title_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "string", "description": "What goes wrong, in at most 10 words." })
}

fn finding_detail_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "string",
        "description": "At most 25 words: what goes wrong, and when it does.",
    })
}

fn finding_fix_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": ["string", "null"],
        "description": "One sentence of at most 15 words: the change that fixes it.",
    })
}

fn quote_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": ["string", "null"],
        "description": "The text of the line at `path` and `line`, copied exactly.",
    })
}

fn security_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": ["boolean", "null"],
        "description": "True for a security or privacy problem, or when you can't tell; false when it surely isn't one.",
    })
}

fn optional_text_schema<const N: usize>(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["string", "null"], "description": format!("At most {N} characters.") })
}

fn list_schema<T: JsonSchema, const N: usize>(generator: &mut SchemaGenerator) -> Schema {
    let mut schema = json_schema!({ "type": "array", "items": generator.subschema_for::<T>() });
    description(&mut schema, format!("At most {N} items."));
    schema
}

fn optional_list_schema<T: JsonSchema, const N: usize>(generator: &mut SchemaGenerator) -> Schema {
    let mut schema =
        json_schema!({ "type": ["array", "null"], "items": generator.subschema_for::<T>() });
    description(&mut schema, format!("At most {N} items."));
    schema
}

fn optional_string_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["string", "null"] })
}

fn optional_number_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["number", "null"] })
}

fn optional_bool_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": ["boolean", "null"] })
}

fn range_schema(generator: &mut SchemaGenerator) -> Schema {
    let mut schema = generator.subschema_for::<Option<RangeInput>>();
    schema.remove("title");
    schema
}

fn enum_schema(values: &[&str]) -> Schema {
    json_schema!({ "type": "string", "enum": values })
}

fn change_kind_schema(_: &mut SchemaGenerator) -> Schema {
    enum_schema(&[
        "passive",
        "reorganization",
        "addition",
        "removal",
        "interface",
        "logic",
    ])
}

fn reach_schema(_: &mut SchemaGenerator) -> Schema {
    enum_schema(&["leaf", "local", "shared", "core"])
}

fn evidence_schema(_: &mut SchemaGenerator) -> Schema {
    enum_schema(&["proven", "partial", "unproven"])
}

fn severity_or_null_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "enum": ["high", "medium", "low", null] })
}

// ---------------------------------------------------------------------------
// The pieces of an answer
// ---------------------------------------------------------------------------

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    High,
    Medium,
    Low,
}

impl Severity {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LineRange {
    pub start: u64,
    pub end: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Finding {
    #[serde(deserialize_with = "bounded_text::<_, TITLE_CHARS>")]
    #[schemars(schema_with = "finding_title_schema")]
    pub title: String,
    #[serde(deserialize_with = "bounded_text::<_, DETAIL_CHARS>")]
    #[schemars(schema_with = "finding_detail_schema")]
    pub detail: String,
    pub severity: Severity,
    #[serde(
        default,
        deserialize_with = "optional_text::<_, FIX_CHARS>",
        skip_serializing_if = "String::is_empty"
    )]
    #[schemars(schema_with = "finding_fix_schema")]
    pub fix: String,
    #[serde(
        default,
        deserialize_with = "optional_path",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_string_schema")]
    pub path: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_line",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
    /// The cited line's text, as the server found it at `path` and `line`.
    #[serde(
        default,
        deserialize_with = "optional_text::<_, QUOTE_CHARS>",
        skip_serializing_if = "String::is_empty"
    )]
    #[schemars(schema_with = "quote_schema")]
    pub quote: String,
    /// Whether it is a security problem. The second opinion folds only an item that says it isn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "security_schema")]
    pub security: Option<bool>,
    /// Set by the server when no quoted line was found for it: a missing or wrong quote, or a file with no text.
    #[serde(
        default,
        rename = "noLine",
        deserialize_with = "false_if_null",
        skip_serializing_if = "std::ops::Not::not"
    )]
    #[schemars(skip)]
    pub no_line: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Issues,
}

/// The findings decide the status: `issues` with none has nothing to show, `pass` with some would hide them.
pub fn status_of(findings: &[Finding]) -> CheckStatus {
    if findings.is_empty() {
        CheckStatus::Pass
    } else {
        CheckStatus::Issues
    }
}

pub fn by_severity(findings: &mut [Finding]) {
    findings.sort_by_key(|f| (f.no_line, f.severity));
}

/// A check's answer: its findings, most severe first, and the status they give.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "CheckInput")]
#[schemars(with = "CheckInput")]
pub struct CheckAnswer {
    pub status: CheckStatus,
    pub findings: Vec<Finding>,
}

#[derive(Deserialize, JsonSchema)]
pub struct CheckInput {
    #[allow(dead_code)]
    status: CheckStatus,
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_FINDINGS_READ>")]
    #[schemars(schema_with = "list_schema::<Finding, MAX_FINDINGS>")]
    findings: Vec<Finding>,
}

impl From<CheckInput> for CheckAnswer {
    fn from(input: CheckInput) -> Self {
        let mut findings = input.findings;
        by_severity(&mut findings);
        Self {
            status: status_of(&findings),
            findings,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SkippedStep {
    #[serde(deserialize_with = "bounded_text::<_, 160>")]
    #[schemars(schema_with = "text_schema::<160>")]
    pub step: String,
    #[serde(deserialize_with = "bounded_text::<_, 160>")]
    #[schemars(schema_with = "text_schema::<160>")]
    pub reason: String,
}

/// A check run from instructions the repo or the user wrote, which may ask for
/// steps a read-only run can't take (run the tests, post a comment). Those are
/// listed rather than dropped, so the reviewer knows what is left to do.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "InstructedInput")]
#[schemars(with = "InstructedInput")]
pub struct InstructedCheckAnswer {
    pub status: CheckStatus,
    pub findings: Vec<Finding>,
    pub skipped: Vec<SkippedStep>,
}

#[derive(Deserialize, JsonSchema)]
pub struct InstructedInput {
    #[allow(dead_code)]
    status: CheckStatus,
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_FINDINGS_READ>")]
    #[schemars(schema_with = "list_schema::<Finding, MAX_FINDINGS>")]
    findings: Vec<Finding>,
    #[serde(default, deserialize_with = "optional_list::<_, _, MAX_SKIPPED>")]
    #[schemars(schema_with = "optional_list_schema::<SkippedStep, MAX_SKIPPED>")]
    skipped: Vec<SkippedStep>,
}

impl From<InstructedInput> for InstructedCheckAnswer {
    fn from(input: InstructedInput) -> Self {
        let mut findings = input.findings;
        by_severity(&mut findings);
        Self {
            status: status_of(&findings),
            findings,
            skipped: input.skipped,
        }
    }
}

/// A command the repo's instructions want run, as the agent asked for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RequestedCommand {
    #[serde(deserialize_with = "argv")]
    #[schemars(schema_with = "argv_schema")]
    pub argv: Vec<String>,
    #[serde(deserialize_with = "bounded_text::<_, 160>")]
    #[schemars(schema_with = "text_schema::<160>")]
    pub why: String,
}

/// Unlike the text limits, these are refusals: a command is run as given, so
/// a cut one would run something nobody asked for.
fn argv<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let argv = Vec::<String>::deserialize(d)?;
    if argv.is_empty() || argv.len() > 40 || argv.iter().any(|a| a.chars().count() > 300) {
        return Err(serde::de::Error::custom(
            "a command's argv must have 1 to 40 words of at most 300 characters",
        ));
    }
    Ok(argv)
}

fn argv_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "array", "items": { "type": "string" } })
}

/// The repo check's answer: an instructed check, plus the commands the repo's
/// instructions want run, which the server runs itself before the run ends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "RepoCheckInput")]
#[schemars(with = "RepoCheckInput")]
pub struct RepoCheckAnswer {
    pub status: CheckStatus,
    pub findings: Vec<Finding>,
    pub skipped: Vec<SkippedStep>,
    pub requested: Vec<RequestedCommand>,
}

#[derive(Deserialize, JsonSchema)]
pub struct RepoCheckInput {
    #[serde(flatten)]
    check: InstructedInput,
    #[serde(default, deserialize_with = "optional_list::<_, _, MAX_REPO_COMMANDS>")]
    #[schemars(schema_with = "optional_list_schema::<RequestedCommand, MAX_REPO_COMMANDS>")]
    commands: Vec<RequestedCommand>,
}

impl From<RepoCheckInput> for RepoCheckAnswer {
    fn from(input: RepoCheckInput) -> Self {
        let check = InstructedCheckAnswer::from(input.check);
        Self {
            status: check.status,
            findings: check.findings,
            skipped: check.skipped,
            requested: input.commands,
        }
    }
}

/// Whether the second opinion stands behind a finding from the first pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Opinion {
    Agree,
    Disagree,
    Unsure,
}

/// The second opinion's verdict on one finding it was given.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FindingVerdict {
    /// The id the server gave the finding in `findings.md`.
    #[serde(deserialize_with = "bounded_text::<_, 16>")]
    pub id: String,
    pub verdict: Opinion,
    #[serde(deserialize_with = "bounded_text::<_, DETAIL_CHARS>")]
    #[schemars(schema_with = "text_schema::<DETAIL_CHARS>")]
    pub reason: String,
    #[serde(
        default,
        deserialize_with = "optional_path",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_string_schema")]
    pub path: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_line",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
    /// The line that disproves the finding. The server looks it up.
    #[serde(default, deserialize_with = "optional_text::<_, QUOTE_CHARS>")]
    #[schemars(schema_with = "quote_schema")]
    pub quote: String,
}

/// The second opinion's answer: `findings` are what the first pass missed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "SecondOpinionInput")]
#[schemars(with = "SecondOpinionInput")]
pub struct SecondOpinionAnswer {
    pub status: CheckStatus,
    pub findings: Vec<Finding>,
    pub verdicts: Vec<FindingVerdict>,
}

#[derive(Deserialize, JsonSchema)]
pub struct SecondOpinionInput {
    #[serde(flatten)]
    check: CheckInput,
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_JUDGED_FINDINGS>")]
    #[schemars(schema_with = "list_schema::<FindingVerdict, MAX_JUDGED_FINDINGS>")]
    verdicts: Vec<FindingVerdict>,
}

impl From<SecondOpinionInput> for SecondOpinionAnswer {
    fn from(input: SecondOpinionInput) -> Self {
        let check = CheckAnswer::from(input.check);
        Self {
            status: check.status,
            findings: check.findings,
            verdicts: input.verdicts,
        }
    }
}

/// A place in the code that backs a claim: a test that proves a change, or the
/// guard that contains it. Without a path it is the agent's word only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Proof {
    #[serde(deserialize_with = "bounded_text::<_, 160>")]
    #[schemars(schema_with = "text_schema::<160>")]
    pub text: String,
    #[serde(
        default,
        deserialize_with = "optional_path",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_string_schema")]
    pub path: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_line",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
}

fn severity_or_medium<'de, D: Deserializer<'de>>(d: D) -> Result<Severity, D::Error> {
    Ok(Option::<Severity>::deserialize(d)?.unwrap_or(Severity::Medium))
}

/// A concern says what to do about it as well as what is wrong, so posting it
/// gives the author something to act on. Severity is optional for answers
/// written before it existed, which read as medium.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Concern {
    #[serde(deserialize_with = "bounded_text::<_, TITLE_CHARS>")]
    #[schemars(schema_with = "finding_title_schema")]
    pub title: String,
    #[serde(deserialize_with = "bounded_text::<_, DETAIL_CHARS>")]
    #[schemars(schema_with = "finding_detail_schema")]
    pub detail: String,
    #[serde(default = "medium", deserialize_with = "severity_or_medium")]
    #[schemars(schema_with = "severity_or_null_schema")]
    pub severity: Severity,
    #[serde(default, deserialize_with = "optional_text::<_, FIX_CHARS>")]
    #[schemars(schema_with = "finding_fix_schema")]
    pub fix: String,
    #[serde(
        default,
        deserialize_with = "optional_path",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_string_schema")]
    pub path: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_line",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
    /// As a [`Finding`]'s.
    #[serde(
        default,
        deserialize_with = "optional_text::<_, QUOTE_CHARS>",
        skip_serializing_if = "String::is_empty"
    )]
    #[schemars(schema_with = "quote_schema")]
    pub quote: String,
    /// As a [`Finding`]'s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "security_schema")]
    pub security: Option<bool>,
    /// As a [`Finding`]'s.
    #[serde(
        default,
        rename = "noLine",
        deserialize_with = "false_if_null",
        skip_serializing_if = "std::ops::Not::not"
    )]
    #[schemars(skip)]
    pub no_line: bool,
}

fn medium() -> Severity {
    Severity::Medium
}

/// A control that limits a risk, and which risk: a concern's or a change's
/// title, or empty when it limits no single one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Mitigation {
    #[serde(deserialize_with = "bounded_text::<_, 100>")]
    #[schemars(schema_with = "text_schema::<100>")]
    pub text: String,
    #[serde(default, deserialize_with = "optional_text::<_, TITLE_CHARS>")]
    #[schemars(schema_with = "addresses_schema")]
    pub addresses: String,
    #[serde(
        default,
        deserialize_with = "optional_path",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_string_schema")]
    pub path: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_line",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
}

fn addresses_schema(generator: &mut SchemaGenerator) -> Schema {
    let mut schema = optional_text_schema::<TITLE_CHARS>(generator);
    description(
        &mut schema,
        "The exact title of the concern or change this limits; empty for none in particular."
            .into(),
    );
    schema
}

fn false_if_null<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Option::<bool>::deserialize(d)?.unwrap_or(false))
}

fn change_count<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    Ok(Option::<f64>::deserialize(d)?
        .and_then(positive_int)
        .unwrap_or(1)
        .min(1000))
}

fn one() -> u64 {
    1
}

/// One change, classified for `verify::impact` to score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Change {
    #[serde(deserialize_with = "bounded_text::<_, TITLE_CHARS>")]
    #[schemars(schema_with = "text_schema::<TITLE_CHARS>")]
    pub title: String,
    #[schemars(schema_with = "change_kind_schema")]
    pub kind: ChangeKind,
    #[schemars(schema_with = "reach_schema")]
    pub reach: Reach,
    #[schemars(schema_with = "evidence_schema")]
    pub evidence: Evidence,
    #[serde(default, deserialize_with = "false_if_null")]
    #[schemars(schema_with = "optional_bool_schema")]
    pub sensitive: bool,
    #[serde(default, deserialize_with = "false_if_null")]
    #[schemars(schema_with = "optional_bool_schema")]
    pub internal: bool,
    #[serde(default = "one", deserialize_with = "change_count")]
    #[schemars(schema_with = "optional_number_schema")]
    pub count: u64,
    #[serde(default, deserialize_with = "optional_text::<_, DETAIL_CHARS>")]
    #[schemars(schema_with = "optional_text_schema::<DETAIL_CHARS>")]
    pub check: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<Proof>,
    #[serde(default, deserialize_with = "optional_text::<_, FIX_CHARS>")]
    #[schemars(schema_with = "change_fix_schema")]
    pub fix: String,
    #[serde(
        default,
        deserialize_with = "optional_path",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_string_schema")]
    pub path: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_line",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
}

fn change_fix_schema(generator: &mut SchemaGenerator) -> Schema {
    let mut schema = optional_text_schema::<FIX_CHARS>(generator);
    description(
        &mut schema,
        "For a change that isn't proven: what to add to the PR to prove or contain it.".into(),
    );
    schema
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
}

impl RiskLevel {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// The risk answer as an agent gives it, before its changes are scored.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RiskInput {
    pub level: RiskLevel,
    #[serde(deserialize_with = "bounded_text::<_, 240>")]
    #[schemars(schema_with = "text_schema::<240>")]
    pub client_impact: String,
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_MITIGATIONS>")]
    #[schemars(schema_with = "list_schema::<Mitigation, MAX_MITIGATIONS>")]
    pub mitigations: Vec<Mitigation>,
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_FINDINGS_READ>")]
    #[schemars(schema_with = "list_schema::<Concern, MAX_FINDINGS>")]
    pub concerns: Vec<Concern>,
    // Not cut: every change counts toward the load and could be the highest,
    // so the cut to what is shown comes after scoring.
    #[serde(default, deserialize_with = "all_changes")]
    #[schemars(schema_with = "changes_schema")]
    pub changes: Vec<Change>,
}

fn all_changes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Change>, D::Error> {
    Ok(Option::<Vec<Change>>::deserialize(d)?.unwrap_or_default())
}

fn changes_schema(generator: &mut SchemaGenerator) -> Schema {
    let mut schema =
        json_schema!({ "type": ["array", "null"], "items": generator.subschema_for::<Change>() });
    description(&mut schema, "Every group's changes, all of them.".into());
    schema
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MustReadFlag {
    #[serde(deserialize_with = "bounded_text::<_, 160>")]
    #[schemars(schema_with = "text_schema::<160>")]
    pub note: String,
    #[serde(
        default,
        deserialize_with = "optional_line",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
}

fn path_1000<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(clip(&String::deserialize(d)?, 1000))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MustRead {
    #[serde(deserialize_with = "path_1000")]
    pub path: String,
    /// No longer asked for; kept for reports that have it.
    #[serde(default, deserialize_with = "optional_text::<_, 200>")]
    #[schemars(skip)]
    pub purpose: String,
    #[serde(deserialize_with = "bounded_text::<_, 160>")]
    #[schemars(schema_with = "reason_schema")]
    pub reason: String,
    /// No longer asked for; kept for reports that have it.
    #[serde(default, deserialize_with = "optional_text::<_, 200>")]
    #[schemars(skip)]
    pub why: String,
    #[serde(
        default,
        deserialize_with = "line_range",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "range_schema")]
    pub lines: Option<LineRange>,
    // Capped by `drop_covered_flags`, after duplicates go, so a duplicate never costs a flag.
    #[serde(
        default,
        deserialize_with = "optional_list::<_, _, MAX_MUST_READ_FLAGS_READ>"
    )]
    #[schemars(schema_with = "flags_schema")]
    pub flags: Vec<MustReadFlag>,
}

fn reason_schema(_: &mut SchemaGenerator) -> Schema {
    json_schema!({
        "type": "string",
        "description": "One question, in at most 20 words, that reading this file answers.",
    })
}

fn flags_schema(generator: &mut SchemaGenerator) -> Schema {
    optional_list_schema::<MustReadFlag, MAX_MUST_READ_FLAGS>(generator)
}

/// A flow diagram: its steps, and how one leads to the next. Which steps the PR changes isn't
/// asked for, since the server works that out from the diff.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
pub struct FlowAnswer {
    #[serde(deserialize_with = "bounded_text::<_, TITLE_CHARS>")]
    #[schemars(schema_with = "text_schema::<TITLE_CHARS>")]
    pub title: String,
    #[serde(deserialize_with = "bounded_text::<_, 700>")]
    #[schemars(schema_with = "text_schema::<700>")]
    pub explanation: String,
    // Not cut here: the diff check that follows keeps the changed steps first.
    #[schemars(schema_with = "list_schema::<FlowStep, MAX_FLOW_STEPS>")]
    pub nodes: Vec<FlowStep>,
    pub edges: Vec<FlowLink>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct FlowStep {
    #[serde(deserialize_with = "bounded_text::<_, FLOW_ID_CHARS>")]
    #[schemars(schema_with = "text_schema::<FLOW_ID_CHARS>")]
    pub id: String,
    #[serde(deserialize_with = "bounded_text::<_, FLOW_KIND_CHARS>")]
    #[schemars(schema_with = "text_schema::<FLOW_KIND_CHARS>")]
    pub kind: String,
    #[serde(default, deserialize_with = "optional_path")]
    #[schemars(schema_with = "optional_string_schema")]
    pub file: Option<String>,
    #[serde(default, deserialize_with = "optional_line")]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
    #[serde(default, deserialize_with = "optional_line")]
    #[schemars(schema_with = "optional_number_schema")]
    pub end_line: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
pub struct FlowLink {
    #[serde(deserialize_with = "bounded_text::<_, FLOW_ID_CHARS>")]
    #[schemars(schema_with = "text_schema::<FLOW_ID_CHARS>")]
    pub from: String,
    #[serde(deserialize_with = "bounded_text::<_, FLOW_ID_CHARS>")]
    #[schemars(schema_with = "text_schema::<FLOW_ID_CHARS>")]
    pub to: String,
    #[serde(deserialize_with = "bounded_text::<_, FLOW_KIND_CHARS>")]
    #[schemars(schema_with = "text_schema::<FLOW_KIND_CHARS>")]
    pub kind: String,
}

/// Whether the PR as a whole has a materially simpler way to its goal.
/// `unrated` is only ever a stored report's, from when a failed agent's answer stood in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ApproachRating {
    NoSimpler,
    Simpler,
    MuchSimpler,
    Unrated,
}

/// What the approach agent may answer: never `unrated`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum AnsweredRating {
    NoSimpler,
    Simpler,
    MuchSimpler,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ApproachFields<R> {
    pub rating: R,
    #[serde(deserialize_with = "bounded_text::<_, 500>")]
    #[schemars(schema_with = "text_schema::<500>")]
    pub reason: String,
    #[serde(deserialize_with = "bounded_text::<_, 700>")]
    #[schemars(schema_with = "text_schema::<700>")]
    pub alternative: String,
    #[serde(
        default,
        deserialize_with = "optional_path",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_string_schema")]
    pub path: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_line",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
}

pub type ApproachAnswer = ApproachFields<AnsweredRating>;

/// The approach as the report keeps it: without a simpler way there is nothing to point at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "ApproachFields<ApproachRating>")]
#[schemars(with = "ApproachFields<ApproachRating>")]
pub struct Approach(pub ApproachFields<ApproachRating>);

impl From<ApproachFields<ApproachRating>> for Approach {
    fn from(mut approach: ApproachFields<ApproachRating>) -> Self {
        if !matches!(
            approach.rating,
            ApproachRating::Simpler | ApproachRating::MuchSimpler
        ) {
            approach.alternative.clear();
            approach.path = None;
            approach.line = None;
        }
        Self(approach)
    }
}

/// How a theme relates to what the PR is for. `core` delivers it, `supporting`
/// is needed for it (tests, wiring, a refactor it depends on, docs), and
/// `outlier` isn't needed for it, so the author is asked why it is here.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Cohesion {
    Core,
    Supporting,
    Outlier,
}

/// `none` is for a theme a mistake can't hurt: accurate docs, tests, a passive
/// rename. Ordered riskiest first.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum ThemeRisk {
    High,
    Medium,
    Low,
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ThemeFile {
    #[serde(deserialize_with = "path_1000")]
    pub path: String,
    #[serde(
        default,
        deserialize_with = "line_range",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "range_schema")]
    pub lines: Option<LineRange>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Theme {
    #[serde(deserialize_with = "bounded_text::<_, TITLE_CHARS>")]
    #[schemars(schema_with = "text_schema::<TITLE_CHARS>")]
    pub title: String,
    #[serde(deserialize_with = "bounded_text::<_, DETAIL_CHARS>")]
    #[schemars(schema_with = "text_schema::<DETAIL_CHARS>")]
    pub description: String,
    pub risk: ThemeRisk,
    #[serde(default, deserialize_with = "optional_text::<_, DETAIL_CHARS>")]
    #[schemars(schema_with = "risk_why_schema")]
    pub risk_why: String,
    #[serde(default, deserialize_with = "optional_list::<_, _, MAX_THEME_PROOFS>")]
    #[schemars(schema_with = "optional_list_schema::<Proof, MAX_THEME_PROOFS>")]
    pub proofs: Vec<Proof>,
    #[serde(default, deserialize_with = "optional_text::<_, DETAIL_CHARS>")]
    #[schemars(schema_with = "unmitigated_schema")]
    pub unmitigated: String,
    pub cohesion: Cohesion,
    #[serde(default, deserialize_with = "optional_text::<_, DETAIL_CHARS>")]
    #[schemars(schema_with = "question_schema")]
    pub question: String,
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_THEME_FILES>")]
    #[schemars(schema_with = "list_schema::<ThemeFile, MAX_THEME_FILES>")]
    pub files: Vec<ThemeFile>,
}

fn described(text: &str) -> Schema {
    json_schema!({ "type": ["string", "null"], "description": text })
}

fn risk_why_schema(_: &mut SchemaGenerator) -> Schema {
    described("What breaks, for whom, if this theme is wrong. Empty for risk none.")
}

fn unmitigated_schema(_: &mut SchemaGenerator) -> Schema {
    described("The part of the risk no proof covers, said as what to add. Empty when covered.")
}

fn question_schema(_: &mut SchemaGenerator) -> Schema {
    described("For an outlier: what to ask the author. Empty otherwise.")
}

#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
pub struct ChangeMapInput {
    #[serde(deserialize_with = "bounded_text::<_, 300>")]
    #[schemars(schema_with = "text_schema::<300>")]
    pub intent: String,
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_THEMES>")]
    #[schemars(schema_with = "list_schema::<Theme, MAX_THEMES>")]
    pub themes: Vec<Theme>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ClaimStatus {
    Verified,
    Partial,
    Missing,
    Contradicted,
    Unverifiable,
}

/// How well a claim is supported, worked out from the lines cited for it.
/// Whether its test proves it is a `claim_proof` run's to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Support {
    /// A test in the checkout checks it.
    Tested,
    /// Only the code shows it.
    Argued,
    /// Nothing cited for it is there.
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Place {
    pub path: String,
    pub line: u64,
}

/// The test that would prove a claim, as the matcher named it. A name to look
/// for, never a command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProofTest {
    pub name: String,
    /// Why running it would show the claim.
    pub reason: String,
    /// Absent when the matcher didn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow: Option<bool>,
    /// The claim is that behaviour stays the same, so the test has to pass on the base too.
    pub keeps_behaviour: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Claim {
    #[serde(deserialize_with = "bounded_text::<_, 200>")]
    #[schemars(schema_with = "text_schema::<200>")]
    pub claim: String,
    /// Where it was claimed: "title", "description", or a ticket's key as pr.md gives it.
    #[serde(deserialize_with = "bounded_text::<_, 80>")]
    #[schemars(schema_with = "text_schema::<80>")]
    pub source: String,
    pub status: ClaimStatus,
    #[serde(deserialize_with = "bounded_text::<_, DETAIL_CHARS>")]
    #[schemars(schema_with = "text_schema::<DETAIL_CHARS>")]
    pub evidence: String,
    #[serde(
        default,
        deserialize_with = "optional_path",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_string_schema")]
    pub path: Option<String>,
    #[serde(
        default,
        deserialize_with = "optional_line",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
    /// Absent on a report from before the ledger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support: Option<Support>,
    /// The test behind a `tested` claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test: Option<Place>,
    /// Absent when no test at `test` can be named.
    #[serde(rename = "proofTest", default, skip_serializing_if = "Option::is_none")]
    pub proof_test: Option<ProofTest>,
    /// What the code does that this accounts for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub behaviours: Vec<SeenBehaviour>,
}

/// Something the code does, as the blind reader put it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SeenBehaviour {
    pub behaviour: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub minor: bool,
}

/// The claim ledger, as the server puts it together from its three agents' answers.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
pub struct ClaimsInput {
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_CLAIMS>")]
    #[schemars(schema_with = "list_schema::<Claim, MAX_CLAIMS>")]
    pub items: Vec<Claim>,
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_FINDINGS_READ>")]
    #[schemars(schema_with = "list_schema::<Finding, MAX_FINDINGS>")]
    pub gaps: Vec<Finding>,
    #[serde(default)]
    pub unclaimed: Vec<SeenBehaviour>,
    /// Claims past the most checked, or passed over, which could cover something in `unclaimed`.
    #[serde(rename = "claimsNotMatched", default)]
    pub claims_not_matched: usize,
    /// What the blind reader couldn't read blind, or at all, and what there was no room for.
    #[serde(rename = "blindNotes", default)]
    pub blind_notes: Vec<String>,
}

/// A claim as the lister gives it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListedClaim {
    #[serde(deserialize_with = "bounded_text::<_, 200>")]
    #[schemars(schema_with = "text_schema::<200>")]
    pub claim: String,
    #[serde(deserialize_with = "bounded_text::<_, 80>")]
    #[schemars(schema_with = "text_schema::<80>")]
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ListerAnswer {
    /// Every one: the ledger applies [`MAX_CLAIMS`], and says how many it left out.
    pub claims: Vec<ListedClaim>,
}

/// Something the code does, from an agent that hasn't seen what the PR says.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Behaviour {
    #[serde(deserialize_with = "bounded_text::<_, 200>")]
    #[schemars(schema_with = "text_schema::<200>")]
    pub behaviour: String,
    #[serde(default, deserialize_with = "optional_path")]
    #[schemars(schema_with = "optional_string_schema")]
    pub path: Option<String>,
    #[serde(default, deserialize_with = "optional_line")]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
    #[serde(default, deserialize_with = "optional_text::<_, QUOTE_CHARS>")]
    #[schemars(schema_with = "quote_schema")]
    pub quote: String,
    #[serde(default, deserialize_with = "false_if_null")]
    #[schemars(schema_with = "optional_bool_schema")]
    pub minor: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReaderAnswer {
    /// The ledger applies the limit, and says how many it left out.
    #[schemars(schema_with = "list_schema::<Behaviour, MAX_BEHAVIOURS>")]
    pub behaviours: Vec<Behaviour>,
}

/// The matcher's word on one listed claim, by the id it was given.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct MatchedClaim {
    pub id: String,
    pub status: ClaimStatus,
    #[serde(deserialize_with = "bounded_text::<_, DETAIL_CHARS>")]
    #[schemars(schema_with = "text_schema::<DETAIL_CHARS>")]
    pub evidence: String,
    #[serde(default, deserialize_with = "optional_path")]
    #[schemars(schema_with = "optional_string_schema")]
    pub path: Option<String>,
    #[serde(default, deserialize_with = "optional_line")]
    #[schemars(schema_with = "optional_number_schema")]
    pub line: Option<u64>,
    #[serde(default, deserialize_with = "optional_text::<_, QUOTE_CHARS>")]
    #[schemars(schema_with = "quote_schema")]
    pub quote: String,
    #[serde(default, deserialize_with = "optional_path")]
    #[schemars(schema_with = "optional_string_schema")]
    pub test_path: Option<String>,
    #[serde(default, deserialize_with = "optional_line")]
    #[schemars(schema_with = "optional_number_schema")]
    pub test_line: Option<u64>,
    #[serde(default, deserialize_with = "optional_text::<_, QUOTE_CHARS>")]
    #[schemars(schema_with = "quote_schema")]
    pub test_quote: String,
    #[serde(default, deserialize_with = "optional_text::<_, 200>")]
    #[schemars(schema_with = "optional_text_schema::<200>")]
    pub test_name: String,
    #[serde(default, deserialize_with = "optional_text::<_, 120>")]
    #[schemars(schema_with = "optional_text_schema::<120>")]
    pub test_reason: String,
    #[serde(default)]
    #[schemars(schema_with = "optional_bool_schema")]
    pub test_slow: Option<bool>,
    #[serde(default, deserialize_with = "false_if_null")]
    #[schemars(schema_with = "optional_bool_schema")]
    pub keeps_behaviour: bool,
    /// The ids of the behaviours it accounts for.
    #[serde(default)]
    pub behaviours: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
pub struct MatcherAnswer {
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_CLAIMS>")]
    #[schemars(schema_with = "list_schema::<MatchedClaim, MAX_CLAIMS>")]
    pub claims: Vec<MatchedClaim>,
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_FINDINGS_READ>")]
    #[schemars(schema_with = "list_schema::<Finding, MAX_FINDINGS>")]
    pub gaps: Vec<Finding>,
}

/// The summary section's answer before the PR's limits apply.
#[derive(Debug, Clone, PartialEq, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SummaryInput {
    pub summary: String,
    #[serde(deserialize_with = "bounded_list::<_, _, MAX_MUST_READ>")]
    #[schemars(schema_with = "list_schema::<MustRead, MAX_MUST_READ>")]
    pub must_read: Vec<MustRead>,
}
