//! Small helpers the output parsers share: reading loosely typed JSON, and
//! capping and redacting model-composed text before it becomes an event.

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};
use yarvis_llm::error::redact_secrets;

/// Longest text event kept; a run's answer belongs in its structured output.
pub const MAX_TEXT_CHARS: usize = 8_000;
/// Longest tool summary: one line in a progress list.
pub const MAX_SUMMARY_CHARS: usize = 160;
/// Longest Read path kept; past this it is no path the tool could open.
pub const MAX_PATH_CHARS: usize = 4096;
/// Most Read calls kept for a run; far past what any run makes.
pub const MAX_FILE_READS: usize = 20_000;

pub type Json = Map<String, Value>;

pub fn as_object(value: Option<&Value>) -> Option<&Json> {
    value.and_then(Value::as_object)
}

pub fn as_str(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// A finite number. JSON can't hold NaN or infinity, so any number counts.
pub fn as_number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64)
}

/// `text` cut to `max` characters, the last one an ellipsis.
pub fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some(_) => {
            let cut = text
                .char_indices()
                .nth(max - 1)
                .map_or(text.len(), |(i, _)| i);
            format!("{}…", &text[..cut])
        }
        None => text.to_string(),
    }
}

/// `text` cut to `max` characters, with no ellipsis.
pub fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((cut, _)) => text[..cut].to_string(),
        None => text.to_string(),
    }
}

/// Whitespace runs collapsed to one space, redacted, then capped.
pub fn one_line(text: &str, max: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    clip(&redact_secrets(&collapsed), max)
}

/// Redacted and capped, for a text event or an answer's text.
pub fn redacted_text(text: &str) -> String {
    truncate(&redact_secrets(text), MAX_TEXT_CHARS)
}

/// `raw` relative to `base` when it lies inside it, else as given.
pub fn shown_path(raw: &str, base: &Path) -> String {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return raw.to_string();
    }
    match relative_inside(path, base) {
        Some(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
        _ => raw.to_string(),
    }
}

/// `path` relative to `base`, lexically, when it doesn't leave `base`.
fn relative_inside(path: &Path, base: &Path) -> Option<PathBuf> {
    let normal = |p: &Path| {
        let mut out = Vec::new();
        for c in p.components() {
            match c {
                Component::ParentDir => {
                    out.pop();
                }
                Component::Normal(n) => out.push(n.to_os_string()),
                _ => {}
            }
        }
        out
    };
    let (path, base) = (normal(path), normal(base));
    path.starts_with(&base)
        .then(|| path[base.len()..].iter().collect())
}

/// The first string argument that isn't blank, which for an unknown tool
/// usually says what it is doing.
pub fn first_string(input: &Json) -> String {
    input
        .values()
        .filter_map(Value::as_str)
        .find(|v| !v.trim().is_empty())
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clips_to_the_limit_with_an_ellipsis() {
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("abc", 4), "abc");
        assert_eq!(clip(&"x".repeat(500), 160).chars().count(), 160);
    }

    #[test]
    fn shows_paths_inside_the_base_relative_and_others_whole() {
        let base = Path::new("/work/repo");
        assert_eq!(shown_path("/work/repo/src/a.ts", base), "src/a.ts");
        assert_eq!(shown_path("/etc/hosts", base), "/etc/hosts");
        assert_eq!(shown_path("/work/repo", base), "/work/repo");
        assert_eq!(shown_path("/work/repo/../x", base), "/work/repo/../x");
        assert_eq!(shown_path("rel/a", base), "rel/a");
    }
}
