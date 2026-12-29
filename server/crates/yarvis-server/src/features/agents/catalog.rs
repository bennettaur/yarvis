//! The catalogue of specialists the orchestrator can delegate to.
//!
//! A specialist is a markdown file: YAML frontmatter for the configuration
//! (tools, model, step budget) and the body as its system prompt. The shipped
//! ones are embedded with `include_str!`, so they are reviewable in git and
//! travel inside the binary; anything in `~/.yarvis/agents/*.md` loads beside
//! them and wins on a name collision. A user file can instead `extends:` a
//! shipped one, adding tools and instructions to it.
//!
//! Files rather than rows mean a shipped prompt improves with the app while a
//! definition the user wrote stays theirs, with no seed-once rule and nothing
//! to reset.
//!
//! Deliberately not read: anything inside a workspace or repo. A definition
//! carries a system prompt and a tool list, so a repo that could contribute one
//! could hand the agent instructions and the means to act on them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use yarvis_llm::complexity::ComplexityTier;
use yarvis_llm::effort::ReasoningEffort;

use super::decide::{CHOICE_PATTERN, MAX_INSTRUCTIONS_CHARS};
use super::frontmatter::{
    DefinitionFile, FrontmatterError, as_boolean, as_integer, as_list, as_required_string,
    as_string, assert_known_keys, parse_document, read_markdown_dir,
};

/// Where a definition came from, which is also its precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpecialistSource {
    Builtin,
    User,
}

/// `Task`: a delegated run with tools that answers in text. `Decision`: one
/// call to the decision model that picks one of a set of options
/// (`agents::decide`), with no tools and no model of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SpecialistKind {
    Task,
    Decision,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpecialistDefinition {
    pub name: String,
    pub description: String,
    pub kind: SpecialistKind,
    /// The file body: this specialist's system prompt.
    pub prompt: String,
    /// A decision specialist's fixed options, for one whose caller doesn't
    /// supply them.
    pub choices: Vec<String>,
    /// Bare built-in tool names, as written in the file.
    pub tools: Vec<String>,
    /// Tools it may use without the user approving the call; a subset of `tools`.
    pub unattended: Vec<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    /// A complexity tier to resolve its model from, in place of a literal `model:`.
    pub complexity_tier: Option<ComplexityTier>,
    /// How hard its model thinks, when that model is tagged `reasoning`. Set
    /// with a complexity tier, it overrides the tier's own effort.
    pub effort: Option<ReasoningEffort>,
    pub max_steps: u64,
    /// How long a run may take. A scheduled job uses its own limit instead.
    pub max_minutes: u64,
    pub enabled: bool,
    pub source: SpecialistSource,
    /// Absolute path for a user definition; the module-relative name for a
    /// shipped one.
    pub path: String,
    /// For a user file that extends a built-in: the built-in's name. The
    /// definition is the built-in with this file's tools added and its body
    /// appended.
    pub extends: Option<String>,
    /// The tools an extending file added to the built-in's.
    pub added_tools: Vec<String>,
}

/// A file that couldn't be read as a definition, shown rather than skipped.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SpecialistProblem {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpecialistCatalog {
    pub specialists: Vec<SpecialistDefinition>,
    pub problems: Vec<SpecialistProblem>,
    /// Directory user definitions are read from, so the UI can name it.
    pub user_dir: String,
}

const DEFAULT_MAX_STEPS: u64 = 8;

/// Upper bound on a step budget a file may ask for.
pub const MAX_STEPS_CEILING: u64 = 30;

const DEFAULT_MAX_MINUTES: u64 = 2;

/// Upper bound on a time limit a file may ask for: a chat turn waits for the
/// run it delegated.
pub const MAX_MINUTES_CEILING: u64 = 15;

macro_rules! definition {
    ($name:literal) => {
        (
            concat!("definitions/", $name, ".md"),
            include_str!(concat!("definitions/", $name, ".md")),
        )
    };
}

/// The definitions this app ships.
const BUILTIN_FILES: &[(&str, &str)] = &[
    definition!("work-scout"),
    definition!("review-scout"),
    definition!("project-manager"),
    definition!("activity-consolidator"),
    definition!("session-summarizer"),
    definition!("workspace-recap"),
    definition!("ticket-drafter"),
    definition!("planner"),
    definition!("yarvis-guide"),
    definition!("deep-researcher"),
    definition!("complexity-router"),
    definition!("specialist-picker"),
    definition!("attention-triage"),
    definition!("memory-save"),
    definition!("memory-replace"),
    definition!("report-tripwire"),
    definition!("web-page-check"),
    definition!("offload-agent"),
];

