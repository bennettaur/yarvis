//! Creating a specialist on the user's behalf. What is written is only ever a
//! new task specialist: it can't replace or extend one, and it can't hold a
//! tool that needs an `unattended` grant.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use yarvis_llm::error::redact_secrets;

use super::catalog::{SpecialistKind, SpecialistSource, find_in, parse_specialist};
use super::files::{DefinitionFileError, create_definition_file, ensure_definitions_dir};
use super::reload_catalog;
use crate::AppState;
use crate::features::web::extract::has_invisible_chars;

const MAX_DESCRIPTION_CHARS: usize = 300;
const MAX_PROMPT_CHARS: usize = 4000;
const MAX_TOOLS: usize = 20;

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
    if has_invisible_chars(text) || text.chars().any(looks_blank) {
        return Err(format!("{field}: contains invisible characters"));
    }
    if has_a_long_gap(text) {
        return Err(format!(
            "{field}: has a long run of spaces or blank lines, which could push text out of view"
        ));
    }
    // The browser's side panel masks these in the JSON it shows, so the user
    // would approve text they can't see.
    let shown = serde_json::json!(text).to_string();
    if redact_secrets(&shown) != shown {
        return Err(format!(
            "{field}: has text shaped like a credential (such as `password: …`), which is hidden from the user; reword it"
        ));
    }
    Ok(())
}

/// Characters that draw nothing or a blank, beyond what [`has_invisible_chars`]
/// covers: variation selectors, a bidi mark, joiners and filler letters.
fn looks_blank(c: char) -> bool {
    matches!(
        c,
        '\u{034F}' | '\u{061C}' | '\u{115F}' | '\u{1160}' | '\u{2800}' | '\u{3164}' | '\u{FE00}'
            ..='\u{FE0F}' | '\u{FFA0}'
    )
}

/// Whether text could be hidden below or beside what the approval box shows
/// without scrolling.
fn has_a_long_gap(text: &str) -> bool {
    let (mut newlines, mut spaces) = (0, 0);
    text.chars().any(|c| {
        match c {
            '\n' => (newlines, spaces) = (newlines + 1, 0),
            c if c.is_whitespace() => spaces += 1,
            _ => (newlines, spaces) = (0, 0),
        }
        newlines > 3 || spaces > 24
    })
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
    // Parsed with the loader's own parser, so a file it would read differently is refused.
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
