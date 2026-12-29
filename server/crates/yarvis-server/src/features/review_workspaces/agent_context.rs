//! What the review workspace's agent runs share: the answer helpers that hold
//! a model's output to its limits on the server, the numbered and fenced diff
//! a run reads, and the sweep for context folders a run left behind.

use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use regex::Regex;
use serde::{Deserialize, Deserializer};

use crate::features::fencing::{fence, new_nonce, untrusted_warning};

// ---------------------------------------------------------------------------
// Answer schemas
// ---------------------------------------------------------------------------

/// Cuts text to `max` characters, ending in an ellipsis when it had to cut.
pub fn clip(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(max.saturating_sub(1)).collect();
    format!("{}…", head.trim_end())
}

/// Cuts text to `max` words. Ends at the last full sentence that fits when
/// that keeps most of the allowance, since a summary that stops mid-clause
/// reads worse than a shorter one; otherwise cuts mid-sentence and adds an
/// ellipsis.
pub fn clip_words(text: &str, max: usize) -> String {
    static SENTENCE_END: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"[.!?]["')\]]?$"#).expect("valid pattern"));
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() <= max {
        return words.join(" ");
    }
    let kept = &words[..max];
    let min = max.div_ceil(2).max(1);
    for end in (min..=kept.len()).rev() {
        if SENTENCE_END.is_match(kept[end - 1]) {
            return kept[..end].join(" ");
        }
    }
    format!("{}…", kept.join(" "))
}

/*
 * Limits reach the model as descriptions, not as `maxLength`/`maxItems`:
 * Claude Code rejects structured output that breaks a JSON Schema bound, and
 * a model told its answer is too long can refuse to shorten it and finish with
 * no structured output at all, losing a whole paid-for run over one long
 * sentence. The helpers below hold the limits instead.
 */

/// The description a bounded string's schema carries.
pub fn bounded_text_description(max: usize) -> String {
    format!("At most {max} characters.")
}

/// The description a bounded array's schema carries.
pub fn bounded_list_description(max: usize) -> String {
    format!("At most {max} items.")
}

/// A list cut to `max` items.
pub fn bounded_list<T>(mut items: Vec<T>, max: usize) -> Vec<T> {
    items.truncate(max);
    items
}

/// A positive whole number, or `None` for anything else a model wrote.
pub fn positive_int(n: f64) -> Option<u64> {
    (n.is_finite() && n.fract() == 0.0 && n > 0.0 && n <= u64::MAX as f64).then_some(n as u64)
}

/// Optional in the answer; models write null for "none" as often as they
/// leave a key out. Use with `#[serde(default, deserialize_with = ...)]`.
pub fn optional_path<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let path = Option::<String>::deserialize(d)?;
    Ok(path.filter(|p| !p.trim().is_empty()).map(|p| clip(&p, 500)))
}

/// A positive line number, or `None` for null, a missing key or anything
/// else. Use with `#[serde(default, deserialize_with = ...)]`.
pub fn optional_line<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<f64>::deserialize(d)?.and_then(positive_int))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct LineRange {
    pub start: u64,
    pub end: u64,
}

#[derive(Deserialize)]
struct RawRange {
    #[serde(default)]
    start: Option<f64>,
    #[serde(default)]
    end: Option<f64>,
}

/// A range with either end missing or invalid reads as the other end; with
/// neither, no range. Use with `#[serde(default, deserialize_with = ...)]`.
pub fn line_range<'de, D: Deserializer<'de>>(d: D) -> Result<Option<LineRange>, D::Error> {
    let raw = Option::<RawRange>::deserialize(d)?;
    let start = raw.as_ref().and_then(|r| r.start).and_then(positive_int);
    let end = raw.as_ref().and_then(|r| r.end).and_then(positive_int);
    Ok(match (start.or(end), end.or(start)) {
        (Some(a), Some(b)) => Some(LineRange {
            start: a.min(b),
            end: a.max(b),
        }),
        _ => None,
    })
}

