//! Routines: recurring or one-off jobs a heads-down pass takes on beside the
//! work streams, such as setting alarms for the day's meetings. Ported from
//! `sidecar/src/headsDown/routines.ts`.
//!
//! A routine is a markdown file, like a specialist: frontmatter for how often
//! it runs, the body for what the pass is told to do. The shipped ones are
//! embedded with `include_str!`; `~/.yarvis/routines/*.md` loads beside them
//! and wins on a name collision. Whether each one runs is the user's switch in
//! the heads-down settings ([`with_switches`]), keyed by name, so turning a
//! shipped routine on or off never means copying its file. Files rather than
//! rows so a routine can be shared by copying a file.
//!
//! Never read from a workspace or a repo: the body goes into an unattended
//! pass's prompt as the user's own words, so a repo that could contribute one
//! could hand the loop instructions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use chrono::{DateTime, Duration, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::Mutex;
use yarvis_db::Timestamp;

use crate::features::agent_tools::store::RegistryTool;
use crate::features::agents::frontmatter::{
    DefinitionFile, FrontmatterError, as_boolean, as_list, as_required_string, assert_known_keys,
    parse_document, read_markdown_dir,
};
use crate::features::chat::tool_family::ToolPolicy;
use crate::features::heads_down::config::{
    clear_routine_switches, routine_switch, set_routine_switch,
};
use crate::features::web::extract::has_invisible_chars;
use crate::settings::{SectionError, SettingsStore};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutineSource {
    Builtin,
    User,
}

/// `run` keeps the routine's cadence at night, `slow` stretches it by
/// [`NIGHT_SLOW_FACTOR`], and `skip` holds it until night shift ends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NightShiftMode {
    #[default]
    Run,
    Slow,
    Skip,
}

impl NightShiftMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Slow => "slow",
            Self::Skip => "skip",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        NIGHT_SHIFT_MODES
            .iter()
            .copied()
            .find(|m| m.as_str() == value)
    }
}

pub const NIGHT_SHIFT_MODES: [NightShiftMode; 3] = [
    NightShiftMode::Run,
    NightShiftMode::Slow,
    NightShiftMode::Skip,
];

/// How much longer a `nightShift: slow` routine waits between runs at night.
pub const NIGHT_SLOW_FACTOR: f64 = 4.0;

/// One of a routine's settings: text or a list of text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConfigValue {
    Text(String),
    List(Vec<String>),
}

impl ConfigValue {
    fn trimmed(&self) -> Self {
        match self {
            Self::Text(t) => Self::Text(t.trim().to_string()),
            Self::List(items) => Self::List(items.iter().map(|i| i.trim().to_string()).collect()),
        }
    }

    fn texts(&self) -> Vec<&str> {
        match self {
            Self::Text(t) => vec![t.as_str()],
            Self::List(items) => items.iter().map(String::as_str).collect(),
        }
    }
}

/// A routine's `config:` map, handed to the pass as data beside the body.
pub type RoutineConfig = BTreeMap<String, ConfigValue>;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Routine {
    pub name: String,
    pub description: String,
    /// The file body: what the pass is told to do.
    pub prompt: String,
    /// The least time between two runs, in minutes.
    pub every_minutes: i64,
    /// Only offered within the user's working hours.
    pub working_hours_only: bool,
    /// Whether it runs, once [`with_switches`] has applied the user's switch.
    /// Straight from the loader it equals `enabled_by_default`.
    pub enabled: bool,
    /// The file's `enabled`: on unless it says otherwise. Shipped routines
    /// that need setup ship off.
    pub enabled_by_default: bool,
    /// Tools the routine wants ready, as written in the file: a bare tool name
    /// or a registry id. They are mounted for the pass; calling one still goes
    /// through the pass's approval rules.
    pub tools: Vec<String>,
    pub config: RoutineConfig,
    /// What it does during night shift.
    pub night_shift: NightShiftMode,
    /// Ad hoc work the user wants done when a pass has room. Offered until a
    /// pass reports it done, then its file is deleted.
    pub once: bool,
    pub source: RoutineSource,
    /// Where it was read from: a shipped path, or the user's file.
    pub path: String,
    /// The user's file's mtime. A `once` routine is due until a pass that
    /// started after this reports it done, so a name reused for a new one-off
    /// isn't held back by the old one's history. `None` for a shipped routine.
    pub written_at: Option<Timestamp>,
}

