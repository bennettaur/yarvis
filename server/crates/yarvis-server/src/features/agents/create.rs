//! Creating a specialist on the user's behalf. What is written is only ever a
//! new task specialist: it can't replace or extend one, and it can't hold a
//! tool that needs an `unattended` grant.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::catalog::{SpecialistKind, SpecialistSource, find_in, parse_specialist};
use super::files::{DefinitionFileError, create_definition_file, ensure_definitions_dir};
use super::reload_catalog;
use crate::AppState;
use crate::features::web::extract::has_invisible_chars;

pub const MAX_DESCRIPTION_CHARS: usize = 300;
pub const MAX_PROMPT_CHARS: usize = 4000;
pub const MAX_TOOLS: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSpecialist {
    pub name: String,
    pub description: String,
    pub tools: Vec<String>,
    pub prompt: String,
}

fn refused(message: impl Into<String>) -> DefinitionFileError {
    DefinitionFileError::Refused(message.into())
}

/// One line of 1 to `max` visible characters.
pub fn check_line(field: &str, text: &str, max: usize) -> Result<(), String> {
    check_text(field, text, max)?;
    if text.chars().any(char::is_control) {
        return Err(format!("{field}: must be one line"));
    }
    Ok(())
}

/// 1 to `max` characters, all visible: the user approves what they can see,
/// and every later run reads what was written.
fn check_text(field: &str, text: &str, max: usize) -> Result<(), String> {
    if text.trim().is_empty() || text.encode_utf16().count() > max {
        return Err(format!("{field}: must be 1 to {max} characters"));
    }
    if has_invisible_chars(text) {
        return Err(format!("{field}: contains invisible characters"));
    }
    Ok(())
}

/// The file a [`NewSpecialist`] is written as.
pub fn specialist_file(input: &NewSpecialist) -> String {
    #[derive(Serialize)]
    struct Frontmatter<'a> {
        name: &'a str,
        description: &'a str,
        tools: &'a [String],
    }
    let yaml = serde_yaml_ng::to_string(&Frontmatter {
        name: &input.name,
        description: input.description.trim(),
        tools: &input.tools,
    })
    .unwrap_or_default();
    format!("---\n{yaml}---\n\n{}\n", input.prompt.trim())
}

/// Whether `input` could be created now, given the tools it may hold. Reads
/// the folder again, so a file the user just added by hand counts.
pub async fn check_new_specialist(
    state: &AppState,
    input: &NewSpecialist,
    allowed_tools: &HashSet<String>,
) -> Result<(), DefinitionFileError> {
    check_line("description", &input.description, MAX_DESCRIPTION_CHARS).map_err(refused)?;
    check_text("prompt", &input.prompt, MAX_PROMPT_CHARS).map_err(refused)?;
    if input.tools.len() > MAX_TOOLS {
        return Err(refused(format!("tools: at most {MAX_TOOLS}")));
    }
    let unavailable: Vec<&str> = input
        .tools
        .iter()
        .filter(|t| !allowed_tools.contains(*t))
        .map(String::as_str)
        .collect();
    if !unavailable.is_empty() {
        return Err(refused(format!(
            "a created specialist can't have: {}. It takes only built-in tools you have yourself that never need the user's approval",
            unavailable.join(", ")
        )));
    }
    // Before the read-back, so what is compared is what would be loaded.
    let path = specialist_path(&state.agents.dir, &input.name);
    let parsed = parse_specialist(
        &path.display().to_string(),
        &specialist_file(input),
        SpecialistSource::User,
        allowed_tools,
    )
    .map_err(|e| refused(e.to_string()))?;
    if parsed.name != input.name
        || parsed.description != input.description.trim()
        || parsed.tools != input.tools
        || parsed.prompt != input.prompt.trim()
        || parsed.kind != SpecialistKind::Task
        || !parsed.unattended.is_empty()
    {
        return Err(refused("the specialist wouldn't read back as written"));
    }
    let catalog = reload_catalog(state).await;
    // The path is checked too: a file that failed to load has no name in the catalogue.
    if find_in(&catalog.specialists, &input.name).is_some()
        || std::fs::symlink_metadata(&path).is_ok()
    {
        return Err(refused(format!(
            "a specialist named '{}' already exists; pick another name",
            input.name
        )));
    }
    Ok(())
}

fn specialist_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.md"))
}

/// Writes `<agents dir>/<name>.md` and reloads the catalogue. The caller has
/// the user's approval of this exact file.
pub async fn write_specialist_file(
    state: &AppState,
    input: &NewSpecialist,
    allowed_tools: &HashSet<String>,
) -> Result<PathBuf, DefinitionFileError> {
    let dir = state.agents.dir.clone();
    blocking(move || ensure_definitions_dir(&dir)).await?;
    check_new_specialist(state, input, allowed_tools).await?;
    let path = specialist_path(&state.agents.dir, &input.name);
    let (target, content) = (path.clone(), specialist_file(input));
    blocking(move || create_definition_file(&target, &content)).await?;
    reload_catalog(state).await;
    Ok(path)
}

async fn blocking(
    work: impl FnOnce() -> Result<(), DefinitionFileError> + Send + 'static,
) -> Result<(), DefinitionFileError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| DefinitionFileError::Io(std::io::Error::other(e)))?
}
