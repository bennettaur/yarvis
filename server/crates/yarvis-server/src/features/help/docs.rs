//! The user-facing docs, embedded so the Yarvis guide can answer "where is
//! X?" from the same pages a person would read. The developer docs
//! (`development.md`, the security review, the port notes) are left out
//! because they describe the codebase, not the app.
//!
//! Keyed by the path under `docs/` without `.md`. A link in a top-level page
//! (`features/pr-review.md`) becomes a key once `.md` is stripped; links
//! inside `features/` are relative to that folder and don't.

use std::collections::HashSet;
use std::sync::LazyLock;

use serde::Serialize;

macro_rules! doc {
    ($name:literal) => {
        (
            $name,
            include_str!(concat!("../../../../../../docs/", $name, ".md")),
        )
    };
}

const DOCS: &[(&str, &str)] = &[
    doc!("getting-started"),
    doc!("configuration"),
    doc!("server"),
    doc!("voice-server"),
    doc!("features/agent-field"),
    doc!("features/assistant"),
    doc!("features/browser"),
    doc!("features/calendar-and-alarms"),
    doc!("features/clipboard"),
    doc!("features/devices"),
    doc!("features/factory"),
    doc!("features/heads-down"),
    doc!("features/issues-and-tasks"),
    doc!("features/keyboard-shortcuts"),
    doc!("features/mcp"),
    doc!("features/omni-view"),
    doc!("features/pr-review"),
    doc!("features/quick-chat"),
    doc!("features/reflect"),
    doc!("features/review-workspaces"),
    doc!("features/scheduled-jobs"),
    doc!("features/telegram"),
    doc!("features/terminals"),
    doc!("features/voice"),
    doc!("features/workspaces"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct DocSection {
    pub doc: &'static str,
    /// The heading chain down to this section, e.g. "Configuration › Secrets".
    pub heading: String,
    pub text: String,
}

/// A `#` to `###` heading's level and title. `####` and deeper are not
/// headings here, and neither is a `#` with no space after it.
fn heading(line: &str) -> Option<(usize, String)> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=3).contains(&hashes) {
        return None;
    }
    let rest = &line[hashes..];
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    if rest.is_empty() {
        return None;
    }
    // A closing run of `#`s is decoration, as in `## Title ##`.
    let title = rest.trim_end().trim_end_matches('#').trim_end();
    let title = if title.is_empty() {
        rest.chars().next().map(String::from).unwrap_or_default()
    } else {
        title.to_string()
    };
    Some((hashes, title))
}

fn is_fence(line: &str) -> bool {
    let line = line.trim_start();
    line.starts_with("```") || line.starts_with("~~~")
}

/// Splits a page at its `#` to `###` headings. Deeper headings stay inside
/// their parent section, which keeps sections big enough to answer from.
/// Lines inside code fences are never headings, since shell comments start
/// with `#` too.
pub fn split_sections(doc: &'static str, markdown: &str) -> Vec<DocSection> {
    let mut sections = Vec::new();
    let mut chain: Vec<String> = Vec::new();
    let mut lines: Vec<&str> = Vec::new();
    let mut in_fence = false;

    let mut flush = |chain: &[String], lines: &mut Vec<&str>| {
        let text = lines.join("\n").trim().to_string();
        if !text.is_empty() {
            sections.push(DocSection {
                doc,
                heading: chain.join(" › "),
                text,
            });
        }
        lines.clear();
    };

    for line in markdown.split('\n') {
        if is_fence(line) {
            in_fence = !in_fence;
        }
        let Some((level, title)) = (!in_fence).then(|| heading(line)).flatten() else {
            lines.push(line);
            continue;
        };
        flush(&chain, &mut lines);
        // A `###` straight under a `#` leaves an empty level; it joins as an
        // empty segment.
        chain.resize(level - 1, String::new());
        chain.push(title);
    }
    flush(&chain, &mut lines);
    sections
}