impl Routine {
    /// The config as JSON, as the pass prompt shows it.
    pub fn config_json(&self) -> Map<String, Value> {
        self.config
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::to_value(v).unwrap_or(Value::Null)))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoutineProblem {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineCatalog {
    pub routines: Vec<Routine>,
    pub problems: Vec<RoutineProblem>,
    /// Directory user routines are read from, so the UI can name it.
    pub user_dir: PathBuf,
}

/// The routine that takes over reading Slack from a pass's Messages step when it is on.
pub const SLACK_WATCHER: &str = "slack-watcher";

macro_rules! builtin {
    ($name:literal) => {
        (
            concat!("routines/", $name, ".md"),
            include_str!(concat!("routines/", $name, ".md")),
        )
    };
}

const BUILTIN_FILES: [(&str, &str); 10] = [
    builtin!("generation-reflection"),
    builtin!("meeting-alarms"),
    builtin!("meeting-notes"),
    builtin!("meeting-times"),
    builtin!("email-drafts"),
    builtin!("message-people"),
    builtin!("offer-help"),
    builtin!("slack-watcher"),
    builtin!("review-prep"),
    builtin!("review-reflection"),
];

/// `~/.yarvis/routines`, or `YARVIS_ROUTINES_DIR` so a second instance can
/// point elsewhere.
pub fn default_routines_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("YARVIS_ROUTINES_DIR") {
        return PathBuf::from(dir);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(".yarvis")
        .join("routines")
}

/// Where user routines are read from, and the catalogue loaded from it.
/// Cached so a pass doesn't re-read the folder; every write here reloads it.
#[derive(Clone)]
pub struct Routines {
    pub dir: PathBuf,
    cache: Arc<Mutex<Option<Arc<RoutineCatalog>>>>,
}

impl Default for Routines {
    fn default() -> Self {
        Self::with_dir(default_routines_dir())
    }
}

impl Routines {
    /// Routines read from `dir`, for tests and a second instance.
    pub fn with_dir(dir: PathBuf) -> Self {
        Self {
            dir,
            cache: Arc::default(),
        }
    }
}

/// A name is a filename and what `finish_pass` reports back, so it stays to the shape of both.
pub const NAME_PATTERN: &str = "^[a-z0-9][a-z0-9-]{0,63}$";

/// A routine's `every`, as the files and the tools that write them accept it.
pub const EVERY_PATTERN: &str = r"^\d+[mhd]$";

static NAME_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(NAME_PATTERN).unwrap());
/// A tool is a bare name or a registry id such as `mcp:<server id>:<tool>`.
static TOOL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.:-]{1,200}$").unwrap());
static CONFIG_KEY_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z][A-Za-z0-9_-]{0,63}$").unwrap());

pub fn is_routine_name(name: &str) -> bool {
    NAME_RE.is_match(name)
}

const KNOWN_KEYS: [&str; 9] = [
    "name",
    "description",
    "every",
    "workingHours",
    "enabled",
    "once",
    // These hand the pass more than the body: tools to mount and settings to read.
    "tools",
    "config",
    "nightShift",
];

/// How long a routine a pass was given but didn't finish waits before it is
/// given again, at most. Without it a routine that keeps failing would be
/// given to every pass and take a slot from the routines that work.
const RETRY_AFTER_MINUTES: i64 = 60;

/// A one-off has no cadence of its own; this only sets how long an unfinished one waits to be retried.
const ONCE_EVERY_MINUTES: i64 = RETRY_AFTER_MINUTES;

/// A routine is a few steps of a pass, not a toolbox.
const MAX_TOOLS: usize = 20;

const MAX_CONFIG_KEYS: usize = 20;

/// The config goes into the pass prompt beside the body, so it is held to a similar size.
const MAX_CONFIG_CHARS: usize = 2000;

/// The shortest cadence a file may ask for. Passes can be as little as 5
/// minutes apart, and a routine due on nearly every pass would take a slot
/// from every other one.
const MIN_EVERY_MINUTES: i64 = 15;

/// The longest cadence a file may ask for. A pass only looks this far back for
/// when each routine was last done, so the history it reads stays bounded.
pub const MAX_EVERY_MINUTES: i64 = 30 * 24 * 60;

/// A due routine's whole body goes into the pass prompt, so a routine stays to about a page.
const MAX_BODY_CHARS: usize = 4000;

/// Lengths counted as JavaScript's `length` counted them.
fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `30m`, `3h` or `1d`, in minutes.
pub fn parse_every(value: &str) -> Option<i64> {
    let text = value.trim().to_lowercase();
    let unit = match text.chars().last()? {
        'm' => 1,
        'h' => 60,
        'd' => 24 * 60,
        _ => return None,
    };
    let digits = text[..text.len() - 1].trim_end();
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i64>().ok()?.checked_mul(unit)
}

fn invalid(path: &str, message: impl Into<String>) -> FrontmatterError {
    FrontmatterError::new(path, message, Some(1))
}

