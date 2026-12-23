//! What the app does with a research run's report: checks its links, adds
//! what the run used, and saves it as an artifact.
//!
//! Done here rather than by a tool, so saving a report doesn't hang on the
//! model remembering to, and no model says how much it searched.

use std::ops::Range;
use std::sync::LazyLock;

use pulldown_cmark::{Event, Options, Parser, Tag};
use regex::{Captures, Regex};
use uuid::Uuid;

use crate::AppState;
use crate::features::artifacts::service::{MAX_ARTIFACT_CHARS, NewArtifact, create_artifact};
use crate::features::artifacts::tools::artifact_link;
use crate::features::chat::tool_family::ArtifactWriter;
use crate::features::web::extract::strip_invisible;
use crate::features::web::provenance::{MARKDOWN_LINK, trim_prose};
use crate::features::web::usage::{MAX_RUN_PAGES, MAX_SEARCHES, UsageCounts, WebUse};

const MAX_TITLE_CHARS: usize = 150;
/// Room for the closing line under the artifact limit.
const FOOTER_ROOM: usize = 2_000;
const REMOVED: &str = "(link removed)";

/// What a run used, for the report and the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunUsage {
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
pub(super) struct Report {
    pub title: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedReport {
    pub id: Uuid,
    pub title: String,
    /// The address the chat renders as a link that opens the artifact.
    pub link: String,
}

/// An address in prose, `www.` ones included, since the artifact pane links
/// those too.
static BARE_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\\*<?((?:https?://|www\.[^\s.<\u{E000}])[^\s<>"'`\u{E000}]*)>?"#)
        .expect("valid regex")
});

/// Characters of an address written so the raw text doesn't look like one,
/// though Markdown reads it as one: `https\://` or `https&#58;//`.
static ESCAPED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\\+([:/.])|&(colon|sol|period);|&#([0-9]{1,7});|&#x([0-9a-f]{1,6});")
        .expect("valid regex")
});

/// `<scheme:address>`, which Markdown links whatever the scheme.
static AUTOLINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)<([a-z][a-z0-9+.\-]*):[^\s<>]*>").expect("valid regex"));

static IMAGE_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"!+\[").expect("valid regex"));

/// Stands in for a piece of code while the text around it is checked.
static CODE_MARK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("\u{E000}([0-9]+)\u{E001}").expect("valid regex"));

/// The report with only links the run saw left in it. One it never saw is
/// made up, or built by a page to carry something out when it is clicked.
/// Images are turned into links, since showing one fetches it. Code is left
/// alone, since nothing in it can be clicked.
fn check_links(text: &str, web: &WebUse) -> (String, usize) {
    let text = text.replace(['\u{E000}', '\u{E001}'], "");
    let checked = check_around_code(&text, &code_in(&text), web);
    // An edit can move where code starts and ends. A result that would be
    // edited again is one where it did, so then nothing counts as code.
    let again = check_around_code(&checked.0, &code_in(&checked.0), web);
    if again.0 == checked.0 {
        checked
    } else {
        check_around_code(&text, &[], web)
    }
}

/// Where the code spans and blocks are. Tables are on because a cell's edge
/// ends a code span.
fn code_in(text: &str) -> Vec<Range<usize>> {
    Parser::new_ext(text, Options::ENABLE_TABLES)
        .into_offset_iter()
        .filter(|(event, _)| matches!(event, Event::Code(_) | Event::Start(Tag::CodeBlock(_))))
        .map(|(_, range)| range)
        .collect()
}

fn check_around_code(text: &str, code: &[Range<usize>], web: &WebUse) -> (String, usize) {
    let mut prose = String::with_capacity(text.len());
    let mut end = 0;
    for (i, range) in code.iter().enumerate() {
        prose.push_str(&text[end..range.start]);
        prose.push_str(&format!("\u{E000}{i}\u{E001}"));
        end = range.end;
    }
    prose.push_str(&text[end..]);
    let (checked, removed) = check_prose(&prose, web);
    let restored = CODE_MARK.replace_all(&checked, |mark: &Captures<'_>| {
        let range = mark[1].parse().ok().and_then(|i: usize| code.get(i));
        range.map_or("", |r| &text[r.clone()]).to_string()
    });
    (restored.into_owned(), removed)
}

fn check_prose(text: &str, web: &WebUse) -> (String, usize) {
    let text = IMAGE_START
        .replace_all(&unescape_addresses(text), "[")
        .into_owned();
    let mut out = String::with_capacity(text.len());
    let mut removed = 0;
    let mut end = 0;
    for link in MARKDOWN_LINK.captures_iter(&text) {
        let whole = link.get(0).expect("the whole match");
        out.push_str(&check_loose(&text[end..whole.start()], web, &mut removed));
        let (label, target) = (check_label(&link[1], web, &mut removed), &link[2]);
        // `#section` points inside the report itself.
        let kept = if target.starts_with('#') {
            Some(target.to_string())
        } else {
            web.citable(target)
        };
        match kept {
            Some(target) => out.push_str(&format!("[{label}](<{target}>)")),
            None => {
                removed += 1;
                out.push_str(&format!("{label} {REMOVED}"));
            }
        }
        end = whole.end();
    }
    out.push_str(&check_loose(&text[end..], web, &mut removed));
    (out, removed)
}

