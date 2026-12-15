//! The check every factory publish passes first: no credential leaves in a
//! commit, a PR's title or body, or a reply. A builder that read a secret it
//! shouldn't have could otherwise leak it through the one channel that
//! always leaves the machine, on a public repo.
//!
//! Two checks. Credential shapes catch tokens the server has never seen. An
//! exact match of every secret the server holds catches its own, whatever
//! they look like. A finding names the place and line but never the
//! value, since the message goes to a request the user reads.

use serde_json::Value;
use yarvis_llm::error::credential_shapes;

use crate::AppState;

/// Shorter values in the secret blob are settings, not credentials (a chat
/// id, a region), and would match ordinary text.
const MIN_HELD_SECRET_LEN: usize = 12;

/// Where a credential turned up. Holds no part of the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// A file path, or "the PR body" and the like.
    pub place: String,
    pub line: usize,
    pub kind: &'static str,
}

impl Finding {
    /// What matched and where: "a GitHub token on line 3 of src/a.rs".
    pub fn located(&self) -> String {
        format!("{} on line {} of {}", self.kind, self.line, self.place)
    }

    /// [`Self::located`], for a publish the scan stopped.
    pub fn message(&self) -> String {
        format!("{}, so nothing was published", self.located())
    }
}

/// The values of every secret the server holds, read from the secret blob.
#[derive(Default)]
pub struct HeldSecrets(Vec<String>);

