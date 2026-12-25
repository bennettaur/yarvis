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

/// The most tickets a feeder keeps waiting. Each is a copy of an issue that
/// goes stale while it waits, and a line builds one at a time or a few.
pub const MAX_KEEP_QUEUED: u32 = 10;

/// The most authors a feeder trusts. The list is the user and maybe a
/// co-maintainer; a long one is a sign it should be a different check.
pub const MAX_FEEDER_AUTHORS: usize = 10;

/// The most labels a feeder filters on, and the longest label GitHub allows.
pub const MAX_FEEDER_LABELS: usize = 10;
const MAX_LABEL_CHARS: usize = 50;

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

/// How a line's builder is kept away from the user's credentials. Ordered
/// from least to most isolated, so the stricter of two is the larger.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuilderIsolation {
    /// The builder runs as the user's own Claude Code, as any workspace does.
    #[default]
    Host,
    /// Claude Code's sandbox, locked down, without the user's settings.
    Locked,
    /// A Linux VM with none of the user's credentials in it.
    Container,
}

impl BuilderIsolation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Locked => "locked",
            Self::Container => "container",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "host" => Some(Self::Host),
            "locked" => Some(Self::Locked),
            "container" => Some(Self::Container),
            _ => None,
        }
    }

    /// Whether the factory can launch a builder this way yet. A mode added
    /// before its launch code is refused on save and at build start.
    pub fn is_available(self) -> bool {
        matches!(self, Self::Host | Self::Locked | Self::Container)
    }

    pub fn unavailable_message(self) -> String {
        format!(
            "builder isolation \"{}\" isn't available yet",
            self.as_str()
        )
    }
}

/// What a container builder's model calls are sent with. The credential
/// stays on the host: the bridge adds it to each request on the way out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ContainerCredential {
    /// The `factory_anthropic_api_key` secret.
    #[default]
    ApiKey,
    /// The `factory_claude_oauth_token` secret, from `claude setup-token`.
    OauthToken,
    /// A model server on this Mac, at the line's `localModelUrl`.
    Local,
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

/// When the planner splits a run's work into tickets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BreakdownMode {
    /// When refine finds it too big for one pull request.
    #[default]
    WhenTooBig,
    Always,
}

/// Whether a checker runs: the criteria checker on what the planner wrote, or
/// the final check on the merged code.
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

fn default_confirm_fed() -> bool {
    true
}

/// Where a feeder reads tickets from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FeederKind {
    /// Open issues on one of the line's GitHub repos.
    GithubIssues,
}

/// Where a line's tickets are also filed, for people who follow the work there.
/// The factory never reads them back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Tracker {
    /// An issue in the ticket's own repo.
    Github,
    AzureBoards {
        project: String,
        /// The work item type, such as `Task` or `User Story`.
        item_type: String,
        /// The project's root area when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        area_path: Option<String>,
    },
}

/// The longest project, type or area path a tracker takes. Azure's own limits
/// are lower.
const MAX_TRACKER_NAME_CHARS: usize = 256;