static SECTIONS: LazyLock<Vec<DocSection>> = LazyLock::new(|| {
    DOCS.iter()
        .flat_map(|(doc, markdown)| split_sections(doc, markdown))
        .collect()
});

pub fn doc_names() -> Vec<&'static str> {
    DOCS.iter().map(|(name, _)| *name).collect()
}

// Beyond the usual filler words, "set", "up" and "yarvis" appear in most
// questions ("how do I set up Yarvis to…") and would match every page.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "can", "do", "does", "for", "how", "i", "in", "is", "it", "my", "of",
    "on", "or", "set", "the", "to", "up", "what", "where", "with", "yarvis",
];

fn search_terms(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    query
        .to_lowercase()
        .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit())
        .filter(|t| t.len() > 1 && !STOPWORDS.contains(t))
        .filter(|t| seen.insert(t.to_string()))
        .map(str::to_string)
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct DocMatch {
    pub doc: &'static str,
    pub heading: String,
    pub snippet: String,
    pub score: f64,
}

const SNIPPET_CHARS: usize = 600;
const HEADING_WEIGHT: usize = 4;
const MAX_BODY_HITS: usize = 5;

/// The first `max` characters of `text`, and whether it was longer.
fn clip(text: &str, max: usize) -> (&str, bool) {
    match text.char_indices().nth(max) {
        Some((at, _)) => (&text[..at], true),
        None => (text, false),
    }
}

/// Keyword search over the doc sections. A term in a heading counts for more
/// than one in the body, and each body term is capped so a section that
/// repeats one word can't outrank one that mentions every word once. The
/// docs are small enough that a scan per query is cheap.
pub fn search_docs(query: &str, limit: usize) -> Vec<DocMatch> {
    let terms = search_terms(query);
    if terms.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<DocMatch> = Vec::new();
    for section in SECTIONS.iter() {
        let heading = section.heading.to_lowercase();
        let body = section.text.to_lowercase();
        let mut score = 0usize;
        let mut matched = 0usize;
        for term in &terms {
            let in_heading = heading.matches(term.as_str()).count();
            let in_body = body.matches(term.as_str()).count().min(MAX_BODY_HITS);
            if in_heading + in_body > 0 {
                matched += 1;
            }
            score += in_heading * HEADING_WEIGHT + in_body;
        }
        if score == 0 {
            continue;
        }
        // Covering more of the question beats repeating one word of it.
        let score = score as f64 * matched as f64 / terms.len() as f64;
        let (snippet, clipped) = clip(&section.text, SNIPPET_CHARS);
        scored.push(DocMatch {
            doc: section.doc,
            heading: section.heading.clone(),
            snippet: if clipped {
                format!("{snippet}…")
            } else {
                snippet.to_string()
            },
            score: (score * 100.0).round() / 100.0,
        });
    }
    scored.sort_by(|a, b| b.score.total_cmp(&a.score));
    scored.truncate(limit);
    scored
}

// About 6k tokens: room for the longest page (workspaces, ~20 KB) while
// keeping one tool result from crowding out the guide's own context.
const MAX_READ_CHARS: usize = 24_000;

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ReadDoc {
    Text {
        doc: &'static str,
        text: String,
        truncated: bool,
    },
    /// The section asked for matched no heading; these are the real ones.
    Headings {
        doc: &'static str,
        headings: Vec<String>,
    },
}