pub fn parse_routine(
    path: &str,
    content: &str,
    source: RoutineSource,
    written_at: Option<Timestamp>,
) -> Result<Routine, FrontmatterError> {
    let doc = parse_document(path, content)?;
    let data = &doc.data;
    assert_known_keys(path, data, &KNOWN_KEYS)?;
    let once = as_boolean(path, data, "once")?.unwrap_or(false);
    // A one-off is finished by deleting its file, which a shipped routine doesn't have.
    if once && source == RoutineSource::Builtin {
        return Err(invalid(path, "a shipped routine can't be a one-off"));
    }

    let name = as_required_string(path, data, "name")?;
    if !is_routine_name(&name) {
        return Err(invalid(
            path,
            "'name' must be lowercase letters, digits and hyphens",
        ));
    }
    let description = as_required_string(path, data, "description")?;
    if doc.body.trim().is_empty() {
        return Err(invalid(
            path,
            "the body is what the pass is told to do and cannot be empty",
        ));
    }
    if js_len(&doc.body) > MAX_BODY_CHARS {
        return Err(invalid(
            path,
            format!("the body cannot be longer than {MAX_BODY_CHARS} characters"),
        ));
    }
    let every_minutes = if once && !data.contains_key("every") {
        Some(ONCE_EVERY_MINUTES)
    } else {
        parse_every(&as_required_string(path, data, "every")?)
    };
    let Some(every_minutes) = every_minutes else {
        return Err(invalid(
            path,
            "'every' must be a duration such as 30m, 3h or 1d",
        ));
    };
    if every_minutes < MIN_EVERY_MINUTES {
        return Err(invalid(
            path,
            format!("'every' cannot be shorter than {MIN_EVERY_MINUTES}m"),
        ));
    }
    if every_minutes > MAX_EVERY_MINUTES {
        return Err(invalid(
            path,
            format!(
                "'every' cannot be longer than {}d",
                MAX_EVERY_MINUTES / (24 * 60)
            ),
        ));
    }

    let enabled_by_default = as_boolean(path, data, "enabled")?.unwrap_or(true);
    Ok(Routine {
        name,
        description,
        prompt: doc.body.clone(),
        every_minutes,
        working_hours_only: as_boolean(path, data, "workingHours")?.unwrap_or(false),
        enabled: enabled_by_default,
        enabled_by_default,
        tools: parse_tools(path, data)?,
        config: parse_config(path, data.get("config"))?,
        night_shift: parse_night_shift(path, data)?,
        once,
        source,
        path: path.to_string(),
        written_at,
    })
}

fn parse_tools(path: &str, data: &Map<String, Value>) -> Result<Vec<String>, FrontmatterError> {
    let mut seen = HashSet::new();
    let tools: Vec<String> = as_list(path, data, "tools")?
        .unwrap_or_default()
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .collect();
    if tools.len() > MAX_TOOLS {
        return Err(invalid(
            path,
            format!("'tools' can name at most {MAX_TOOLS} tools"),
        ));
    }
    let bad: Vec<&str> = tools
        .iter()
        .filter(|t| !TOOL_RE.is_match(t))
        .map(String::as_str)
        .collect();
    if !bad.is_empty() {
        return Err(invalid(
            path,
            format!(
                "'tools' must be tool names or ids, with no spaces: {}",
                bad.join(", ")
            ),
        ));
    }
    Ok(tools)
}

/// Text, numbers and true/false all become text: `channel: 123` is a name, not arithmetic.
fn scalar_to_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn parse_config_value(path: &str, key: &str, raw: &Value) -> Result<ConfigValue, FrontmatterError> {
    if let Value::Array(items) = raw {
        return items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                scalar_to_text(item).ok_or_else(|| {
                    invalid(path, format!("'config.{key}' item {} must be text", i + 1))
                })
            })
            .collect::<Result<Vec<_>, _>>()
            .map(ConfigValue::List);
    }
    scalar_to_text(raw).map(ConfigValue::Text).ok_or_else(|| {
        invalid(
            path,
            format!("'config.{key}' must be text or a list of text"),
        )
    })
}

/// `config:` is a flat map of settings the body refers to, such as the Slack
/// channels to watch. A nested map is refused: the pass reads these as
/// values, and a structure deep enough to need nesting belongs in the body.
fn parse_config(path: &str, value: Option<&Value>) -> Result<RoutineConfig, FrontmatterError> {
    let entries = match value {
        None | Some(Value::Null) => return Ok(RoutineConfig::new()),
        Some(Value::Object(map)) => map,
        Some(_) => return Err(invalid(path, "'config' must be a map of names to values")),
    };
    if entries.len() > MAX_CONFIG_KEYS {
        return Err(invalid(
            path,
            format!("'config' can have at most {MAX_CONFIG_KEYS} keys"),
        ));
    }
    let mut config = RoutineConfig::new();
    for (key, raw) in entries {
        if !CONFIG_KEY_RE.is_match(key) {
            return Err(invalid(
                path,
                format!(
                    "'config' key '{key}' must start with a letter and use letters, digits, '_' or '-'"
                ),
            ));
        }
        config.insert(key.clone(), parse_config_value(path, key, raw)?);
    }
    let size = serde_json::to_string(&config).map_or(0, |s| js_len(&s));
    if size > MAX_CONFIG_CHARS {
        return Err(invalid(
            path,
            format!("'config' cannot be longer than {MAX_CONFIG_CHARS} characters"),
        ));
    }
    Ok(config)
}

