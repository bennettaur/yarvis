//! Reading the YAML frontmatter of an agent definition file.
//!
//! Splitting the document is ours; parsing the block is `serde_yaml_ng`'s.
//! A hand-rolled subset in the sidecar once turned every description
//! containing a comma into a list, which is why a real parser owns it.
//!
//! What stays ours is validation: YAML will hand back a nested map or a
//! misspelled key, and this format has no meaning for either. Every reader
//! below fails with the file named, because a half-understood definition is a
//! prompt or a tool list that isn't what its author wrote.
//! Ported from `sidecar/src/agents/frontmatter.ts`.

use std::fs::File;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Map, Value};

#[derive(Debug, Clone)]
pub struct ParsedDocument {
    /// The frontmatter mapping, keys unvalidated.
    pub data: Map<String, Value>,
    /// Everything after the closing fence: the agent's system prompt.
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.render())]
pub struct FrontmatterError {
    pub file: String,
    pub message: String,
    pub line: Option<usize>,
}

impl FrontmatterError {
    pub fn new(file: &str, message: impl Into<String>, line: Option<usize>) -> Self {
        Self {
            file: file.to_string(),
            message: message.into(),
            line,
        }
    }

    fn render(&self) -> String {
        match self.line {
            Some(line) => format!("{}:{line}: {}", self.file, self.message),
            None => format!("{}: {}", self.file, self.message),
        }
    }
}

type Result<T> = std::result::Result<T, FrontmatterError>;

/// Splits a document at its `---` fences and parses the frontmatter. The
/// opening fence must be the first line: a file without one is a definition
/// missing its configuration, and reading the whole file as a prompt would
/// make an agent with no name and no tools rather than an error.
pub fn parse_document(file: &str, content: &str) -> Result<ParsedDocument> {
    // A BOM or CRLF line endings are what a file edited on another machine
    // arrives with, and neither should be a parse error.
    let normalized = content
        .strip_prefix('\u{feff}')
        .unwrap_or(content)
        .replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    if lines.first().map(|l| l.trim()) != Some("---") {
        return Err(FrontmatterError::new(
            file,
            "expected a '---' frontmatter fence on the first line",
            Some(1),
        ));
    }
    let Some(closing) = lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, l)| l.trim() == "---")
        .map(|(i, _)| i)
    else {
        return Err(FrontmatterError::new(
            file,
            "frontmatter is never closed with '---'",
            Some(lines.len()),
        ));
    };

    let block = lines[1..closing].join("\n");
    // Merge keys (`<<:`) stay plain keys, which the key check then refuses:
    // they let a document pull in structure from elsewhere.
    let parsed: serde_yaml_ng::Value = serde_yaml_ng::from_str(&block).map_err(|e| {
        // The parser counts from the start of the block, the line after the
        // opening fence.
        let line = e.location().map_or(1, |l| l.line()) + 1;
        let message = e.to_string();
        let message = message.lines().next().unwrap_or("invalid YAML").to_string();
        FrontmatterError::new(file, message, Some(line))
    })?;
    let data = match parsed {
        serde_yaml_ng::Value::Null => {
            return Err(FrontmatterError::new(file, "frontmatter is empty", Some(1)));
        }
        serde_yaml_ng::Value::Mapping(_) => serde_json::to_value(&parsed)
            .ok()
            .and_then(|v| match v {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .ok_or_else(|| {
                FrontmatterError::new(file, "frontmatter keys must be plain text", Some(1))
            })?,
        _ => {
            return Err(FrontmatterError::new(
                file,
                "frontmatter must be a mapping of keys to values",
                Some(1),
            ));
        }
    };
    Ok(ParsedDocument {
        data,
        body: lines[closing + 1..].join("\n").trim().to_string(),
    })
}

/// Rejects keys this format has no meaning for. YAML can't know the schema,
/// so a `tool:` where `tools:` was meant would otherwise be a specialist that
/// silently has no tools.
pub fn assert_known_keys(file: &str, data: &Map<String, Value>, known: &[&str]) -> Result<()> {
    let unknown: Vec<&str> = data
        .keys()
        .map(String::as_str)
        .filter(|k| !known.contains(k))
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    Err(FrontmatterError::new(
        file,
        format!(
            "unknown key(s): {}. Known keys: {}",
            unknown.join(", "),
            known.join(", ")
        ),
        Some(1),
    ))
}

fn present<'a>(data: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    data.get(key).filter(|v| !v.is_null())
}

