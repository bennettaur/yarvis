//! A PR comment as a model may read it: without its links, people, files and
//! code, which say whose PR it was on.

use std::sync::LazyLock;

use regex::{Captures, Regex};

static LINK: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)\b(?:[a-z][a-z0-9+.-]*://|www\.)[^\s<>()\[\]]+"));
static EMAIL: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\w.+-]+@[\w-]+(?:\.[\w-]+)+"));
/// Azure writes a mention as `@<id>`.
static MENTION: LazyLock<Regex> = LazyLock::new(|| pattern(r"@<[^>\n]+>|@\w[\w-]*(?:/[\w.-]+)*"));
static HTML_COMMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?s)<!--.*?(?:-->|\z)"));
/// The tags review bots format with. Not any `<Word>`, which can be a type in code.
static TAG: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"(?i)</?(?:a|b|blockquote|br|code|del|details|div|em|h[1-6]|hr|i|img|ins|kbd|li|ol|p|picture|pre|source|span|strong|sub|summary|sup|table|tbody|td|th|thead|tr|ul)(?:\s[^<>]*)?/?>",
    )
});
/// Anything with a slash in it, a name with an ending, or a dotfile.
static FILE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"[\w.~-]*(?:[/\\][\w.@-]+)+[/\\]?|\b[\w-]{2,}(?:\.\w+)*\.[A-Za-z]\w*|\b\w\.[A-Za-z]\w+|\B\.[A-Za-z][\w-]+",
    )
});

fn pattern(regex: &str) -> Regex {
    Regex::new(regex).expect("a valid pattern")
}

pub struct Redacted {
    pub text: String,
    /// The links, without what comes before the host, and the files.
    pub places: Vec<String>,
    pub people: Vec<String>,
}

pub fn redact(comment: &str) -> Redacted {
    let mut places = Vec::new();
    let mut people = Vec::new();
    let shown = HTML_COMMENT.replace_all(comment, "");
    let text = replace(&LINK, &without_code_blocks(&shown), "[link]", &mut places);
    let text = replace(&EMAIL, &text, "[person]", &mut people);
    let text = replace(&MENTION, &text, "[person]", &mut people);
    let text = TAG.replace_all(&text, "");
    let text = replace(&FILE, &text, "[file]", &mut places);
    for place in &mut places {
        if let Some((_, rest)) = place.split_once("://") {
            *place = rest.into();
        }
        *place = place.replace('\\', "/").trim_matches('/').into();
    }
    Redacted {
        text: text.trim().into(),
        places,
        people,
    }
}

fn replace(what: &Regex, text: &str, with: &str, found: &mut Vec<String>) -> String {
    let note = |m: &Captures| {
        found.push(m[0].to_string());
        with.to_string()
    };
    what.replace_all(text, note).into_owned()
}

/// The text outside fenced code. A fence that is never closed runs to the end,
/// as it does on the page.
fn without_code_blocks(text: &str) -> String {
    let mut open: Option<&str> = None;
    let mut kept = Vec::new();
    for line in text.lines() {
        // A fence can sit in a quote or a list.
        let line_start = |c: char| c.is_whitespace() || "->*+".contains(c);
        let start = line.trim_start_matches(line_start);
        let rest = start.trim_start_matches(if start.starts_with('~') { '~' } else { '`' });
        let fence = &start[..start.len() - rest.len()];
        match open {
            Some(opened) => {
                if fence.starts_with(opened) && rest.trim().is_empty() {
                    open = None;
                }
            }
            None if fence.len() >= 3 && !rest.contains('`') => open = Some(fence),
            None => kept.push(line),
        }
    }
    kept.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_out_links_people_and_files() {
        for (comment, text) in [
            ("See https://tracker.initech.example/PAY-12.", "See [link]"),
            ("[docs](https://initech.example/a)", "[docs]([link])"),
            ("Ask @octo-cat or @<0F3A-11>", "Ask [person] or [person]"),
            ("Mail sam@initech.example", "Mail [person]"),
            ("Move it to lib/ledger/sync.rb:12", "Move it to [file]:12"),
            (
                "Like ledger.rb, ~/.ledgerrc and .env",
                "Like [file], [file] and [file]",
            ),
            ("Rounds down. Why?", "Rounds down. Why?"),
            (
                "<details><summary>Why</summary>It <a href=\"https://initech.example/a\">rounds</a><br/></details><!-- id: 4 -->",
                "WhyIt rounds",
            ),
            ("Return Vec<LedgerSync>", "Return Vec<LedgerSync>"),
        ] {
            assert_eq!(redact(comment).text, text);
        }
    }

    #[test]
    fn drops_fenced_code_and_keeps_what_is_around_it() {
        for (comment, text) in [
            ("Before\n```rust\nlet a = 1;\n```\nAfter", "Before\nAfter"),
            ("> ~~~\n> a\n> ~~~\nAfter", "After"),
            ("Before\n````\n```\na\n````\nAfter", "Before\nAfter"),
            ("Before\n```\nnever closed", "Before"),
        ] {
            assert_eq!(redact(comment).text, text);
        }
    }
}