/// `~/.yarvis/agents`, or `YARVIS_AGENTS_DIR` so a second instance can point
/// elsewhere.
pub fn default_agents_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("YARVIS_AGENTS_DIR") {
        return PathBuf::from(dir);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join(".yarvis")
        .join("agents")
}

/// A name is a filename and an identifier, so it keeps to the shape of both.
static NAME_PATTERN: std::sync::LazyLock<Regex> =
    std::sync::LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,63}$").unwrap());

/// Every key a definition may set. Checked because YAML can't: `tool:` for
/// `tools:` would otherwise load a specialist with no tools and no complaint.
const KNOWN_KEYS: &[&str] = &[
    "name",
    "description",
    "kind",
    "choices",
    "tools",
    "unattended",
    "model",
    "complexity",
    "effort",
    "maxSteps",
    "maxMinutes",
    "enabled",
    "extends",
];

/// What a file that extends a built-in may set. Anything else (the model, the
/// step budget, an `unattended` grant) changes what the built-in is, and takes
/// a file that replaces it whole.
const EXTENSION_KEYS: &[&str] = &["extends", "name", "tools", "enabled"];

/// Keys that configure a delegated run. A decision specialist refuses them,
/// so a file that sets one isn't read as having tools or a model it will
/// never get.
const TASK_ONLY_KEYS: &[&str] = &[
    "tools",
    "unattended",
    "model",
    "complexity",
    "maxSteps",
    "maxMinutes",
];

fn problem(path: &str, message: impl Into<String>) -> FrontmatterError {
    FrontmatterError::new(path, message, Some(1))
}

fn unknown_tools(
    path: &str,
    tools: &[String],
    known: &HashSet<String>,
) -> Result<(), FrontmatterError> {
    let unknown: Vec<&str> = tools
        .iter()
        .filter(|t| !known.contains(*t))
        .map(String::as_str)
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(problem(
            path,
            format!("unknown tool(s): {}", unknown.join(", ")),
        ))
    }
}