/// A path as the repo knows it. Agents sometimes cite the absolute path Read
/// showed them, which would match no changed file and no other check's
/// finding.
pub fn repo_path(path: &str, checkout_dir: Option<&str>) -> String {
    let mut p = path.trim();
    if let Some(dir) = checkout_dir {
        let root = dir.trim_end_matches('/');
        if let Some(rest) = p.strip_prefix(root).and_then(|r| r.strip_prefix('/')) {
            p = rest;
        }
    }
    while let Some(rest) = p.strip_prefix("./") {
        p = rest;
    }
    p.to_string()
}

// ---------------------------------------------------------------------------
// Diffs
// ---------------------------------------------------------------------------

pub static HUNK_HEADER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^@@ -([0-9]+)(?:,[0-9]+)? \+([0-9]+)(?:,[0-9]+)? @@").expect("valid pattern")
});

/// A line of a diff behind its marker and its number: the head's, or the
/// base's (marked `b`) for a removed one.
pub fn numbered_line(marker: char, number: u64, text: &str) -> String {
    let number = match marker {
        '-' => format!("b{number}"),
        _ => number.to_string(),
    };
    format!("{marker}{number:>6}  {text}")
}

/// Prefixes every line of a hunk with the line number it has in its file: the
/// head's for added and context lines, the base's (marked `b`) for removed
/// ones. A model reading a diff cites the line numbers in front of it, and
/// without these those are the diff file's own, which point nowhere.
pub fn number_patch(patch: &str) -> String {
    let mut old_line: u64 = 0;
    let mut new_line: u64 = 0;
    let mut in_hunk = false;
    let mut out: Vec<String> = Vec::new();
    for line in patch.split('\n') {
        if let Some(header) = HUNK_HEADER.captures(line) {
            old_line = header[1].parse().unwrap_or(0);
            new_line = header[2].parse().unwrap_or(0);
            in_hunk = true;
            out.push(line.to_string());
        } else if !in_hunk || line.starts_with('\\') || line.is_empty() {
            out.push(line.to_string());
        } else if let Some(rest) = line.strip_prefix('+') {
            out.push(numbered_line('+', new_line, rest));
            new_line += 1;
        } else if let Some(rest) = line.strip_prefix('-') {
            out.push(numbered_line('-', old_line, rest));
            old_line += 1;
        } else if let Some(rest) = line.strip_prefix(' ') {
            old_line += 1;
            out.push(numbered_line(' ', new_line, rest));
            new_line += 1;
        } else {
            // The next file's header in a concatenated diff.
            in_hunk = false;
            out.push(line.to_string());
        }
    }
    out.join("\n")
}

/// One patch numbered with [`number_patch`] and fenced as a block tagged
/// `tag`, after the warning naming its nonce. `header`, when given, is a line
/// naming the file put before a patch that lacks git's own.
pub fn fenced_patch(patch: &str, tag: &str, header: Option<&str>) -> String {
    let nonce = new_nonce();
    let mut body = match header {
        Some(h) => format!("{h}\n{}", number_patch(patch)),
        None => number_patch(patch),
    };
    if body.ends_with('\n') {
        body.pop();
    }
    format!(
        "{}\n{}\n",
        untrusted_warning(&nonce, tag),
        fence(&body, &nonce, tag)
    )
}

/// The numbered patch inside what [`fenced_patch`] wrote.
pub fn unfenced_patch<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let (_, fenced) = text.split_once('\n')?;
    let (open, body) = fenced.split_once('\n')?;
    let name = open.strip_prefix('<')?.strip_suffix('>')?;
    name.strip_prefix(tag)?.strip_prefix('-')?;
    let (patch, _) = body.split_once(&format!("\n</{name}>"))?;
    Some(patch)
}

/// "1 file", "2 files": a count with its noun agreeing.
pub fn plural(n: usize, one: &str) -> String {
    plural_as(n, one, &format!("{one}s"))
}