/// Keeps a line's queue topped up from a tracker, with no model involved.
/// What it feeds becomes a builder's task, so who may have written it is
/// narrowed here and checked again by the factory before each issue goes in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Feeder {
    pub kind: FeederKind,
    /// One of the line's registered repo ids.
    pub repo: Uuid,
    /// Numeric GitHub user ids, not logins: a login can be freed and taken
    /// by someone else.
    pub author_ids: Vec<u64>,
    /// How many fed tickets the line keeps queued.
    pub keep_queued: u32,
    /// Only issues carrying every one of these labels. Empty means any.
    #[serde(default)]
    pub labels: Vec<String>,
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
    pub breakdown: BreakdownMode,
    /// Run gate B, where the user approves the tickets. Follows `gate_a` on a
    /// line saved without it.
    #[serde(default, rename = "gateB", skip_serializing_if = "Option::is_none")]
    pub gate_b: Option<GateMode>,
    /// Whether a checker reads the merged code once every ticket of a run with
    /// several has merged. What it finds goes to the user at gate C whatever
    /// the line says.
    #[serde(default)]
    pub final_check: CriteriaReviewMode,
    /// Run gate C, where the user signs off a run with several tickets.
    #[serde(default, rename = "gateC")]
    pub gate_c: GateMode,
    #[serde(default)]
    pub criteria_review: CriteriaReviewMode,
    /// How many times the checker may send the criteria back to the planner,
    /// and then the tickets. Past that, the user decides at the gate whatever
    /// the line says.
    #[serde(default = "default_criteria_review_rounds")]
    pub criteria_review_rounds: u32,
    /// How many times the PR reviewer may send the PR back to the builder.
    /// Past that, the user decides. 0 sends the first fix verdict to them.
    #[serde(default = "default_fix_rounds")]
    pub fix_rounds: u32,
    #[serde(default)]
    pub feeder: Option<Feeder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracker: Option<Tracker>,
    /// Whether a fed ticket waits for the user to start it. On unless the
    /// user turns it off, since a feeder can't tell who really wrote an issue
    /// filed with their login.
    #[serde(default = "default_confirm_fed")]
    pub confirm_fed: bool,
    /// How the line's builders are isolated. A repo's
    /// `minBuilderIsolation` can raise it for that repo's runs.
    #[serde(default)]
    pub builder_isolation: BuilderIsolation,
    /// What a container builder's model calls are sent with.
    #[serde(default)]
    pub container_credential: ContainerCredential,
    /// The model server a `local` container credential sends to: plain or
    /// TLS HTTP on this Mac's loopback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_model_url: Option<String>,
}

impl FactoryLine {
    pub fn gate_b(&self) -> GateMode {
        self.gate_b.unwrap_or(self.gate_a)
    }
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
            .map(drop_invalid_feeder)
            .take(MAX_LINES)
            .collect(),
    ))
}

/// Saving validates a feeder, but a hand-edited file skips that, so a
/// feeder that fails the rules is dropped on load rather than run.
fn drop_invalid_feeder(mut line: FactoryLine) -> FactoryLine {
    if let Some(feeder) = &line.feeder
        && let Err(e) = validate_feeder(&line, feeder)
    {
        tracing::warn!("[factory] ignoring the {} line's feeder: {e}", line.id);
        line.feeder = None;
    }
    line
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
        if let Some(Tracker::AzureBoards {
            project,
            item_type,
            area_path,
        }) = &mut line.tracker
        {
            *project = project.trim().to_string();
            *item_type = item_type.trim().to_string();
            *area_path = area_path
                .take()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty());
        }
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
        if let Some(feeder) = &line.feeder {
            validate_feeder(line, feeder)?;
        }
        validate_local_model(line)?;
        validate_tracker(line)?;
        if !line.builder_isolation.is_available() {
            return Err(format!(
                "line \"{}\": {}",
                line.id,
                line.builder_isolation.unavailable_message()
            ));
        }
    }
    Ok(())
}

fn validate_tracker(line: &FactoryLine) -> Result<(), String> {
    let Some(Tracker::AzureBoards {
        project,
        item_type,
        area_path,
    }) = &line.tracker
    else {
        return Ok(());
    };
    let usable = |name: &str| {
        !name.is_empty()
            && name.chars().count() <= MAX_TRACKER_NAME_CHARS
            && !name.chars().any(char::is_control)
    };
    if !usable(project) || !usable(item_type) || !area_path.as_deref().is_none_or(usable) {
        return Err(format!(
            "line \"{}\": filing tickets in Azure Boards needs a project and a work item type, each at most {MAX_TRACKER_NAME_CHARS} characters, as is an area path",
            line.id
        ));
    }
    Ok(())
}

/// A `local` credential needs a loopback URL, since the bridge sends the
/// builder's prompts there with no credential of its own.
fn validate_local_model(line: &FactoryLine) -> Result<(), String> {
    let id = &line.id;
    if let Some(url) = &line.local_model_url
        && !is_loopback_model_url(url)
    {
        return Err(format!(
            "line \"{id}\": the local model URL must be http or https on localhost, \
             127.0.0.1 or [::1], with no user, query or fragment"
        ));
    }
    if line.container_credential == ContainerCredential::Local && line.local_model_url.is_none() {
        return Err(format!(
            "line \"{id}\": a local model credential needs the model server's URL"
        ));
    }
    Ok(())
}