/// Turns one file into a definition. Tool names and keys are checked here
/// rather than at call time: a typo should be a problem the user is shown,
/// not a specialist that quietly runs with nine of its ten tools.
pub fn parse_specialist(
    path: &str,
    content: &str,
    source: SpecialistSource,
    known_tools: &HashSet<String>,
) -> Result<SpecialistDefinition, FrontmatterError> {
    let doc = parse_document(path, content)?;
    let data = &doc.data;
    let body = doc.body;
    assert_known_keys(path, data, KNOWN_KEYS)?;
    // A user's extending file goes to parse_extension, so only a shipped file
    // gets here with it.
    if data.contains_key("extends") {
        return Err(problem(path, "a shipped definition can't use 'extends'"));
    }

    let name = as_required_string(path, data, "name")?;
    if !NAME_PATTERN.is_match(&name) {
        return Err(problem(
            path,
            "'name' must be lowercase letters, digits and hyphens — it is a filename and a handle",
        ));
    }
    let description = as_required_string(path, data, "description")?;
    if body.trim().is_empty() {
        return Err(problem(
            path,
            "the body is the system prompt and cannot be empty",
        ));
    }

    let kind = match as_string(path, data, "kind")?.as_deref() {
        None | Some("task") => SpecialistKind::Task,
        Some("decision") => SpecialistKind::Decision,
        Some(_) => return Err(problem(path, "'kind' must be task or decision")),
    };
    if kind == SpecialistKind::Decision {
        if body.encode_utf16().count() > MAX_INSTRUCTIONS_CHARS {
            return Err(problem(
                path,
                format!(
                    "a decision specialist's prompt cannot exceed {MAX_INSTRUCTIONS_CHARS} characters, so it fits a small decision model's context"
                ),
            ));
        }
        let task_keys: Vec<&str> = TASK_ONLY_KEYS
            .iter()
            .copied()
            .filter(|k| data.contains_key(*k))
            .collect();
        if !task_keys.is_empty() {
            return Err(problem(
                path,
                format!(
                    "a decision specialist runs on the decision model with no tools, so it cannot set: {}",
                    task_keys.join(", ")
                ),
            ));
        }
    }
    let choices = as_list(path, data, "choices")?.unwrap_or_default();
    if !choices.is_empty() && kind != SpecialistKind::Decision {
        return Err(problem(path, "'choices' is only for a decision specialist"));
    }
    let bad_choices: Vec<&str> = choices
        .iter()
        .filter(|c| !CHOICE_PATTERN.is_match(c))
        .map(String::as_str)
        .collect();
    if !bad_choices.is_empty() {
        return Err(problem(
            path,
            format!(
                "choice(s) must be letters, digits, '_', '.' or '-': {}",
                bad_choices.join(", ")
            ),
        ));
    }

    let tools = as_list(path, data, "tools")?.unwrap_or_default();
    unknown_tools(path, &tools, known_tools)?;
    let unattended = as_list(path, data, "unattended")?.unwrap_or_default();
    let ungranted: Vec<&str> = unattended
        .iter()
        .filter(|t| !tools.contains(t))
        .map(String::as_str)
        .collect();
    if !ungranted.is_empty() {
        return Err(problem(
            path,
            format!(
                "'unattended' names tool(s) missing from 'tools': {}",
                ungranted.join(", ")
            ),
        ));
    }

    // `model: anthropic/claude-sonnet-5`, one field: a provider without a
    // model (or the reverse) can't resolve, so they are never usefully apart.
    let model_ref = as_string(path, data, "model")?;
    let (provider, model) = match &model_ref {
        None => (None, None),
        Some(r) => match r.split_once('/') {
            Some((p, m)) if !p.is_empty() && !m.is_empty() => {
                (Some(p.to_string()), Some(m.to_string()))
            }
            _ => {
                return Err(problem(
                    path,
                    "'model' must be written as <provider>/<model>",
                ));
            }
        },
    };

    // `complexity:` picks the model from the user's tier settings instead of
    // naming one, so a shipped definition follows those settings. Exclusive
    // with `model:`, so which one wins isn't left to resolve time.
    let complexity_tier = match as_string(path, data, "complexity")? {
        None => None,
        Some(_) if model_ref.is_some() => {
            return Err(problem(path, "'complexity' and 'model' cannot both be set"));
        }
        Some(tier) => Some(
            serde_json::from_value::<ComplexityTier>(Value::String(tier))
                .map_err(|_| problem(path, "'complexity' must be one of: low, medium, max"))?,
        ),
    };

    let effort = match as_string(path, data, "effort")? {
        None => None,
        Some(e) => Some(ReasoningEffort::parse(&e).ok_or_else(|| {
            let all: Vec<&str> = ReasoningEffort::ALL.iter().map(|e| e.as_str()).collect();
            problem(path, format!("'effort' must be one of: {}", all.join(", ")))
        })?),
    };

    let max_steps = as_integer(path, data, "maxSteps")?.unwrap_or(DEFAULT_MAX_STEPS);
    if max_steps > MAX_STEPS_CEILING {
        return Err(problem(
            path,
            format!("'maxSteps' cannot exceed {MAX_STEPS_CEILING}"),
        ));
    }

    let max_minutes = as_integer(path, data, "maxMinutes")?.unwrap_or(DEFAULT_MAX_MINUTES);
    if max_minutes > MAX_MINUTES_CEILING {
        return Err(problem(
            path,
            format!("'maxMinutes' cannot exceed {MAX_MINUTES_CEILING}"),
        ));
    }

    Ok(SpecialistDefinition {
        name,
        description,
        kind,
        prompt: body,
        choices,
        tools,
        unattended,
        provider,
        model,
        complexity_tier,
        effort,
        max_steps,
        max_minutes,
        enabled: as_boolean(path, data, "enabled")?.unwrap_or(true),
        source,
        path: path.to_string(),
        extends: None,
        added_tools: Vec::new(),
    })
}

/// A user file that adds to a built-in specialist rather than replacing it.
#[derive(Debug, Clone)]
pub struct SpecialistExtension {
    pub path: String,
    /// The built-in it adds to.
    pub base: String,
    pub tools: Vec<String>,
    /// Appended to the built-in's prompt. Empty when the file only adds tools.
    pub prompt: String,
    pub enabled: Option<bool>,
}

/// Whether a file's frontmatter extends a built-in.
pub fn is_extension(path: &str, content: &str) -> Result<bool, FrontmatterError> {
    Ok(parse_document(path, content)?.data.contains_key("extends"))
}