fn parse_night_shift(
    path: &str,
    data: &Map<String, Value>,
) -> Result<NightShiftMode, FrontmatterError> {
    match data.get("nightShift") {
        None => Ok(NightShiftMode::Run),
        Some(Value::String(s)) if NightShiftMode::parse(s).is_some() => {
            Ok(NightShiftMode::parse(s).unwrap_or_default())
        }
        Some(_) => Err(invalid(path, "'nightShift' must be run, slow or skip")),
    }
}

/// Loads every routine from the shipped files and `dir`. A user file replaces
/// a shipped one of the same name outright.
pub async fn load_routines(dir: &Path) -> RoutineCatalog {
    let mut problems = Vec::new();
    let mut by_name: BTreeMap<String, Routine> = BTreeMap::new();

    // Both kinds of file go through one closure: a file that couldn't be read
    // arrives as its error, which already names the path.
    let mut add =
        |path: String, content: Result<&str, String>, source: RoutineSource, written_at| {
            let parsed = content.and_then(|content| {
                parse_routine(&path, content, source, written_at).map_err(|e| e.to_string())
            });
            match parsed {
                // Two of the user's own files can't both win, so the second is reported, not loaded.
                Ok(routine)
                    if source == RoutineSource::User
                        && by_name
                            .get(&routine.name)
                            .is_some_and(|r| r.source == RoutineSource::User) =>
                {
                    problems.push(RoutineProblem {
                        message: format!("{path}: another file already defines '{}'", routine.name),
                        path,
                    });
                }
                Ok(routine) => {
                    by_name.insert(routine.name.clone(), routine);
                }
                Err(message) => problems.push(RoutineProblem { path, message }),
            }
        };

    for (path, content) in BUILTIN_FILES {
        add(path.to_string(), Ok(content), RoutineSource::Builtin, None);
    }
    for file in read_markdown_dir(dir).await {
        match file {
            DefinitionFile::Read {
                path,
                content,
                modified_at,
            } => add(
                path.display().to_string(),
                Ok(&content),
                RoutineSource::User,
                Some(Timestamp(DateTime::<Utc>::from(modified_at))),
            ),
            DefinitionFile::Failed { path, error } => add(
                path.display().to_string(),
                Err(error),
                RoutineSource::User,
                None,
            ),
        }
    }

    RoutineCatalog {
        routines: by_name.into_values().collect(),
        problems,
        user_dir: dir.to_path_buf(),
    }
}

/// The catalogue, loaded on first use.
pub async fn routine_catalog(routines: &Routines) -> Arc<RoutineCatalog> {
    let mut cache = routines.cache.lock().await;
    if let Some(catalog) = cache.as_ref() {
        return catalog.clone();
    }
    let catalog = Arc::new(load_routines(&routines.dir).await);
    *cache = Some(catalog.clone());
    catalog
}