impl HeldSecrets {
    /// Every string in the blob at least [`MIN_HELD_SECRET_LEN`] long, at any
    /// depth: the saved GitHub token, the provider keys, the GitHub App's
    /// private key and the rest. Taking all of it misses no key a new
    /// feature adds.
    pub fn from_root(root: &Value) -> Self {
        fn walk(value: &Value, out: &mut Vec<String>) {
            match value {
                Value::String(s) if s.trim().len() >= MIN_HELD_SECRET_LEN => {
                    out.push(s.trim().to_string());
                }
                Value::Array(items) => items.iter().for_each(|v| walk(v, out)),
                Value::Object(map) => map.values().for_each(|v| walk(v, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk(root, &mut out);
        out.sort();
        out.dedup();
        Self(out)
    }

    /// Reads the blob. A failed read is an error, never an empty list: a
    /// publish checked against nothing would pass whatever it carries.
    pub async fn read(state: &AppState) -> Result<Self, String> {
        let root =
            state.secrets.read_root_async().await.map_err(|e| {
                format!("couldn't read the stored secrets to check the publish: {e}")
            })?;
        Ok(Self::from_root(&root))
    }
}

/// The 1-based line `offset` falls on.
fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].bytes().filter(|b| *b == b'\n').count() + 1
}

/// The first credential in `content`, if any. `place` names it in the
/// finding.
pub fn scan(place: &str, content: &[u8], held: &HeldSecrets) -> Option<Finding> {
    scan_changed(place, content, None, held)
}

/// [`scan`] for a changed file: a line that is also in `old`, the file
/// before the change, doesn't count. It was public already, and test
/// fixtures and setup docs often hold token-shaped placeholders.
pub fn scan_changed(
    place: &str,
    content: &[u8],
    old: Option<&[u8]>,
    held: &HeldSecrets,
) -> Option<Finding> {
    let text = String::from_utf8_lossy(content);
    let old_text = old.map(String::from_utf8_lossy);
    let old_lines: std::collections::HashSet<&str> = old_text
        .as_deref()
        .map(|t| t.lines().collect())
        .unwrap_or_default();
    let mut hits: Vec<(usize, &'static str)> =
        held.0
            .iter()
            .flat_map(|secret| text.match_indices(secret.as_str()))
            .map(|(offset, _)| (offset, "a secret Yarvis holds"))
            .chain(credential_shapes().iter().flat_map(|(pattern, kind)| {
                pattern.find_iter(&text).map(move |m| (m.start(), *kind))
            }))
            .collect();
    hits.sort_by_key(|(offset, _)| *offset);
    hits.into_iter()
        .find(|(offset, _)| {
            let start = text[..*offset].rfind('\n').map_or(0, |i| i + 1);
            let end = text[*offset..]
                .find('\n')
                .map_or(text.len(), |i| offset + i);
            let line = text[start..end]
                .strip_suffix('\r')
                .unwrap_or(&text[start..end]);
            !old_lines.contains(line)
        })
        .map(|(offset, kind)| Finding {
            place: place.to_string(),
            line: line_of(&text, offset),
            kind,
        })
}

/// The first credential on a line a unified diff adds, named by the file
/// and its line in the new version. Removed and unchanged lines don't count.
pub fn scan_diff(diff: &str, held: &HeldSecrets) -> Option<Finding> {
    let mut file = String::new();
    let mut line = 0usize;
    for raw in diff.lines() {
        if let Some(path) = raw.strip_prefix("+++ ") {
            file = path.strip_prefix("b/").unwrap_or(path).to_string();
            continue;
        }
        if raw.starts_with("--- ") || raw.starts_with("diff --git ") {
            continue;
        }
        if let Some(hunk) = raw.strip_prefix("@@ ") {
            // `@@ -a,b +c,d @@`: the new version's lines start at `c`.
            line = hunk
                .split_whitespace()
                .find_map(|part| part.strip_prefix('+'))
                .and_then(|range| range.split(',').next())
                .and_then(|start| start.parse().ok())
                .unwrap_or(1);
            continue;
        }
        match raw.as_bytes().first() {
            Some(b'+') => {
                if let Some(found) = scan(&file, &raw.as_bytes()[1..], held) {
                    return Some(Finding { line, ..found });
                }
                line += 1;
            }
            Some(b' ') => line += 1,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn held() -> HeldSecrets {
        HeldSecrets::from_root(&json!({
            "github_token": "plain-looking-held-value-0001",
            "providers": { "custom": { "key": "another-held-value-00002" } },
            "telegram_allowed_chat_ids": [12345],
            "short": "abc",
        }))
    }

    #[test]
    fn a_held_secret_is_found_wherever_it_sits() {
        let held = held();
        let text = b"line one\nlet k = \"xx another-held-value-00002 yy\";\n";
        let finding = scan("src/a.rs", text, &held).unwrap();
        assert_eq!(finding.line, 2);
        assert_eq!(finding.kind, "a secret Yarvis holds");
        assert!(!finding.message().contains("another-held"));
        assert!(scan("b", b"plain-looking-held-value-0001", &held).is_some());
    }

    #[test]
    fn short_values_and_numbers_in_the_blob_are_not_secrets() {
        let held = held();
        assert!(scan("a", b"abc 12345", &held).is_none());
    }

    #[test]
    fn credential_shapes_are_found() {
        let held = HeldSecrets::default();
        for (text, kind) in [
            ("x = ghp_ABCDEFGHIJKLMNOPQRSTUV", "a GitHub token"),
            ("ghs_ABCDEFGHIJKLMNOPQRSTUV", "a GitHub token"),
            ("github_pat_ABCDEFGHIJKLMNOPQRSTUV", "a GitHub token"),
            ("key: sk-ant-ABCDEFGHIJKLMNOPQRST", "an API key"),
            ("hf_ABCDEFGHIJKLMNOPQRSTUV", "a Hugging Face token"),
            ("AKIAABCDEFGHIJKLMNOP", "an AWS access key"),
            ("glpat-ABCDEFGHIJKLMNOPQRST", "a GitLab token"),
            ("-----BEGIN RSA PRIVATE KEY-----", "a private key"),
        ] {
            assert_eq!(
                scan("f", text.as_bytes(), &held).map(|f| f.kind),
                Some(kind),
                "{text}"
            );
        }
    }

    #[test]
    fn ordinary_code_passes() {
        let held = HeldSecrets::default();
        let code = b"let token = request.token_value;\nlet api_key = config.api_key;\n\
                     postgres://me:pw@localhost/app\nAuthorization: Bearer ${TOKEN}\n";
        assert_eq!(scan("src/a.rs", code, &held), None);
    }

    #[test]
    fn a_line_already_in_the_old_file_does_not_count() {
        let held = HeldSecrets::default();
        let old = b"intro\nexample = gho_ABCDEFGHIJKLMNOPQRSTUV\n";
        let new = b"intro\nexample = gho_ABCDEFGHIJKLMNOPQRSTUV\nmore text\n";
        assert_eq!(scan_changed("docs/setup.md", new, Some(old), &held), None);
        let added = b"intro\nexample = gho_ABCDEFGHIJKLMNOPQRSTUV\nghp_ABCDEFGHIJKLMNOPQRSTUV\n";
        assert_eq!(
            scan_changed("docs/setup.md", added, Some(old), &held).map(|f| f.line),
            Some(3)
        );
        assert!(scan_changed("docs/setup.md", new, None, &held).is_some());
    }

    #[test]
    fn a_diff_is_scanned_on_its_added_lines_with_new_line_numbers() {
        let held = HeldSecrets::default();
        let diff = "diff --git a/old.txt b/old.txt\n\
                    --- a/old.txt\n\
                    +++ b/old.txt\n\
                    @@ -1,3 +1,3 @@\n\
                    \x20keep\n\
                    -gone ghp_ABCDEFGHIJKLMNOPQRSTUV\n\
                    +fine\n\
                    diff --git a/src/a.rs b/src/a.rs\n\
                    --- a/src/a.rs\n\
                    +++ b/src/a.rs\n\
                    @@ -9,2 +10,3 @@ fn main() {\n\
                    \x20one\n\
                    \x20two\n\
                    +let k = \"AKIAABCDEFGHIJKLMNOP\";\n";
        let finding = scan_diff(diff, &held).unwrap();
        assert_eq!(
            (finding.place.as_str(), finding.line, finding.kind),
            ("src/a.rs", 12, "an AWS access key")
        );
        assert_eq!(scan_diff(&diff.replace("+let", " let"), &held), None);
    }

    #[test]
    fn the_earliest_finding_is_reported() {
        let held = held();
        let text = b"one\nghp_ABCDEFGHIJKLMNOPQRSTUV\nplain-looking-held-value-0001\n";
        assert_eq!(scan("f", text, &held).unwrap().line, 2);
    }
}
