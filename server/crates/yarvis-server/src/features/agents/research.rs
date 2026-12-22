//! What the app does with a research run's report: checks its links, adds
//! what the run used, and saves it as an artifact.
//!
//! Done here rather than by a tool, so every run ends in an artifact and no
//! model says how much it searched.

use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;
use uuid::Uuid;

use crate::AppState;
use crate::features::artifacts::service::{MAX_ARTIFACT_CHARS, NewArtifact, create_artifact};
use crate::features::chat::tool_family::ArtifactWriter;
use crate::features::web::extract::strip_invisible;
use crate::features::web::provenance::{MARKDOWN_LINK, trim_prose};
use crate::features::web::usage::{MAX_RUN_PAGES, MAX_SEARCHES, UsageCounts, WebUse};

const MAX_TITLE_CHARS: usize = 150;
/// Room for the closing line under the artifact limit.
const FOOTER_ROOM: usize = 2_000;
const REMOVED: &str = "(link removed)";

/// What a run used, for the report and the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunUsage {
    #[serde(flatten)]
    pub counts: UsageCounts,
    pub steps: usize,
    pub tokens: u64,
}

impl RunUsage {
    pub fn describe(&self) -> String {
        let UsageCounts {
            searches,
            pages_read,
            browser_reads,
        } = self.counts;
        let mut line = format!(
            "{searches} of {MAX_SEARCHES} searches, {pages_read} of {MAX_RUN_PAGES} pages, {} steps, {} tokens",
            self.steps, self.tokens
        );
        if browser_reads > 0 {
            line.push_str(&format!(
                ", and {browser_reads} looks at your signed-in browser"
            ));
        }
        line
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub title: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavedReport {
    pub id: Uuid,
    pub title: String,
    /// The address the chat renders as a link that opens the artifact.
    pub link: String,
}

/// An address in prose, `www.` ones included, since the artifact pane links
/// those too.
static BARE_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)(?:https?://|\bwww\.)[^\s<>"'`]+"#).expect("valid regex"));

/// The report with only links the run saw left in it. One it never saw is
/// made up or built by a page to carry something out when it is clicked.
/// Images are turned into links, since showing one fetches it.
fn check_links(text: &str, web: &WebUse) -> (String, usize) {
    let text = text.replace("![", "[");
    let mut out = String::with_capacity(text.len());
    let mut removed = 0;
    let mut end = 0;
    for link in MARKDOWN_LINK.captures_iter(&text) {
        let whole = link.get(0).expect("the whole match");
        out.push_str(&check_bare(&text[end..whole.start()], web, &mut removed));
        let (label, target) = (check_bare(&link[1], web, &mut removed), &link[2]);
        if web.knows(target) {
            out.push_str(&format!("[{label}](<{target}>)"));
        } else {
            removed += 1;
            out.push_str(&format!("{label} {REMOVED}"));
        }
        end = whole.end();
    }
    out.push_str(&check_bare(&text[end..], web, &mut removed));
    (out, removed)
}

fn check_bare(text: &str, web: &WebUse, removed: &mut usize) -> String {
    BARE_LINK
        .replace_all(text, |found: &regex::Captures<'_>| {
            let written = &found[0];
            let url = trim_prose(written);
            let known = web.knows(&url) || web.knows(&format!("https://{url}"));
            if known {
                return written.to_string();
            }
            *removed += 1;
            // Prose punctuation after the address stays.
            let rest = written.strip_prefix(url.as_str()).unwrap_or_default();
            format!("{REMOVED}{rest}")
        })
        .into_owned()
}

/// The first `# ` line as the title, and the rest as the body.
fn split_title(text: &str, task: &str) -> (String, String) {
    let text = text.trim();
    let first = text.lines().next().unwrap_or_default();
    let (title, body) = match first.strip_prefix("# ") {
        Some(title) if !title.trim().is_empty() => (title.trim(), text[first.len()..].trim_start()),
        _ => (task.trim().lines().next().unwrap_or_default(), text),
    };
    let title: String = title.chars().take(MAX_TITLE_CHARS).collect();
    let title = if title.trim().is_empty() {
        "Research report".to_string()
    } else {
        title
    };
    (title, body.to_string())
}

pub fn build_report(text: &str, task: &str, web: &WebUse, usage: &RunUsage) -> Report {
    let (title, body) = split_title(&strip_invisible(text).text, task);
    let (body, removed) = check_links(&body, web);
    let (title, _) = check_links(&title, web);
    let mut content: String = body
        .chars()
        .take(MAX_ARTIFACT_CHARS - FOOTER_ROOM)
        .collect();
    content.push_str(&format!("\n\n---\n\n*This run used {}.*", usage.describe()));
    if removed > 0 {
        content.push_str(&format!(
            "\n\n*Links removed because the run never saw them: {removed}. Check the claims they were beside.*"
        ));
    }
    Report { title, content }
}

pub async fn save_report(state: &AppState, report: &Report) -> Result<SavedReport, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let saved = create_artifact(
        db,
        &state.artifacts,
        NewArtifact {
            writer: ArtifactWriter::Specialist,
            untrusted: true,
            ..NewArtifact::markdown(&report.title, Some(report.content.clone()))
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(SavedReport {
        id: saved.id,
        title: saved.title,
        link: format!("yarvis://artifact/{}", saved.id),
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn web() -> WebUse {
        WebUse::for_research(
            ["https://a.test/paper https://www.b.test/x"],
            Instant::now(),
        )
    }

    fn checked(text: &str) -> (String, usize) {
        check_links(text, &web())
    }

    #[test]
    fn keeps_links_the_run_saw() {
        assert_eq!(
            checked("Yes ([paper](https://a.test/paper#s2)), see https://a.test/paper."),
            (
                "Yes ([paper](<https://a.test/paper#s2>)), see https://a.test/paper.".into(),
                0
            )
        );
        assert_eq!(checked("at www.b.test/x").1, 0);
    }

    #[test]
    fn removes_links_the_run_never_saw() {
        for text in [
            "[more](https://evil.test/?d=secret)",
            "[more](//evil.test/x)",
            "[more](javascript:alert)",
            "![pixel](https://evil.test/p.png)",
            "[https://evil.test](https://a.test/paper)",
            "go to https://evil.test/x.",
            "go to www.evil.test/x",
            "[1]: https://evil.test/x",
        ] {
            let (out, removed) = checked(text);
            assert_eq!(removed, 1, "{text}");
            assert!(!out.contains("evil"), "{out}");
        }
    }

    #[test]
    fn an_image_becomes_a_link_so_nothing_loads_on_its_own() {
        let (out, _) = checked("![chart](https://a.test/paper)");
        assert_eq!(out, "[chart](<https://a.test/paper>)");
    }

    #[test]
    fn takes_the_title_from_the_heading_or_the_task() {
        let usage = RunUsage {
            counts: UsageCounts {
                searches: 2,
                pages_read: 3,
                browser_reads: 0,
            },
            steps: 6,
            tokens: 1200,
        };
        let report = build_report("# Heat pumps\n\nThey work.", "t", &web(), &usage);
        assert_eq!(report.title, "Heat pumps");
        assert!(report.content.starts_with("They work."));
        assert!(report.content.contains("2 of 12 searches, 3 of 15 pages"));
        let untitled = build_report("They work.", "Do heat pumps work?", &web(), &usage);
        assert_eq!(untitled.title, "Do heat pumps work?");
    }
}