/// Repeated, since undoing one escape can form another. Text nested deeper
/// than a report has reason to be loses the characters escapes are made of.
fn unescape_addresses(text: &str) -> String {
    const PASSES: usize = 8;
    let mut text = text.to_string();
    for _ in 0..PASSES {
        let next = ESCAPED.replace_all(&text, |found: &Captures<'_>| {
            let by_number = |group: usize, radix: u32| {
                found
                    .get(group)
                    .and_then(|digits| u32::from_str_radix(digits.as_str(), radix).ok())
                    .and_then(char::from_u32)
                    .filter(|c| c.is_ascii_alphanumeric() || ":/.".contains(*c))
                    .map(String::from)
            };
            let by_name = || match found.get(2)?.as_str().to_ascii_lowercase().as_str() {
                "colon" => Some(":".to_string()),
                "sol" => Some("/".to_string()),
                _ => Some(".".to_string()),
            };
            found
                .get(1)
                .map(|c| c.as_str().to_string())
                .or_else(by_name)
                .or_else(|| by_number(3, 10))
                .or_else(|| by_number(4, 16))
                .unwrap_or_else(|| found[0].to_string())
        });
        if next == text {
            return text;
        }
        text = next.into_owned();
    }
    text.replace(['&', '\\'], "")
}

/// Text outside the links `MARKDOWN_LINK` finds. It misses links with
/// brackets in their label and `[1]: address` definitions, so both are broken
/// up, which leaves their addresses as plain text.
fn check_loose(text: &str, web: &WebUse, removed: &mut usize) -> String {
    let text = text.replace("](", "] (").replace("]:", "] :");
    let text = AUTOLINK.replace_all(&text, |found: &Captures<'_>| {
        if matches!(found[1].to_ascii_lowercase().as_str(), "http" | "https") {
            return found[0].to_string();
        }
        *removed += 1;
        REMOVED.to_string()
    });
    check_bare(&text, web, removed)
}

/// Kept addresses go in `<…>`. Without it a renderer's idea of where the
/// address ends can take in text that was never checked.
fn check_bare(text: &str, web: &WebUse, removed: &mut usize) -> String {
    replace_addresses(text, web, removed, |url| format!("<{url}>"))
}

/// A link's label can't hold a link, so an address in one loses the part that
/// would make it clickable.
fn check_label(text: &str, web: &WebUse, removed: &mut usize) -> String {
    replace_addresses(text, web, removed, |url| {
        let bare = url.split_once("://").map_or(url, |(_, rest)| rest);
        bare.trim_start_matches("www.").to_string()
    })
}