/// Drops the cache, for after a user edits a file.
pub async fn reload_routines(routines: &Routines) -> Arc<RoutineCatalog> {
    let mut cache = routines.cache.lock().await;
    let catalog = Arc::new(load_routines(&routines.dir).await);
    *cache = Some(catalog.clone());
    catalog
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewRoutine {
    pub name: String,
    pub description: String,
    /// Required unless `once` is set.
    pub every: Option<String>,
    pub working_hours: bool,
    pub night_shift: NightShiftMode,
    pub tools: Vec<String>,
    pub config: RoutineConfig,
    pub once: bool,
    pub body: String,
}

/// Why a routine file couldn't be written or changed.
#[derive(Debug, thiserror::Error)]
pub enum RoutineFileError {
    /// A refusal to show the user or the model as is.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Settings(#[from] SectionError),
}

fn refused(message: impl Into<String>) -> RoutineFileError {
    RoutineFileError::Refused(message.into())
}

/// The file a [`NewRoutine`] is written as. Keys left at their default are left out.
fn routine_file_content(input: &NewRoutine, enabled_by_default: bool) -> String {
    let mut frontmatter = serde_yaml_ng::Mapping::new();
    let mut put = |key: &str, value: serde_yaml_ng::Value| {
        frontmatter.insert(key.into(), value);
    };
    put("name", input.name.clone().into());
    put("description", input.description.clone().into());
    if let Some(every) = input.every.as_ref().filter(|e| !e.is_empty()) {
        put("every", every.clone().into());
    }
    if input.once {
        put("once", true.into());
    }
    if input.working_hours {
        put("workingHours", true.into());
    }
    if input.night_shift != NightShiftMode::Run {
        put("nightShift", input.night_shift.as_str().into());
    }
    if !enabled_by_default {
        put("enabled", false.into());
    }
    if !input.tools.is_empty() {
        put(
            "tools",
            serde_yaml_ng::to_value(&input.tools).unwrap_or_default(),
        );
    }
    if !input.config.is_empty() {
        put(
            "config",
            serde_yaml_ng::to_value(&input.config).unwrap_or_default(),
        );
    }
    let yaml = serde_yaml_ng::to_string(&frontmatter).unwrap_or_default();
    format!("---\n{yaml}---\n\n{}\n", input.body.trim())
}

/// The user's routines folder, created if missing. A symlinked folder is
/// refused: the loader skips one, so a file written through it would never load.
fn ensure_routines_dir(dir: &Path) -> Result<(), RoutineFileError> {
    std::fs::create_dir_all(dir)?;
    if std::fs::symlink_metadata(dir)?.file_type().is_symlink() {
        return Err(refused(format!("{} is a symlink", dir.display())));
    }
    Ok(())
}

/// Writes a new file, failing if anything is already at `path`, symlinks included.
fn create_file(path: &Path, content: &str) -> Result<(), RoutineFileError> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                refused(format!("{} already exists", path.display()))
            } else {
                e.into()
            }
        })?;
    file.write_all(content.as_bytes())?;
    Ok(())
}

/// Replaces a file whole: written beside it under a name the loader skips,
/// then renamed over it, so a pass loading mid-write never reads half a routine.
fn replace_file(path: &Path, content: &str) -> Result<(), RoutineFileError> {
    let stamp = Utc::now().timestamp_millis();
    let temp = PathBuf::from(format!(
        "{}.{}.{stamp}.tmp",
        path.display(),
        std::process::id()
    ));
    create_file(&temp, content)?;
    if let Err(e) = std::fs::rename(&temp, path) {
        let _ = std::fs::remove_file(&temp);
        return Err(e.into());
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, RoutineFileError> + Send + 'static,
) -> Result<T, RoutineFileError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| RoutineFileError::Io(std::io::Error::other(e)))?
}

/// Writes a routine to `<dir>/<name>.md` and reloads the catalogue, so the
/// next pass can be given it.
///
/// Without `replace`, a name already in use, shipped or the user's, is
/// refused: a pass's proposal is approved as a new routine, not a change to
/// one the user has. With it, the user's own file of that name is rewritten,
/// and a shipped routine gets a file of the user's that replaces it.
pub async fn write_routine_file(
    routines: &Routines,
    settings: &SettingsStore,
    input: &NewRoutine,
    replace: bool,
) -> Result<PathBuf, RoutineFileError> {
    // A routine is read by every pass unfenced; invisible text would reach them unseen.
    let config_texts = input.config.values().flat_map(ConfigValue::texts);
    if [input.description.as_str(), input.body.as_str()]
        .into_iter()
        .chain(config_texts)
        .any(has_invisible_chars)
    {
        return Err(refused(
            "the description, body or config contains invisible characters",
        ));
    }
    let dir = routines.dir.clone();
    blocking(move || ensure_routines_dir(&dir)).await?;
    let catalog = routine_catalog(routines).await;
    let existing = catalog.routines.iter().find(|r| r.name == input.name);
    if existing.is_some() && !replace {
        return Err(refused(format!(
            "a routine named '{}' already exists",
            input.name
        )));
    }
    let rewrites_user_file = existing.is_some_and(|r| r.source == RoutineSource::User);
    let path = match existing {
        Some(r) if rewrites_user_file => PathBuf::from(&r.path),
        _ => routines.dir.join(format!("{}.md", input.name)),
    };
    // A file that starts the routine off keeps saying so: turning it on is its own approval.
    let content = routine_file_content(input, existing.is_none_or(|r| r.enabled_by_default));
    let path_text = path.display().to_string();
    let parsed = parse_routine(&path_text, &content, RoutineSource::User, None)
        .map_err(|e| refused(e.to_string()))?;
    // What was approved has to be what passes read. A value whose text the
    // file format could misread, such as a `---` line in a config value ending
    // the frontmatter early, would otherwise move into the unfenced body.
    let config: RoutineConfig = input
        .config
        .iter()
        .map(|(k, v)| (k.clone(), v.trimmed()))
        .collect();
    if parsed.prompt != input.body.trim()
        || parsed.description != input.description.trim()
        || parsed.config != config
    {
        return Err(refused(
            "the routine wouldn't read back as written; keep each config value on one line",
        ));
    }
    let target = path.clone();
    blocking(move || {
        if rewrites_user_file {
            replace_file(&target, &content)
        } else {
            create_file(&target, &content)
        }
    })
    .await?;
    // A new routine starts with its file's default, not a switch left by an old one of the name.
    if existing.is_none() {
        clear_routine_switches(settings, std::slice::from_ref(&input.name)).await?;
    }
    reload_routines(routines).await;
    Ok(path)
}