/// A required non-empty string.
pub fn as_required_string(file: &str, data: &Map<String, Value>, key: &str) -> Result<String> {
    match data.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.trim().to_string()),
        _ => Err(FrontmatterError::new(
            file,
            format!("'{key}' is required and must be text"),
            Some(1),
        )),
    }
}

/// An optional string, rejecting a value of some other type. Blank is absent.
pub fn as_string(file: &str, data: &Map<String, Value>, key: &str) -> Result<Option<String>> {
    match present(data, key) {
        None => Ok(None),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }
        Some(_) => Err(FrontmatterError::new(
            file,
            format!("'{key}' must be text"),
            Some(1),
        )),
    }
}

/// A list, written as a YAML sequence or a comma-separated scalar. The comma
/// form isn't YAML (`tools: a, b` is one string), but it is how these files
/// are written by hand elsewhere, so it is accepted rather than becoming a
/// tool named "a, b".
pub fn as_list(file: &str, data: &Map<String, Value>, key: &str) -> Result<Option<Vec<String>>> {
    match present(data, key) {
        None => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .enumerate()
            .map(|(i, item)| match item {
                Value::String(s) if !s.trim().is_empty() => Ok(s.trim().to_string()),
                _ => Err(FrontmatterError::new(
                    file,
                    format!("'{key}' item {} must be text", i + 1),
                    Some(1),
                )),
            })
            .collect::<Result<Vec<_>>>()
            .map(Some),
        Some(Value::String(s)) => Ok(Some(
            s.split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect(),
        )),
        Some(_) => Err(FrontmatterError::new(
            file,
            format!("'{key}' must be a list or a comma-separated string"),
            Some(1),
        )),
    }
}

/// A boolean, plus the `yes`/`no`/`on`/`off` spellings a person reaches for.
/// Those aren't booleans to the parser, so they arrive as strings; rejecting
/// them would be technically right and useless.
pub fn as_boolean(file: &str, data: &Map<String, Value>, key: &str) -> Result<Option<bool>> {
    match present(data, key) {
        None => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" => Ok(Some(true)),
            "false" | "no" | "off" => Ok(Some(false)),
            _ => Err(not_boolean(file, key)),
        },
        Some(_) => Err(not_boolean(file, key)),
    }
}

fn not_boolean(file: &str, key: &str) -> FrontmatterError {
    FrontmatterError::new(file, format!("'{key}' must be true or false"), Some(1))
}

/// A positive whole number.
pub fn as_integer(file: &str, data: &Map<String, Value>, key: &str) -> Result<Option<u64>> {
    match present(data, key) {
        None => Ok(None),
        Some(Value::Number(n)) if n.as_u64().is_some_and(|n| n > 0) => Ok(n.as_u64()),
        Some(_) => Err(FrontmatterError::new(
            file,
            format!("'{key}' must be a positive whole number"),
            Some(1),
        )),
    }
}

/// One file from a user's definition directory, or why it couldn't be read.
#[derive(Debug, Clone)]
pub enum DefinitionFile {
    Read {
        path: PathBuf,
        content: String,
        modified_at: SystemTime,
    },
    Failed {
        path: PathBuf,
        error: String,
    },
}

/// Far past any real definition, so a stray large file is reported rather
/// than read into memory.
pub const MAX_DEFINITION_BYTES: u64 = 256 * 1024;

/// Reads every `.md` file in a directory the user keeps definitions in
/// (their specialists, their routines). An absent directory is empty. A
/// symlinked folder or file is refused, since it could point into a repo,
/// and definitions are never read from one.
pub async fn read_markdown_dir(dir: &Path) -> Vec<DefinitionFile> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || read_markdown_dir_blocking(&dir))
        .await
        .unwrap_or_else(|e| {
            vec![DefinitionFile::Failed {
                path: PathBuf::new(),
                error: e.to_string(),
            }]
        })
}