pub fn parse_extension(
    path: &str,
    content: &str,
    known_tools: &HashSet<String>,
) -> Result<SpecialistExtension, FrontmatterError> {
    let doc = parse_document(path, content)?;
    let data = &doc.data;
    assert_known_keys(path, data, EXTENSION_KEYS)?;
    let base = as_required_string(path, data, "extends")?;
    // The result keeps the built-in's name, so `name:` here can only repeat it.
    if let Some(name) = as_string(path, data, "name")?
        && name != base
    {
        return Err(problem(
            path,
            format!(
                "a file that extends '{base}' keeps its name, so 'name' must be '{base}' or left out"
            ),
        ));
    }
    let tools = as_list(path, data, "tools")?.unwrap_or_default();
    unknown_tools(path, &tools, known_tools)?;
    let enabled = as_boolean(path, data, "enabled")?;
    if tools.is_empty() && doc.body.trim().is_empty() && enabled.is_none() {
        return Err(problem(
            path,
            format!("extends '{base}' but adds no tools or instructions"),
        ));
    }
    Ok(SpecialistExtension {
        path: path.to_string(),
        base,
        tools,
        prompt: doc.body,
        enabled,
    })
}

/// The built-in with the extension's tools added and its body appended. Only
/// a built-in can be extended, so there is never a chain to follow. It must
/// be a task specialist: a decision specialist has no tools and a prompt
/// sized for a small decision model.
pub fn apply_extension(
    base: &SpecialistDefinition,
    extension: &SpecialistExtension,
) -> Result<SpecialistDefinition, FrontmatterError> {
    if base.kind != SpecialistKind::Task {
        return Err(problem(
            &extension.path,
            format!(
                "'{}' is a decision specialist, which can't be extended; replace it with a file of the same name",
                base.name
            ),
        ));
    }
    // Tools added beside a grant that writes outward with nobody approving
    // each call would run in that same unattended run. Replacing the file
    // makes the user restate the grant next to the tools.
    if !base.unattended.is_empty() {
        return Err(problem(
            &extension.path,
            format!(
                "'{}' acts unattended ({}), so it can't be extended; replace it with a file of the same name",
                base.name,
                base.unattended.join(", ")
            ),
        ));
    }
    let added_tools: Vec<String> = extension
        .tools
        .iter()
        .filter(|t| !base.tools.contains(t))
        .cloned()
        .collect();
    let prompt = if extension.prompt.trim().is_empty() {
        base.prompt.clone()
    } else {
        format!("{}\n\n{}", base.prompt, extension.prompt)
    };
    Ok(SpecialistDefinition {
        prompt,
        tools: base.tools.iter().chain(&added_tools).cloned().collect(),
        enabled: extension.enabled.unwrap_or(base.enabled),
        source: SpecialistSource::User,
        path: extension.path.clone(),
        extends: Some(base.name.clone()),
        added_tools,
        ..base.clone()
    })
}