/// Each routine with `enabled` set from the user's switches in the heads-down
/// settings, falling back to its file's default. Switches for routines that
/// didn't load are ignored.
pub fn with_switches(routines: &[Routine], switches: &BTreeMap<String, bool>) -> Vec<Routine> {
    routines
        .iter()
        .map(|r| Routine {
            enabled: routine_switch(switches, &r.name).unwrap_or(r.enabled_by_default),
            ..r.clone()
        })
        .collect()
}

/// Turns a routine on or off in the heads-down settings. Its file is left alone.
pub async fn set_routine_enabled(
    routines: &Routines,
    settings: &SettingsStore,
    name: &str,
    enabled: bool,
) -> Result<bool, RoutineFileError> {
    if !routine_catalog(routines)
        .await
        .routines
        .iter()
        .any(|r| r.name == name)
    {
        return Err(refused(format!("no routine named '{name}'")));
    }
    set_routine_switch(settings, name, enabled).await?;
    Ok(enabled)
}

/// Deletes the user's own routine file. A file that replaced a shipped routine
/// leaves the shipped one in its place. Shipped routines can only be turned off.
pub async fn delete_routine_file(routines: &Routines, name: &str) -> Result<(), RoutineFileError> {
    let catalog = routine_catalog(routines).await;
    let Some(routine) = catalog.routines.iter().find(|r| r.name == name) else {
        return Err(refused(format!("no routine named '{name}'")));
    };
    if routine.source != RoutineSource::User {
        return Err(refused("a shipped routine can only be turned off"));
    }
    let path = PathBuf::from(&routine.path);
    blocking(move || match std::fs::remove_file(&path) {
        // Already gone, say removed by hand since the last reload: that is what was asked for.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => Ok(other?),
    })
    .await?;
    reload_routines(routines).await;
    Ok(())
}

/// Deletes the files of one-off routines a pass reported done. One rewritten
/// after the pass started is kept, since the pass did the old version. A file
/// that can't be deleted is only logged: [`due_routines`] already holds a
/// one-off back once a pass that started after it was written has done it.
pub async fn remove_finished_once_routines(
    routines: &Routines,
    settings: &SettingsStore,
    done: &[String],
    pass_started_at: DateTime<Utc>,
) -> Result<Vec<String>, RoutineFileError> {
    if done.is_empty() {
        return Ok(Vec::new());
    }
    let catalog = routine_catalog(routines).await;
    let finished: Vec<(String, PathBuf)> = catalog
        .routines
        .iter()
        .filter(|r| {
            r.once
                && r.source == RoutineSource::User
                && done.contains(&r.name)
                && r.written_at.is_some_and(|at| at.0 <= pass_started_at)
        })
        .map(|r| (r.name.clone(), PathBuf::from(&r.path)))
        .collect();
    let removed = blocking(move || {
        let mut removed = Vec::new();
        for (name, path) in finished {
            // The catalogue may predate an edit made by hand during the pass, so the file itself decides.
            let result = std::fs::symlink_metadata(&path)
                .and_then(|meta| meta.modified())
                .and_then(|mtime| {
                    if DateTime::<Utc>::from(mtime) > pass_started_at {
                        return Ok(false);
                    }
                    std::fs::remove_file(&path).map(|()| true)
                });
            match result {
                Ok(true) => removed.push(name),
                Ok(false) => {}
                Err(e) => tracing::error!(
                    "[heads-down] couldn't remove finished one-off routine {}: {e}",
                    path.display()
                ),
            }
        }
        Ok(removed)
    })
    .await?;
    if !removed.is_empty() {
        clear_routine_switches(settings, &removed).await?;
        reload_routines(routines).await;
    }
    Ok(removed)
}