/// One page, or the sections of it whose heading contains `section`
/// (case-insensitive). `None` when the page doesn't exist.
pub fn read_doc(doc: &str, section: Option<&str>) -> Option<ReadDoc> {
    let name = doc.strip_suffix(".md").unwrap_or(doc);
    let &(name, markdown) = DOCS.iter().find(|(n, _)| *n == name)?;
    let mut text = markdown.to_string();
    if let Some(needle) = section.map(str::trim).filter(|s| !s.is_empty()) {
        let needle = needle.to_lowercase();
        let sections = split_sections(name, markdown);
        let hits: Vec<&DocSection> = sections
            .iter()
            .filter(|s| s.heading.to_lowercase().contains(&needle))
            .collect();
        if hits.is_empty() {
            return Some(ReadDoc::Headings {
                doc: name,
                headings: sections.into_iter().map(|s| s.heading).collect(),
            });
        }
        text = hits
            .iter()
            .map(|s| format!("## {}\n\n{}", s.heading, s.text))
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    let (clipped, truncated) = clip(&text, MAX_READ_CHARS);
    Some(ReadDoc::Text {
        doc: name,
        text: clipped.to_string(),
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headings(sections: &[DocSection]) -> Vec<&str> {
        sections.iter().map(|s| s.heading.as_str()).collect()
    }

    #[test]
    fn splits_at_headings_and_keeps_the_chain() {
        let sections = split_sections("p", "# Top\nintro\n## Child\nbody\n### Leaf\nleaf body");
        assert_eq!(
            headings(&sections),
            ["Top", "Top › Child", "Top › Child › Leaf"]
        );
    }

    #[test]
    fn doesnt_read_a_shell_comment_in_a_code_fence_as_a_heading() {
        let sections = split_sections("p", "# Top\n```bash\n# install it\nbrew install x\n```");
        assert_eq!(sections.len(), 1);
        assert!(sections[0].text.contains("# install it"));
    }

    #[test]
    fn keeps_deeper_headings_inside_their_parent() {
        let sections = split_sections("p", "## A\n#### Detail\ntext");
        assert_eq!(sections.len(), 1);
        assert!(sections[0].text.contains("#### Detail"));
    }

    #[test]
    fn strips_a_closing_run_of_hashes() {
        let sections = split_sections("p", "# Title ##\ntext");
        assert_eq!(headings(&sections), ["Title"]);
    }

    #[test]
    fn include_every_user_facing_feature_page() {
        // A new page under docs/features/ that isn't listed in DOCS is one the
        // guide can never find.
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../docs/features");
        let names = doc_names();
        for entry in std::fs::read_dir(dir).unwrap() {
            let file = entry.unwrap().file_name().into_string().unwrap();
            if let Some(stem) = file.strip_suffix(".md") {
                let name = format!("features/{stem}");
                assert!(names.contains(&name.as_str()), "{name} isn't embedded");
            }
        }
    }

    #[test]
    fn finds_where_a_github_token_goes() {
        let results = search_docs("where do I add my GitHub token", 5);
        let top = results.first().expect("a match");
        assert!(
            format!("{}\n{}", top.heading, top.snippet)
                .to_lowercase()
                .contains("github")
        );
    }

    #[test]
    fn ranks_a_section_covering_every_term_above_one_repeating_a_single_term() {
        let results = search_docs("1password vault", 5);
        assert!(results[0].heading.to_lowercase().contains("1password"));
    }

    #[test]
    fn returns_nothing_for_a_query_of_only_filler_words() {
        assert!(search_docs("how do I", 5).is_empty());
    }

    #[test]
    fn narrows_to_the_sections_whose_heading_matches() {
        let Some(ReadDoc::Text { text, .. }) = read_doc("configuration", Some("token scopes"))
        else {
            panic!("no text");
        };
        assert!(text.contains("Token scopes"));
    }

    #[test]
    fn lists_the_headings_when_the_section_doesnt_exist() {
        let Some(ReadDoc::Headings { headings, .. }) =
            read_doc("configuration", Some("no such heading"))
        else {
            panic!("no headings");
        };
        assert!(!headings.is_empty());
    }

    #[test]
    fn accepts_the_page_name_with_its_md_suffix() {
        assert!(read_doc("features/pr-review.md", None).is_some());
    }

    #[test]
    fn is_none_for_a_page_that_doesnt_exist() {
        assert!(read_doc("development", None).is_none());
        assert!(read_doc("constructor", None).is_none());
        assert!(read_doc("../development", None).is_none());
    }
}