/// [`plural`] for an irregular plural.
pub fn plural_as(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

// ---------------------------------------------------------------------------
// Context folders
// ---------------------------------------------------------------------------

/// The temp-folder prefix of a verification run's context folder.
pub const VERIFICATION_CONTEXT_DIR_PREFIX: &str = "yarvis-verification-";
/// The longest a verification run may take.
pub const VERIFICATION_RUN_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// The temp-folder prefix of a re-review run's context folder.
pub const REREVIEW_CONTEXT_DIR_PREFIX: &str = "yarvis-rereview-";
/// The longest a re-review run may take.
pub const REREVIEW_RUN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How long past a run's own limit a folder is kept, for clock skew and a run
/// still cleaning up.
const SWEEP_GRACE: Duration = Duration::from_secs(5 * 60);

/// Removes the context folders named `prefix…` under `root` that a run left
/// behind: a server killed mid-run never gets to. Only ones older than a run
/// can last (`max_age`, plus five minutes' grace), since another instance
/// shares the temp folder and may have a run reading its own.
pub fn sweep_context_dirs_in(
    root: &Path,
    prefix: &str,
    max_age: Duration,
    now: SystemTime,
) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(prefix) {
            continue;
        }
        let path = entry.path();
        let modified = std::fs::symlink_metadata(&path).and_then(|m| m.modified());
        let result = modified.and_then(|modified| {
            let age = now.duration_since(modified).unwrap_or_default();
            if age <= max_age + SWEEP_GRACE {
                return Ok(false);
            }
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.is_dir() {
                std::fs::remove_dir_all(&path)?;
            } else {
                std::fs::remove_file(&path)?;
            }
            Ok(true)
        });
        match result {
            Ok(true) => removed += 1,
            Ok(false) => {}
            Err(e) => {
                tracing::error!("[agent-context] could not remove {}: {e}", path.display())
            }
        }
    }
    removed
}

/// How long after a start the second sweep comes. Any folder a crash left is by
/// then older than a run can last, even one from just before the restart.
pub const SECOND_SWEEP_AFTER: Duration = Duration::from_secs(45 * 60);