#[derive(Debug, Clone)]
pub struct DueInput<'a> {
    pub routines: &'a [Routine],
    /// When the last pass to report each routine done started, by name.
    /// Missing means not done in the last 30 days.
    pub last_done: &'a HashMap<String, DateTime<Utc>>,
    /// When the last pass given each routine started, done or not, by name.
    pub last_offered: &'a HashMap<String, DateTime<Utc>>,
    pub now: DateTime<Utc>,
    pub within_working_hours: bool,
    /// Whether it is night shift now; each routine's `night_shift` decides what that means for it.
    pub during_night_shift: bool,
    /// The most routines one pass takes on.
    pub limit: usize,
}

/// The routines a pass should take on: enabled, allowed at this hour, and at
/// least their cadence since they were last done. When more are due than the
/// limit, the most overdue go first, counted in cadences missed rather than
/// minutes: an hourly routine last done 2 hours ago is 2 cadences overdue and
/// goes before a daily one last done 26 hours ago (about 1.08), even though
/// the daily one has waited longer. One not done in the last 30 days goes
/// first of all. The rest stay due and get the next pass. One a pass was given
/// and didn't finish waits its cadence or an hour, whichever is shorter,
/// before it is given again. A one-off is due until a pass that started after
/// its file was written reports it done.
pub fn due_routines(input: &DueInput) -> Vec<Routine> {
    let timing = Timing(input);
    let mut due: Vec<(&Routine, f64)> = input
        .routines
        .iter()
        .filter(|r| hold_reason(r, input, &timing).is_none())
        .map(|r| (r, timing.cadences_since_done(r)))
        .filter(|(_, overdue)| *overdue >= 1.0)
        .collect();
    due.sort_by(|(a, a_overdue), (b, b_overdue)| {
        b_overdue
            .total_cmp(a_overdue)
            .then_with(|| a.name.cmp(&b.name))
    });
    due.into_iter()
        .take(input.limit)
        .map(|(r, _)| r.clone())
        .collect()
}

/// The clock arithmetic [`due_routines`] and [`routine_schedules`] share.
struct Timing<'a, 'b>(&'a DueInput<'b>);

impl Timing<'_, '_> {
    fn minutes_since(&self, at: DateTime<Utc>) -> f64 {
        (self.0.now - at).num_milliseconds() as f64 / 60_000.0
    }

    fn cadence(&self, routine: &Routine) -> f64 {
        let every = routine.every_minutes as f64;
        if self.0.during_night_shift && routine.night_shift == NightShiftMode::Slow {
            every * NIGHT_SLOW_FACTOR
        } else {
            every
        }
    }

    /// Done by a pass that started after a one-off's file was written:
    /// finished, whatever the clock says.
    fn once_finished(&self, routine: &Routine) -> bool {
        match (self.0.last_done.get(&routine.name), routine.written_at) {
            (Some(last), Some(written)) => *last >= written.0,
            _ => false,
        }
    }

    fn cadences_since_done(&self, routine: &Routine) -> f64 {
        if routine.once {
            return if self.once_finished(routine) {
                0.0
            } else {
                f64::INFINITY
            };
        }
        match self.0.last_done.get(&routine.name) {
            Some(last) => self.minutes_since(*last) / self.cadence(routine),
            None => f64::INFINITY,
        }
    }

    /// When a routine a pass was given but didn't finish may be given again,
    /// or `None` when it isn't waiting.
    fn retry_at(&self, routine: &Routine) -> Option<DateTime<Utc>> {
        let offered = *self.0.last_offered.get(&routine.name)?;
        if self
            .0
            .last_done
            .get(&routine.name)
            .is_some_and(|done| *done >= offered)
        {
            return None;
        }
        let wait = routine.every_minutes.min(RETRY_AFTER_MINUTES);
        (self.minutes_since(offered) < wait as f64).then(|| offered + Duration::minutes(wait))
    }
}

/// Why a routine can't be given to a pass right now, whether or not it is due:
/// turned off, or held by working hours, night shift or a retry wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RoutineHold {
    Off,
    WorkingHours,
    NightShift,
    Retry,
}