fn read_markdown_dir_blocking(dir: &Path) -> Vec<DefinitionFile> {
    let failed = |path: &Path, error: String| DefinitionFile::Failed {
        path: path.to_path_buf(),
        error,
    };
    let names = match std::fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return vec![failed(
                dir,
                format!("{}: a symlink, which isn't followed", dir.display()),
            )];
        }
        Ok(_) => std::fs::read_dir(dir).map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|name| name.ends_with(".md"))
                .collect::<Vec<_>>()
        }),
        Err(e) => Err(e),
    };
    let mut names = match names {
        Ok(names) => names,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        // A folder that exists but can't be listed is the user's to fix.
        Err(e) => return vec![failed(dir, format!("{}: {e}", dir.display()))],
    };
    names.sort();
    let mut files = Vec::new();
    for name in names {
        let path = dir.join(name);
        match read_definition(&path) {
            Ok(Some(file)) => files.push(file),
            // A directory named `x.md` was never a definition.
            Ok(None) => {}
            // Reported, not skipped: the user put it there deliberately and
            // would otherwise wonder where it went.
            Err(error) => files.push(failed(&path, error)),
        }
    }
    files
}

fn read_definition(path: &Path) -> std::result::Result<Option<DefinitionFile>, String> {
    // Opened without blocking and checked through the same descriptor: a FIFO
    // named `x.md` would otherwise hang every load.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                format!("{}: a symlink, which isn't followed", path.display())
            } else {
                format!("{}: {e}", path.display())
            }
        })?;
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.is_dir() {
        return Ok(None);
    }
    if !meta.is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    // Reads to the end or one byte past the cap, however the file changes meanwhile.
    let mut bytes = Vec::new();
    File::take(file, MAX_DEFINITION_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() as u64 > MAX_DEFINITION_BYTES {
        return Err(format!(
            "{}: larger than {} KB",
            path.display(),
            MAX_DEFINITION_BYTES / 1024
        ));
    }
    Ok(Some(DefinitionFile::Read {
        path: path.to_path_buf(),
        content: String::from_utf8_lossy(&bytes).into_owned(),
        modified_at: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn doc(body: &str) -> Result<ParsedDocument> {
        parse_document("agent.md", body)
    }

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn reads_the_frontmatter_mapping_and_the_body() {
        let parsed = doc(&[
            "---",
            "name: work-scout",
            "model: anthropic/claude-sonnet-5",
            "tools:",
            "  - find_dangling_work",
            "  - list_workspaces",
            "---",
            "",
            "You are a scout.",
            "",
            "Report plainly.",
        ]
        .join("\n"))
        .unwrap();
        assert_eq!(parsed.data["name"], "work-scout");
        assert_eq!(parsed.data["model"], "anthropic/claude-sonnet-5");
        assert_eq!(
            parsed.data["tools"],
            json!(["find_dangling_work", "list_workspaces"])
        );
        assert_eq!(parsed.body, "You are a scout.\n\nReport plainly.");
    }

    #[test]
    fn handles_the_yaml_an_author_actually_writes() {
        let parsed = doc(&[
            "---",
            "# what this is for",
            "name: \"release-notes\"",
            "description: >-",
            "  Turns a week of merged PRs into release notes,",
            "  grouped by theme.",
            "tools: [work_summary, recall]",
            "enabled: yes",
            "maxSteps: 6",
            "---",
            "You write release notes.",
        ]
        .join("\n"))
        .unwrap();
        assert_eq!(parsed.data["name"], "release-notes");
        assert_eq!(
            parsed.data["description"],
            "Turns a week of merged PRs into release notes, grouped by theme."
        );
        assert_eq!(parsed.data["tools"], json!(["work_summary", "recall"]));
        assert_eq!(
            as_boolean("agent.md", &parsed.data, "enabled").unwrap(),
            Some(true)
        );
        assert_eq!(parsed.data["maxSteps"], 6);
    }

    #[test]
    fn keeps_a_comma_in_prose_as_punctuation() {
        let parsed =
            doc("---\ndescription: Reads the project, then the tickets.\n---\nbody").unwrap();
        assert_eq!(
            parsed.data["description"],
            "Reads the project, then the tickets."
        );
    }

    #[test]
    fn strips_a_bom_and_tolerates_crlf() {
        let parsed =
            parse_document("agent.md", "\u{feff}---\r\nname: \"x\"\r\n---\r\nbody\r\n").unwrap();
        assert_eq!(parsed.data["name"], "x");
        assert_eq!(parsed.body, "body");
    }

    #[test]
    fn rejects_a_file_with_no_frontmatter_fence() {
        let e = doc("name: x\n---\nbody").unwrap_err();
        assert!(e.to_string().contains("frontmatter fence"));
    }

    #[test]
    fn rejects_unclosed_frontmatter() {
        let e = doc("---\nname: x\nbody").unwrap_err();
        assert!(e.to_string().contains("never closed"));
    }

    #[test]
    fn rejects_frontmatter_that_isnt_a_mapping() {
        assert!(
            doc("---\n- a\n- b\n---\nbody")
                .unwrap_err()
                .to_string()
                .contains("must be a mapping")
        );
        assert!(
            doc("---\n\n---\nbody")
                .unwrap_err()
                .to_string()
                .contains("is empty")
        );
    }

    #[test]
    fn reports_a_yaml_syntax_error_against_a_line_in_the_file() {
        let e = doc("---\nname: x\n  bad: indent\n---\nbody").unwrap_err();
        // A line in the file (past the fence), not one in the block.
        let line = e.line.unwrap();
        assert!((2..=3).contains(&line), "{e}");
        assert!(e.to_string().starts_with(&format!("agent.md:{line}:")));
    }

    #[test]
    fn leaves_a_merge_key_for_the_key_check_to_refuse() {
        let parsed = doc("---\nbase: &b {name: x}\n<<: *b\n---\nbody").unwrap();
        assert!(parsed.data.contains_key("<<"));
        assert!(assert_known_keys("f.md", &parsed.data, &["base", "name"]).is_err());
    }

    #[test]
    fn rejects_a_key_this_format_has_no_meaning_for() {
        let e =
            assert_known_keys("f.md", &map(json!({ "tool": "recall" })), &["tools"]).unwrap_err();
        assert!(e.to_string().contains("unknown key(s): tool"));
        let data = map(json!({ "name": "x", "tools": ["a"], "maxSteps": 4, "enabled": false }));
        assert!(
            assert_known_keys("f.md", &data, &["name", "tools", "maxSteps", "enabled"]).is_ok()
        );
    }

    #[test]
    fn requires_the_strings_that_carry_meaning() {
        let required = |v: Value| as_required_string("f.md", &map(v), "name");
        assert_eq!(required(json!({ "name": "x" })).unwrap(), "x");
        for bad in [json!({}), json!({ "name": "   " })] {
            assert!(
                required(bad)
                    .unwrap_err()
                    .to_string()
                    .contains("'name' is required")
            );
        }
        assert!(
            required(json!({ "name": 7 }))
                .unwrap_err()
                .to_string()
                .contains("must be text")
        );
    }

    #[test]
    fn reads_a_list_from_a_sequence_or_a_comma_separated_string() {
        let list = |v: Value| as_list("f.md", &map(v), "tools").unwrap();
        assert_eq!(
            list(json!({ "tools": ["a", "b"] })),
            Some(vec!["a".into(), "b".into()])
        );
        assert_eq!(
            list(json!({ "tools": "a, b," })),
            Some(vec!["a".into(), "b".into()])
        );
        assert_eq!(
            list(json!({ "tools": "search_events" })),
            Some(vec!["search_events".into()])
        );
        assert_eq!(list(json!({ "tools": null })), None);
        assert_eq!(list(json!({})), None);
    }

    #[test]
    fn rejects_a_list_that_isnt_made_of_text() {
        let list = |v: Value| as_list("f.md", &map(v), "tools").unwrap_err().to_string();
        assert!(list(json!({ "tools": [1, 2] })).contains("item 1 must be text"));
        assert!(list(json!({ "tools": { "a": 1 } })).contains("must be a list"));
    }

    #[test]
    fn reads_optional_text_treating_blank_as_absent() {
        let text = |v: Value| as_string("f.md", &map(v), "model");
        assert_eq!(
            text(json!({ "model": " a/b " })).unwrap().as_deref(),
            Some("a/b")
        );
        assert_eq!(text(json!({ "model": "  " })).unwrap(), None);
        assert!(
            text(json!({ "model": 3 }))
                .unwrap_err()
                .to_string()
                .contains("must be text")
        );
    }

    #[test]
    fn reads_booleans_and_the_yes_no_spellings_and_rejects_anything_else() {
        let flag = |v: Value| as_boolean("f.md", &map(v), "enabled");
        assert_eq!(flag(json!({ "enabled": false })).unwrap(), Some(false));
        assert_eq!(flag(json!({})).unwrap(), None);
        for (written, expected) in [("yes", true), ("NO", false), ("true", true), ("off", false)] {
            assert_eq!(flag(json!({ "enabled": written })).unwrap(), Some(expected));
        }
        for bad in [json!("maybe"), json!(1)] {
            assert!(
                flag(json!({ "enabled": bad }))
                    .unwrap_err()
                    .to_string()
                    .contains("must be true or false")
            );
        }
    }

    #[test]
    fn rejects_a_step_budget_that_isnt_a_positive_whole_number() {
        let steps = |v: Value| as_integer("f.md", &map(json!({ "maxSteps": v })), "maxSteps");
        assert_eq!(steps(json!(4)).unwrap(), Some(4));
        for bad in [json!(0), json!(-3), json!(2.5), json!("lots")] {
            assert!(
                steps(bad)
                    .unwrap_err()
                    .to_string()
                    .contains("positive whole number")
            );
        }
    }

    #[tokio::test]
    async fn reads_regular_markdown_files_and_reports_what_it_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("a.md"), "---\nname: a\n---\nbody").unwrap();
        std::fs::write(root.join("notes.txt"), "ignored").unwrap();
        std::fs::create_dir(root.join("folder.md")).unwrap();
        std::os::unix::fs::symlink(root.join("a.md"), root.join("link.md")).unwrap();
        std::fs::write(
            root.join("big.md"),
            vec![b'x'; MAX_DEFINITION_BYTES as usize + 1],
        )
        .unwrap();
        let fifo = std::ffi::CString::new(root.join("pipe.md").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

        let files = read_markdown_dir(root).await;

        let summary: Vec<(String, Option<String>)> = files
            .iter()
            .map(|f| match f {
                DefinitionFile::Read { path, .. } => (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    None,
                ),
                DefinitionFile::Failed { path, error } => (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    Some(error.clone()),
                ),
            })
            .collect();
        assert_eq!(summary.len(), 4, "{summary:?}");
        assert_eq!(summary[0], ("a.md".into(), None));
        assert!(
            summary[1]
                .1
                .as_ref()
                .unwrap()
                .contains("larger than 256 KB")
        );
        assert!(summary[2].1.as_ref().unwrap().contains("symlink"));
        assert!(
            summary[3]
                .1
                .as_ref()
                .unwrap()
                .contains("not a regular file")
        );
    }

    #[tokio::test]
    async fn treats_a_missing_folder_as_empty_and_refuses_a_symlinked_one() {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            read_markdown_dir(&dir.path().join("absent"))
                .await
                .is_empty()
        );
        let link = dir.path().join("linked");
        std::os::unix::fs::symlink(dir.path(), &link).unwrap();
        let files = read_markdown_dir(&link).await;
        assert!(
            matches!(&files[..], [DefinitionFile::Failed { error, .. }] if error.contains("symlink"))
        );
    }
}