fn replace_addresses(
    text: &str,
    web: &WebUse,
    removed: &mut usize,
    show: impl Fn(&str) -> String,
) -> String {
    BARE_LINK
        .replace_all(text, |found: &Captures<'_>| {
            let written = &found[1];
            let url = trim_prose(written);
            // Prose punctuation after the address stays.
            let rest = written.strip_prefix(url.as_str()).unwrap_or_default();
            let kept = web
                .citable(&url)
                .or_else(|| web.citable(&format!("https://{url}")));
            match kept {
                Some(kept) => format!("{}{rest}", show(&kept)),
                None => {
                    *removed += 1;
                    format!("{REMOVED}{rest}")
                }
            }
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

/// `cut_off` is whether the model hit its output limit partway.
pub(super) fn build_report(
    text: &str,
    task: &str,
    web: &WebUse,
    usage: &RunUsage,
    cut_off: bool,
) -> Report {
    let (title, body) = split_title(&strip_invisible(text).text, task);
    let (body, removed) = check_links(&body, web);
    let (title, _) = check_links(&title, web);
    let mut content: String = body
        .chars()
        .take(MAX_ARTIFACT_CHARS - FOOTER_ROOM)
        .collect();
    content.push_str(&format!("\n\n---\n\n*This run used {}.*", usage.describe()));
    if cut_off {
        content.push_str(
            "\n\n*The report is incomplete: the model reached its output limit while writing it.*",
        );
    }
    if removed > 0 {
        content.push_str(&format!(
            "\n\n*Links removed because the run never saw them: {removed}. Check the claims they were beside.*"
        ));
    }
    Report { title, content }
}

pub(super) async fn save_report(
    state: &AppState,
    report: &Report,
    from_browser: bool,
) -> Result<SavedReport, String> {
    let db = state.db.pool().map_err(|e| e.to_string())?;
    let saved = create_artifact(
        db,
        &state.artifacts,
        NewArtifact {
            writer: ArtifactWriter::Specialist,
            untrusted: true,
            from_browser,
            ..NewArtifact::markdown(&report.title, Some(report.content.clone()))
        },
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(SavedReport {
        id: saved.id,
        title: saved.title,
        link: artifact_link(saved.id),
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
            checked("Yes ([paper](https://a.test/paper)), see https://a.test/paper."),
            (
                "Yes ([paper](<https://a.test/paper>)), see <https://a.test/paper>.".into(),
                0
            )
        );
        assert_eq!(checked("at www.b.test/x").1, 0);
        assert_eq!(
            checked("[below](#sources)").0,
            "[below](<#sources>)",
            "a link inside the report"
        );
    }

    #[test]
    fn cuts_a_fragment_the_run_never_saw() {
        assert_eq!(
            checked("[p](https://a.test/paper#secret) https://a.test/paper#secret").0,
            "[p](<https://a.test/paper>) <https://a.test/paper>"
        );
        let web = web();
        web.learn_link("https://a.test/paper#s2");
        let text = "[p](<https://a.test/paper#s2>)";
        assert_eq!(check_links(text, &web), (text.into(), 0));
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
            "go to _www.evil.test/x",
            "[1]: https://evil.test/x",
            r"go to https\://evil.test/x",
            r"go to www\.evil.test/x",
            "[1]: https&#58;//evil.test/x",
            "[1]: https&#x3A;&sol;/evil.test/x",
            "[a [b] c](https&colon;//evil.test/x)",
            r"[a [b] c](https:\/\/evil.test/x)",
            r"go to https\\\://evil.test/x",
            "go to www.'x.evil.test/",
            "<mailto:x@evil.test?body=secret>",
            // Not code: a cell's edge, and the end of a list item, close it.
            "| a | b |\n|---|---|\n| `x | https&#58;//evil.test/` |",
            "- a\n\n  ```\n  x\n\nhttps://evil.test/x",
        ] {
            let (out, removed) = checked(text);
            assert_eq!(removed, 1, "{text}");
            assert!(!out.contains("evil"), "{out}");
        }
    }

    // Renderers carry an address on past these characters.
    #[test]
    fn closes_an_address_before_text_that_was_not_checked() {
        for (text, expected) in [
            (
                "https://a.test/paper'@evil.test/?d=x",
                "<https://a.test/paper>'@evil.test/?d=x",
            ),
            ("https://a.test/paper`?d=x`", "<https://a.test/paper>`?d=x`"),
            (
                r"\<https://a.test/paper>'?d=x",
                "<https://a.test/paper>'?d=x",
            ),
            (
                r"\[https://a.test/paper'?d=x](https://a.test/paper)",
                r"\[a.test/paper'?d=x](<https://a.test/paper>)",
            ),
            (
                "[p](https://a.test/secret&quest;/../paper)",
                "[p](<https://a.test/paper>)",
            ),
        ] {
            assert_eq!(checked(text), (expected.into(), 0));
        }
    }

    #[test]
    fn stays_fast_on_text_built_to_nest_escapes() {
        let started = Instant::now();
        checked(&format!("{}:", "\\".repeat(90_000)));
        checked(&format!("{}58;", "&#5".repeat(30_000)));
        assert!(started.elapsed().as_secs() < 5);
    }

    #[test]
    fn breaks_links_it_cannot_check_as_one() {
        assert_eq!(
            checked("[a [b] c](/local) [x][1]\n\n[1]: https://a.test/paper").0,
            "[a [b] c] (/local) [x][1]\n\n[1] : <https://a.test/paper>"
        );
    }

    #[test]
    fn leaves_code_as_written() {
        for text in [
            "Use `vec![1, 2]` and `handlers[event](payload)`.",
            "```rust\nlet a = vec![1];\nget(\"http://localhost:3000\");\n```\n\nDone.",
            "    let a = vec![1];",
        ] {
            assert_eq!(checked(text), (text.to_string(), 0));
        }
        assert_eq!(
            checked("[`foo` docs](https://a.test/paper)").0,
            "[`foo` docs](<https://a.test/paper>)"
        );
    }

    #[test]
    fn an_image_becomes_a_link_so_nothing_loads_on_its_own() {
        for text in [
            "![chart](https://a.test/paper)",
            "!![chart](https://a.test/paper)",
        ] {
            assert_eq!(checked(text).0, "[chart](<https://a.test/paper>)");
        }
    }

    #[test]
    fn says_when_the_report_was_cut_off() {
        let usage = RunUsage {
            counts: web().counts(),
            steps: 1,
            tokens: 1,
        };
        let content = |cut_off| build_report("Text", "t", &web(), &usage, cut_off).content;
        assert!(content(true).contains("incomplete"));
        assert!(!content(false).contains("incomplete"));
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
        let report = build_report("# Heat pumps\n\nThey work.", "t", &web(), &usage, false);
        assert_eq!(report.title, "Heat pumps");
        assert!(report.content.starts_with("They work."));
        assert!(report.content.contains("2 of 12 searches, 3 of 15 pages"));
        let untitled = build_report("They work.", "Do heat pumps work?", &web(), &usage, false);
        assert_eq!(untitled.title, "Do heat pumps work?");
    }
}