fn hold_reason(routine: &Routine, input: &DueInput, timing: &Timing) -> Option<RoutineHold> {
    if !routine.enabled {
        return Some(RoutineHold::Off);
    }
    if !input.within_working_hours && routine.working_hours_only {
        return Some(RoutineHold::WorkingHours);
    }
    if input.during_night_shift && routine.night_shift == NightShiftMode::Skip {
        return Some(RoutineHold::NightShift);
    }
    if timing.retry_at(routine).is_some() {
        return Some(RoutineHold::Retry);
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineSchedule {
    /// Whether the next pass, if it started now, would be given it.
    pub next_pass: bool,
    /// Due now but past the per-pass limit, so it waits for a later pass.
    pub queued: bool,
    /// When it next comes due by its cadence, or when a failed one may be
    /// retried. Now or earlier when it is already due. `None` when it never
    /// will again: off, or a one-off already done.
    pub due_at: Option<Timestamp>,
    pub held_by: Option<RoutineHold>,
}

/// Where each routine stands, for the Heads down page: whether the next pass
/// would take it, and if not, why and when. Uses the same rules as [`due_routines`].
pub fn routine_schedules(input: &DueInput) -> BTreeMap<String, RoutineSchedule> {
    let timing = Timing(input);
    let next_pass: HashSet<String> = due_routines(input).into_iter().map(|r| r.name).collect();
    let mut schedules = BTreeMap::new();
    for routine in input.routines {
        let hold = hold_reason(routine, input, &timing);
        let due = timing.cadences_since_done(routine) >= 1.0;
        let last = input.last_done.get(&routine.name);
        let due_at = if !routine.enabled || (routine.once && timing.once_finished(routine)) {
            None
        } else if hold == Some(RoutineHold::Retry) {
            timing.retry_at(routine)
        } else if let (false, Some(last)) = (routine.once, last) {
            let cadence_ms = (timing.cadence(routine) * 60_000.0).round() as i64;
            Some(*last + Duration::milliseconds(cadence_ms))
        } else {
            Some(input.now)
        };
        let in_next = next_pass.contains(&routine.name);
        schedules.insert(
            routine.name.clone(),
            RoutineSchedule {
                next_pass: in_next,
                queued: hold.is_none() && due && !in_next,
                due_at: due_at.map(Timestamp),
                held_by: hold,
            },
        );
    }
    schedules
}

/// A registry row, as much of it as matching a routine's tools needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRow {
    pub id: String,
    pub name: String,
    pub policy: ToolPolicy,
}

impl From<&RegistryTool> for ToolRow {
    fn from(tool: &RegistryTool) -> Self {
        Self {
            id: tool.id.clone(),
            name: tool.name.clone(),
            policy: tool.policy,
        }
    }
}

/// One entry of a routine's `tools:`, and the registry tools it matched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutineToolMatch {
    pub tool: String,
    pub matched_ids: Vec<String>,
    /// Why nothing matched, or `None` when something did.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoutineTools {
    /// Registry ids to mount for the pass, across every routine given to it.
    pub ids: Vec<String>,
    pub by_routine: HashMap<String, Vec<RoutineToolMatch>>,
}

fn tool_problem(
    found: &[&ToolRow],
    usable: &[&ToolRow],
    refused: &HashSet<String>,
) -> Option<String> {
    if found.is_empty() {
        return Some("no tool by that name is installed".into());
    }
    if usable.is_empty() {
        return Some("turned off in the Tool manager".into());
    }
    if usable.len() > 1 {
        let ids: Vec<&str> = usable.iter().map(|row| row.id.as_str()).collect();
        return Some(format!(
            "{} tools have that name; name one by its id: {}",
            usable.len(),
            ids.join(", ")
        ));
    }
    if refused.contains(&usable[0].id) {
        return Some("not available in heads-down mode".into());
    }
    None
}

/// Matches each routine's `tools:` against the tool registry. A registry id
/// matches itself; a bare name matches the one tool of that name. A name two
/// tools share (two MCP servers, or a server shadowing a built-in) mounts
/// neither, since an unattended pass would have to guess which one the file
/// meant. A disabled tool isn't mounted, the same rule `mount_tools` follows,
/// so a routine gets no tool a pass couldn't mount on its own. `refused` holds
/// the registry ids a pass may never call, reported rather than mounted.
pub fn resolve_routine_tools(
    routines: &[Routine],
    registry: &[ToolRow],
    refused: &HashSet<String>,
) -> RoutineTools {
    let mut ids: Vec<String> = Vec::new();
    let mut by_routine = HashMap::new();
    for routine in routines {
        let matches: Vec<RoutineToolMatch> = routine
            .tools
            .iter()
            .map(|tool| {
                let found: Vec<&ToolRow> = registry
                    .iter()
                    .filter(|row| row.id == *tool || row.name == *tool)
                    .collect();
                let usable: Vec<&ToolRow> = found
                    .iter()
                    .copied()
                    .filter(|row| row.policy != ToolPolicy::Disabled)
                    .collect();
                let problem = tool_problem(&found, &usable, refused);
                let matched_ids: Vec<String> = if problem.is_some() {
                    Vec::new()
                } else {
                    usable.iter().map(|row| row.id.clone()).collect()
                };
                for id in &matched_ids {
                    if !ids.contains(id) {
                        ids.push(id.clone());
                    }
                }
                RoutineToolMatch {
                    tool: tool.clone(),
                    matched_ids,
                    problem,
                }
            })
            .collect();
        if !matches.is_empty() {
            by_routine.insert(routine.name.clone(), matches);
        }
    }
    RoutineTools { ids, by_routine }
}

#[cfg(test)]
mod tests;