/// Loads every definition. A user file with a shipped one's name replaces it
/// outright rather than merging: a half-overridden prompt would be neither
/// what the app ships nor what the user wrote. A file that wants to add to a
/// shipped one says so with `extends:`.
pub async fn load_catalog(dir: &Path, known_tools: &HashSet<String>) -> SpecialistCatalog {
    let mut problems = Vec::new();
    let mut by_name: HashMap<String, SpecialistDefinition> = HashMap::new();

    let mut add = |path: &str,
                   content: &str,
                   source: SpecialistSource,
                   problems: &mut Vec<SpecialistProblem>| {
        let result = parse_specialist(path, content, source, known_tools)
            .map_err(|e| e.to_string())
            .and_then(|definition| {
                // Two of the user's own files can't both win, so the second is
                // reported, not loaded.
                if source == SpecialistSource::User
                    && by_name
                        .get(&definition.name)
                        .is_some_and(|d| d.source == SpecialistSource::User)
                {
                    return Err(format!(
                        "{path}: another file already defines '{}'",
                        definition.name
                    ));
                }
                by_name.insert(definition.name.clone(), definition);
                Ok(())
            });
        if let Err(message) = result {
            problems.push(SpecialistProblem {
                path: path.to_string(),
                message,
            });
        }
    };

    for (path, content) in BUILTIN_FILES {
        add(path, content, SpecialistSource::Builtin, &mut problems);
    }
    let mut extensions = Vec::new();
    for file in read_markdown_dir(dir).await {
        let (path, content) = match file {
            DefinitionFile::Failed { path, error } => {
                problems.push(SpecialistProblem {
                    path: path.display().to_string(),
                    message: error,
                });
                continue;
            }
            DefinitionFile::Read { path, content, .. } => (path.display().to_string(), content),
        };
        let extension = is_extension(&path, &content).and_then(|is| {
            is.then(|| parse_extension(&path, &content, known_tools))
                .transpose()
        });
        match extension {
            Ok(Some(extension)) => extensions.push(extension),
            Ok(None) => add(&path, &content, SpecialistSource::User, &mut problems),
            Err(e) => problems.push(SpecialistProblem {
                path,
                message: e.to_string(),
            }),
        }
    }
    let builtin_names: HashSet<&str> = BUILTIN_FILES
        .iter()
        .filter_map(|(path, _)| {
            path.strip_prefix("definitions/")
                .and_then(|p| p.strip_suffix(".md"))
        })
        .collect();

    // After every replacement has loaded, so an extension can tell whether
    // its built-in is still the one in the catalogue whatever the file order.
    for extension in extensions {
        let result = match by_name.get(&extension.base) {
            Some(base) if builtin_names.contains(extension.base.as_str()) => {
                if base.extends.is_some() {
                    Err(FrontmatterError::new(
                        &extension.path,
                        format!(
                            "another file already extends '{}' ({})",
                            extension.base, base.path
                        ),
                        None,
                    ))
                } else if base.source != SpecialistSource::Builtin {
                    Err(FrontmatterError::new(
                        &extension.path,
                        format!(
                            "extends '{}', but {} replaces it. Extend the built-in or replace it, not both",
                            extension.base, base.path
                        ),
                        None,
                    ))
                } else {
                    apply_extension(base, &extension)
                }
            }
            // Not shipped at all, which also covers extending a user's own specialist.
            _ => Err(FrontmatterError::new(
                &extension.path,
                format!(
                    "extends '{}', which isn't a built-in specialist",
                    extension.base
                ),
                None,
            )),
        };
        match result {
            Ok(definition) => {
                by_name.insert(definition.name.clone(), definition);
            }
            Err(e) => problems.push(SpecialistProblem {
                path: extension.path.clone(),
                message: e.to_string(),
            }),
        }
    }

    let mut specialists: Vec<SpecialistDefinition> = by_name.into_values().collect();
    specialists.sort_by(|a, b| a.name.cmp(&b.name));
    SpecialistCatalog {
        specialists,
        problems,
        user_dir: dir.display().to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct SpecialistMatch {
    pub specialist: SpecialistDefinition,
    pub score: f64,
}

/// Ranks enabled task specialists against a description of the work, over
/// name and description only. Lexical rather than embedded, unlike the tool
/// registry: there are a handful of specialists, so the whole list fits in one
/// tool result and an embedding round trip would cost more than it buys.
pub fn search_specialists(
    specialists: &[SpecialistDefinition],
    query: &str,
    limit: usize,
) -> Vec<SpecialistMatch> {
    let query = query.to_lowercase();
    let terms: Vec<&str> = query
        .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit())
        .filter(|t| t.len() > 2)
        .collect();
    let candidates = specialists
        .iter()
        .filter(|s| s.enabled && s.kind == SpecialistKind::Task);
    if terms.is_empty() {
        return candidates
            .map(|s| SpecialistMatch {
                specialist: s.clone(),
                score: 0.0,
            })
            .collect();
    }
    let mut matches: Vec<SpecialistMatch> = candidates
        .filter_map(|s| {
            let haystack = format!("{} {}", s.name, s.description).to_lowercase();
            let name = s.name.to_lowercase();
            let hits = terms.iter().filter(|t| haystack.contains(*t)).count();
            // A name match is the strongest signal: it is what the user says
            // out loud ("ask the planner").
            let name_hits = terms.iter().filter(|t| name.contains(*t)).count();
            let score = hits as f64 / terms.len() as f64 + name_hits as f64;
            (score > 0.0).then(|| SpecialistMatch {
                specialist: s.clone(),
                score,
            })
        })
        .collect();
    matches.sort_by(|a, b| b.score.total_cmp(&a.score));
    matches.truncate(limit);
    matches
}

/// Resolves a name the way the user would write it, case-insensitively.
pub fn find_in<'a>(
    specialists: &'a [SpecialistDefinition],
    name: &str,
) -> Option<&'a SpecialistDefinition> {
    let wanted = name.trim().to_lowercase();
    specialists.iter().find(|s| s.name.to_lowercase() == wanted)
}