pub fn is_loopback_model_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && matches!(
            url.host(),
            Some(url::Host::Domain("localhost"))
                | Some(url::Host::Ipv4(std::net::Ipv4Addr::LOCALHOST))
                | Some(url::Host::Ipv6(std::net::Ipv6Addr::LOCALHOST))
        )
}

fn validate_feeder(line: &FactoryLine, feeder: &Feeder) -> Result<(), String> {
    let id = &line.id;
    if !line.repos.contains(&feeder.repo) {
        return Err(format!(
            "line \"{id}\": the feeder's repo has to be one of the line's repos"
        ));
    }
    if feeder.author_ids.is_empty() || feeder.author_ids.len() > MAX_FEEDER_AUTHORS {
        return Err(format!(
            "line \"{id}\": the feeder needs between 1 and {MAX_FEEDER_AUTHORS} author ids"
        ));
    }
    if feeder.author_ids.contains(&0) {
        return Err(format!("line \"{id}\": 0 isn't a GitHub user id"));
    }
    if !(1..=MAX_KEEP_QUEUED).contains(&feeder.keep_queued) {
        return Err(format!(
            "line \"{id}\": the feeder keeps between 1 and {MAX_KEEP_QUEUED} tickets queued"
        ));
    }
    if feeder.labels.len() > MAX_FEEDER_LABELS {
        return Err(format!(
            "line \"{id}\": the feeder filters on at most {MAX_FEEDER_LABELS} labels"
        ));
    }
    for label in &feeder.labels {
        let chars = label.chars().count();
        if label.trim() != label
            || !(1..=MAX_LABEL_CHARS).contains(&chars)
            || label.chars().any(|c| c.is_control() || c == ',')
        {
            return Err(format!(
                "line \"{id}\": \"{label}\" isn't a label: up to {MAX_LABEL_CHARS} characters, no commas"
            ));
        }
    }
    // With no Start to read each ticket first, the labels are the only thing
    // the user picks: without them every issue the authors open gets built.
    if !line.confirm_fed && feeder.labels.is_empty() {
        return Err(format!(
            "line \"{id}\": a feeder that starts tickets without asking needs at least one label"
        ));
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

    fn feeder() -> Feeder {
        Feeder {
            kind: FeederKind::GithubIssues,
            repo: Uuid::nil(),
            author_ids: vec![2670128],
            keep_queued: 3,
            labels: vec!["factory".into()],
        }
    }

    #[test]
    fn a_line_saved_before_feeders_has_none_and_confirms_fed_tickets() {
        let line = line();
        assert_eq!(line.feeder, None);
        assert!(line.confirm_fed);
    }

    #[test]
    fn a_feeder_on_one_of_the_line_s_repos_passes() {
        let mut good = line();
        good.feeder = Some(feeder());
        validate_shape(&mut [good]).unwrap();
        let parsed: Feeder = serde_json::from_value(json!({
            "kind": "github-issues",
            "repo": Uuid::nil(),
            "authorIds": [2670128],
            "keepQueued": 3
        }))
        .unwrap();
        assert!(parsed.labels.is_empty());
    }

    #[test]
    fn a_line_saved_before_container_credentials_uses_the_api_key() {
        let line = line();
        assert_eq!(line.container_credential, ContainerCredential::ApiKey);
        assert_eq!(line.local_model_url, None);
        let parsed: FactoryLine = serde_json::from_value(json!({
            "id": "x", "name": "x", "priority": "low", "repos": [Uuid::nil()],
            "harness": "claude", "merge": "ask",
            "inFlight": { "limit": 1, "mode": "hold" },
            "containerCredential": "oauthToken"
        }))
        .unwrap();
        assert_eq!(parsed.container_credential, ContainerCredential::OauthToken);
    }

    #[test]
    fn a_local_model_must_be_on_loopback() {
        for url in [
            "http://localhost:11434",
            "http://127.0.0.1:1234/v1",
            "https://[::1]:8443",
        ] {
            let mut good = line();
            good.container_credential = ContainerCredential::Local;
            good.local_model_url = Some(url.into());
            validate_shape(&mut [good]).unwrap_or_else(|e| panic!("{url}: {e}"));
        }
        let mut missing = line();
        missing.container_credential = ContainerCredential::Local;
        assert!(
            validate_shape(&mut [missing])
                .unwrap_err()
                .contains("needs the model server's URL")
        );
        for url in [
            "http://192.168.1.10:11434",
            "http://localhost.evil.example",
            "http://127.0.0.2:1234",
            "http://user:pw@localhost:1234",
            "http://localhost:1234/?key=x",
            "http://localhost:1234/#x",
            "file:///tmp/socket",
            "ftp://localhost",
            "not a url",
        ] {
            let mut bad = line();
            bad.container_credential = ContainerCredential::Local;
            bad.local_model_url = Some(url.into());
            let error = validate_shape(&mut [bad]).unwrap_err();
            assert!(
                error.contains("the local model URL must be"),
                "{url}: {error}"
            );
        }
    }

    #[test]
    fn a_good_line_passes_with_its_name_trimmed() {
        let mut lines = vec![line()];
        validate_shape(&mut lines).unwrap();
        assert_eq!(lines[0].name, "Self improve");
        // Saved before the setting existed, so it builds on the host.
        assert_eq!(lines[0].builder_isolation, BuilderIsolation::Host);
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
            (
                "one of the line's repos",
                Box::new(|l| {
                    l.feeder = Some(Feeder {
                        repo: Uuid::max(),
                        ..feeder()
                    })
                }),
            ),
            (
                "between 1 and 10 author ids",
                Box::new(|l| {
                    l.feeder = Some(Feeder {
                        author_ids: vec![],
                        ..feeder()
                    })
                }),
            ),
            (
                "0 isn't a GitHub user id",
                Box::new(|l| {
                    l.feeder = Some(Feeder {
                        author_ids: vec![0],
                        ..feeder()
                    })
                }),
            ),
            (
                "between 1 and 10 tickets queued",
                Box::new(|l| {
                    l.feeder = Some(Feeder {
                        keep_queued: 11,
                        ..feeder()
                    })
                }),
            ),
            (
                "isn't a label",
                Box::new(|l| {
                    l.feeder = Some(Feeder {
                        labels: vec!["a,b".into()],
                        ..feeder()
                    })
                }),
            ),
            (
                "between 1 and 10 author ids",
                Box::new(|l| {
                    l.feeder = Some(Feeder {
                        author_ids: (1..=11).collect(),
                        ..feeder()
                    })
                }),
            ),
            (
                "at most 10 labels",
                Box::new(|l| {
                    l.feeder = Some(Feeder {
                        labels: (0..11).map(|i| format!("l{i}")).collect(),
                        ..feeder()
                    })
                }),
            ),
            (
                "isn't a label",
                Box::new(|l| {
                    l.feeder = Some(Feeder {
                        labels: vec![" factory".into()],
                        ..feeder()
                    })
                }),
            ),
            (
                "isn't a label",
                Box::new(|l| {
                    l.feeder = Some(Feeder {
                        labels: vec!["fac\ttory".into()],
                        ..feeder()
                    })
                }),
            ),
            (
                "isn't a label",
                Box::new(|l| {
                    l.feeder = Some(Feeder {
                        labels: vec![String::new()],
                        ..feeder()
                    })
                }),
            ),
            (
                "needs at least one label",
                Box::new(|l| {
                    l.confirm_fed = false;
                    l.feeder = Some(Feeder {
                        labels: vec![],
                        ..feeder()
                    })
                }),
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

    #[test]
    fn a_stored_feeder_that_fails_the_rules_is_dropped_but_its_line_kept() {
        #[derive(Deserialize)]
        struct Doc {
            #[serde(default, deserialize_with = "deserialize_lenient")]
            lines: Option<Vec<FactoryLine>>,
        }
        let mut stored = line();
        stored.confirm_fed = false;
        stored.feeder = Some(Feeder {
            labels: vec![],
            ..feeder()
        });
        let mut good = line();
        good.id = "good".into();
        good.feeder = Some(feeder());
        let doc: Doc = serde_json::from_value(json!({
            "lines": [serde_json::to_value(stored).unwrap(), serde_json::to_value(good).unwrap()]
        }))
        .unwrap();
        let lines = doc.lines.unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].feeder, None);
        assert_eq!(lines[1].feeder, Some(feeder()));
    }
}