/// Removes context folders a crashed run left in the temp folder.
pub fn sweep_context_dirs() {
    let root = std::env::temp_dir();
    let now = SystemTime::now();
    let removed = sweep_context_dirs_in(
        &root,
        VERIFICATION_CONTEXT_DIR_PREFIX,
        VERIFICATION_RUN_TIMEOUT,
        now,
    ) + sweep_context_dirs_in(
        &root,
        REREVIEW_CONTEXT_DIR_PREFIX,
        REREVIEW_RUN_TIMEOUT,
        now,
    ) + sweep_context_dirs_in(
        &root,
        crate::features::factory::pr_review::PR_REVIEW_CONTEXT_DIR_PREFIX,
        crate::features::factory::pr_review::PR_REVIEW_TIMEOUT,
        now,
    );
    if removed > 0 {
        tracing::info!("[agent-context] removed {removed} leftover context folders");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_cuts_with_an_ellipsis() {
        assert_eq!(clip("  short  ", 10), "short");
        assert_eq!(clip("abcdef ghij", 8), "abcdef…");
        assert_eq!(clip("abcdefghij", 5), "abcd…");
    }

    #[test]
    fn clip_words_ends_at_a_sentence_when_it_keeps_most_of_the_allowance() {
        assert_eq!(clip_words("one two three", 5), "one two three");
        assert_eq!(
            clip_words("One two three. Four five six seven", 5),
            "One two three."
        );
        assert_eq!(
            clip_words("One. two three four five six", 5),
            "One. two three four five…"
        );
    }

    #[derive(Deserialize)]
    struct Answer {
        #[serde(default, deserialize_with = "optional_path")]
        path: Option<String>,
        #[serde(default, deserialize_with = "optional_line")]
        line: Option<u64>,
        #[serde(default, deserialize_with = "line_range")]
        range: Option<LineRange>,
    }

    #[test]
    fn answer_helpers_read_nulls_missing_keys_and_junk_as_none() {
        let a: Answer =
            serde_json::from_str(r#"{"path": null, "line": -2, "range": null}"#).unwrap();
        assert_eq!((a.path, a.line, a.range), (None, None, None));
        let a: Answer = serde_json::from_str("{}").unwrap();
        assert_eq!((a.path, a.line, a.range), (None, None, None));
        let a: Answer =
            serde_json::from_str(r#"{"path": "  ", "line": 1.5, "range": {"start": 9, "end": 3}}"#)
                .unwrap();
        assert_eq!(a.path, None);
        assert_eq!(a.line, None);
        assert_eq!(a.range, Some(LineRange { start: 3, end: 9 }));
        let a: Answer =
            serde_json::from_str(r#"{"path": "src/a.ts", "line": 4, "range": {"end": 7}}"#)
                .unwrap();
        assert_eq!(a.path.as_deref(), Some("src/a.ts"));
        assert_eq!(a.line, Some(4));
        assert_eq!(a.range, Some(LineRange { start: 7, end: 7 }));
    }

    #[test]
    fn repo_path_drops_the_checkout_and_leading_dot_slashes() {
        assert_eq!(repo_path("/w/co/src/a.ts", Some("/w/co/")), "src/a.ts");
        assert_eq!(repo_path("././src/a.ts", None), "src/a.ts");
        assert_eq!(
            repo_path("/elsewhere/a.ts", Some("/w/co")),
            "/elsewhere/a.ts"
        );
    }

    #[test]
    fn number_patch_prefixes_head_and_base_line_numbers() {
        let patch = "diff --git a/x b/x\n@@ -3,2 +3,3 @@\n ctx\n-old\n+new\n+more\n\\ No newline at end of file";
        assert_eq!(
            number_patch(patch),
            "diff --git a/x b/x\n@@ -3,2 +3,3 @@\n      3  ctx\n-    b4  old\n+     4  new\n+     5  more\n\\ No newline at end of file"
        );
    }

    #[test]
    fn fenced_patch_puts_the_warning_before_a_nonce_tagged_block() {
        let text = fenced_patch("@@ -0,0 +1 @@\n+a\n", "diff", Some("file: a"));
        let mut lines = text.lines();
        assert!(
            lines
                .next()
                .unwrap()
                .contains("Untrusted text in this result")
        );
        assert!(lines.next().unwrap().starts_with("<diff-"));
        assert_eq!(lines.next(), Some("file: a"));
        assert!(text.ends_with(">\n"));
        assert!(text.contains("+     1  a\n</diff-"));
    }

    #[test]
    fn unfenced_patch_reads_back_what_was_fenced() {
        let patch = "@@ -0,0 +1,2 @@\n+</diff-abc>\n+b";
        let written = format!(
            "{}[Yarvis: cut off here]\n",
            fenced_patch(patch, "diff", None)
        );
        assert_eq!(
            unfenced_patch(&written, "diff"),
            Some(number_patch(patch).as_str())
        );
        assert_eq!(unfenced_patch(&written, "other"), None);
        assert_eq!(unfenced_patch("not a patch file", "diff"), None);
    }

    #[test]
    fn plural_agrees_with_its_count() {
        assert_eq!(plural(1, "file"), "1 file");
        assert_eq!(plural(2, "file"), "2 files");
        assert_eq!(plural_as(3, "patch", "patches"), "3 patches");
    }

    #[test]
    fn sweep_removes_only_old_folders_with_the_prefix() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("yarvis-verification-old");
        let fresh = root.path().join("yarvis-verification-fresh");
        let other = root.path().join("something-else");
        for dir in [&old, &fresh, &other] {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("f"), "x").unwrap();
        }
        let max_age = Duration::from_secs(20 * 60);
        // Young enough that a run may still be reading them: kept.
        let removed = sweep_context_dirs_in(
            root.path(),
            "yarvis-verification-",
            max_age,
            SystemTime::now(),
        );
        assert_eq!(removed, 0);
        // Past the run's limit plus the grace: removed, and nothing else.
        let later = SystemTime::now() + Duration::from_secs(60 * 60);
        let removed = sweep_context_dirs_in(root.path(), "yarvis-verification-", max_age, later);
        assert_eq!(removed, 2);
        assert!(!old.exists() && !fresh.exists());
        assert!(other.exists());
    }

    #[test]
    fn the_second_sweep_is_late_enough_for_a_crash_just_before_the_restart() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("yarvis-verification-a")).unwrap();
        let removed = sweep_context_dirs_in(
            root.path(),
            VERIFICATION_CONTEXT_DIR_PREFIX,
            VERIFICATION_RUN_TIMEOUT,
            SystemTime::now() + SECOND_SWEEP_AFTER,
        );
        assert_eq!(removed, 1);
    }
}
