//! Azure Boards keeps descriptions and comments as HTML, but the issue views
//! render Markdown. This converts the subset the Azure editor writes and
//! reduces anything else to its text.
//!
//! The HTML is untrusted: anyone who can edit a work item writes it. The
//! tokenizer is linear on any input and decodes entities once. Decoded text can
//! still spell out `<img ...>` or Markdown, so the output is untrusted
//! Markdown, safe only because the renderer drops raw HTML and filters link
//! schemes.

use std::collections::HashMap;

use html5gum::emitters::default::DefaultEmitter;
use html5gum::{Token, Tokenizer};
use url::Url;

/// Elements whose content is never meant to be read.
const SKIPPED: [&str; 5] = ["script", "style", "noscript", "template", "head"];

/// Elements that end a paragraph-like block.
const BLOCKS: [&str; 7] = ["p", "div", "ul", "ol", "table", "tr", "blockquote"];

const VOID: [&str; 19] = [
    "area", "base", "basefont", "br", "col", "command", "embed", "frame", "hr", "img", "input",
    "isindex", "keygen", "link", "meta", "param", "source", "track", "wbr",
];

fn heading_level(name: &str) -> Option<usize> {
    match name.as_bytes() {
        [b'h', level @ b'1'..=b'6'] => Some(usize::from(level - b'0')),
        _ => None,
    }
}

fn emphasis(name: &str) -> Option<&'static str> {
    match name {
        "strong" | "b" => Some("**"),
        "em" | "i" => Some("_"),
        _ => None,
    }
}

// Whether start tag `opening` ends the still-open element `open`, as browsers
// do for unclosed tags.
fn implicitly_closes(opening: &str, open: &str) -> bool {
    match opening {
        "a" | "li" | "option" => open == opening,
        "tr" => matches!(open, "tr" | "th" | "td"),
        "th" => open == "th",
        "td" => matches!(open, "thead" | "th" | "td"),
        "body" => matches!(open, "head" | "link" | "script"),
        "dd" | "dt" => matches!(open, "dd" | "dt"),
        "rt" | "rp" => matches!(open, "rt" | "rp"),
        "tbody" | "tfoot" => matches!(open, "thead" | "tbody"),
        "optgroup" => matches!(open, "optgroup" | "option"),
        "select" | "input" | "output" | "button" | "datalist" | "textarea" => matches!(
            open,
            "input" | "option" | "optgroup" | "select" | "button" | "datalist" | "textarea"
        ),
        "p" | "address" | "article" | "aside" | "blockquote" | "details" | "div" | "dl"
        | "fieldset" | "figcaption" | "figure" | "footer" | "form" | "header" | "hr" | "main"
        | "nav" | "ol" | "pre" | "section" | "table" | "ul" => open == "p",
        _ => heading_level(opening).is_some() && (open == "p" || heading_level(open).is_some()),
    }
}

/// The URL to link to, or None for anything but http(s). Brackets are
/// percent-encoded so the URL can't close the Markdown `(...)` and start a second link.
fn web_url(value: &str) -> Option<String> {
    let url = Url::parse(value.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let mut out = String::with_capacity(url.as_str().len());
    for c in url.as_str().chars() {
        if matches!(c, '(' | ')' | '<' | '>') {
            out.push_str(&format!("%{:02X}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// A fenced block whose fence is longer than any backtick run inside it.
fn fence(code: &str) -> String {
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let marks = "`".repeat((longest + 1).max(3));
    format!("\n\n{marks}\n{code}\n{marks}\n\n")
}

// The label is escaped so a `]` can't end it early. Backslashes too, or `\]`
// would escape the escape.
fn escape_label(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    for c in label.chars() {
        if matches!(c, '\\' | '[' | ']') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

struct Link {
    href: Option<String>,
    label: String,
}

#[derive(Default)]
struct Converter {
    doc: String,
    /// The open `<a>`'s label is collected apart and wrapped when it closes.
    /// An `<a>` closes any other, so there is at most one.
    link: Option<Link>,
    skip_depth: usize,
    pre_depth: usize,
    pre_text: String,
    /// The open elements, and how many of each, so a stray end tag costs
    /// nothing however deep the stack is.
    open: Vec<String>,
    open_counts: HashMap<String, usize>,
}

impl Converter {
    fn write(&mut self, text: &str) {
        match &mut self.link {
            Some(link) => link.label.push_str(text),
            None => self.doc.push_str(text),
        }
    }

    fn is_open(&self, name: &str) -> bool {
        self.open_counts.get(name).is_some_and(|count| *count > 0)
    }

    fn pop(&mut self) -> Option<String> {
        let name = self.open.pop()?;
        if let Some(count) = self.open_counts.get_mut(&name) {
            *count -= 1;
        }
        self.on_close(&name);
        Some(name)
    }

    fn start_tag(&mut self, name: &str, attribute: Option<String>, self_closing: bool) {
        while self
            .open
            .last()
            .is_some_and(|open| implicitly_closes(name, open))
        {
            self.pop();
        }
        let void = VOID.contains(&name);
        if !void {
            self.open.push(name.to_string());
            *self.open_counts.entry(name.to_string()).or_default() += 1;
        }
        self.on_open(name, attribute);
        // HTML ignores `/>`, except inside SVG and MathML.
        if self_closing && !void && (self.is_open("svg") || self.is_open("math")) {
            self.pop();
        }
    }

    fn end_tag(&mut self, name: &str) {
        if name == "br" {
            // Browsers read `</br>` as `<br>`.
            self.on_open("br", None);
        } else if VOID.contains(&name) {
            // A void element has no end tag, so a stray one is ignored.
        } else if self.is_open(name) {
            while self.pop().is_some_and(|closed| closed != name) {}
        } else if name == "p" {
            // Browsers read a stray `</p>` as an empty paragraph.
            self.start_tag("p", None, false);
            self.pop();
        }
    }

    /// `attribute` is an `<a>`'s href or an `<img>`'s src.
    fn on_open(&mut self, name: &str, attribute: Option<String>) {
        if SKIPPED.contains(&name) {
            self.skip_depth += 1;
            return;
        }
        if self.skip_depth > 0 {
            return;
        }
        if self.pre_depth > 0 {
            if name == "pre" {
                self.pre_depth += 1;
            } else if name == "br" {
                self.pre_text.push('\n');
            }
            return;
        }
        match name {
            "pre" => {
                self.pre_depth = 1;
                self.pre_text.clear();
            }
            "a" => {
                self.link = Some(Link {
                    href: attribute.as_deref().and_then(web_url),
                    label: String::new(),
                });
            }
            "img" => {
                if let Some(src) = attribute.as_deref().and_then(web_url) {
                    self.write(&format!("![]({src})"));
                }
            }
            "br" => self.write("\n"),
            "li" => self.write("\n- "),
            "code" => self.write("`"),
            _ => {
                if let Some(level) = heading_level(name) {
                    self.write(&format!("\n\n{} ", "#".repeat(level)));
                } else if let Some(mark) = emphasis(name) {
                    self.write(mark);
                }
            }
        }
    }

    fn on_text(&mut self, text: &str) {
        if self.skip_depth > 0 {
            return;
        }
        if self.pre_depth > 0 {
            self.pre_text.push_str(text);
        } else if text.contains('\u{a0}') {
            // The Azure editor pads with `&nbsp;`.
            self.write(&text.replace('\u{a0}', " "));
        } else {
            self.write(text);
        }
    }

    fn on_close(&mut self, name: &str) {
        if SKIPPED.contains(&name) {
            self.skip_depth = self.skip_depth.saturating_sub(1);
            return;
        }
        if self.skip_depth > 0 {
            return;
        }
        if self.pre_depth > 0 {
            if name == "pre" {
                self.pre_depth -= 1;
                if self.pre_depth == 0 {
                    let block = fence(self.pre_text.trim());
                    self.write(&block);
                }
            }
            return;
        }
        if name == "a"
            && let Some(Link { href, label }) = self.link.take()
        {
            let label = escape_label(label.trim());
            match href {
                Some(href) => {
                    let label = if label.is_empty() { &href } else { &label };
                    self.write(&format!("[{label}]({href})"));
                }
                None => self.write(&label),
            }
        } else if heading_level(name).is_some() || BLOCKS.contains(&name) {
            self.write("\n\n");
        } else if name == "code" {
            self.write("`");
        } else if let Some(mark) = emphasis(name) {
            self.write(mark);
        }
    }

    fn finish(mut self) -> String {
        while self.pop().is_some() {}
        let mut out = String::with_capacity(self.doc.len());
        let mut blank_lines = 0;
        for line in self.doc.split('\n').map(str::trim_end) {
            if line.is_empty() {
                blank_lines += 1;
                continue;
            }
            if !out.is_empty() {
                out.push('\n');
                if blank_lines > 0 {
                    out.push('\n');
                }
            }
            blank_lines = 0;
            out.push_str(line);
        }
        out.trim().to_string()
    }
}

/// Converts Azure's description or comment HTML to Markdown for display.
pub fn html_to_markdown(html: &str) -> String {
    if html.is_empty() {
        return String::new();
    }
    let html = html.replace("\r\n", "\n").replace('\r', "\n");
    let mut emitter = DefaultEmitter::<()>::default();
    // Reads the content of <script>, <style> and the like as text, not tags.
    emitter.naively_switch_states(true);
    let mut converter = Converter::default();
    for Ok(token) in Tokenizer::new_with_emitter(&html, emitter) {
        match token {
            Token::StartTag(tag) => {
                let name = String::from_utf8_lossy(&tag.name);
                // Browsers read `<image>` as `<img>`.
                let name = if name == "image" { "img".into() } else { name };
                let wanted: &[u8] = if name == "a" { b"href" } else { b"src" };
                let attribute = tag
                    .attributes
                    .get(wanted)
                    .map(|value| String::from_utf8_lossy(value).into_owned());
                converter.start_tag(&name, attribute, tag.self_closing);
            }
            Token::EndTag(tag) => converter.end_tag(&String::from_utf8_lossy(&tag.name)),
            Token::String(text) => converter.on_text(&String::from_utf8_lossy(&text)),
            _ => {}
        }
    }
    converter.finish()
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Plain text the user typed as HTML for Azure: escaped, one `<div>` per line
/// as the Azure editor writes it, with blank lines kept.
pub fn text_to_html(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .split('\n')
        .map(|line| {
            if line.trim().is_empty() {
                "<div><br></div>".to_string()
            } else {
                format!("<div>{}</div>", escape_html(line))
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn converts(html: &str, markdown: &str) {
        assert_eq!(html_to_markdown(html), markdown, "{html}");
    }

    #[test]
    fn returns_an_empty_string_for_missing_input() {
        converts("", "");
    }

    #[test]
    fn turns_the_azure_editors_divs_and_breaks_into_lines() {
        converts(
            "<div>First</div><div><br></div><div>Second</div>",
            "First\n\nSecond",
        );
    }

    #[test]
    fn keeps_emphasis_code_headings_and_lists() {
        converts(
            "<h2>Plan</h2><ul><li><b>one</b></li><li><i>two</i></li></ul><p>run <code>make</code></p>",
            "## Plan\n\n- **one**\n- _two_\n\nrun `make`",
        );
    }

    #[test]
    fn keeps_web_links_and_drops_other_schemes() {
        converts(
            r#"<a href="https://x.dev/a">docs</a>"#,
            "[docs](https://x.dev/a)",
        );
        converts(r#"<a href="javascript:alert(1)">click</a>"#, "click");
    }

    #[test]
    fn drops_script_and_style_contents_entirely() {
        converts("<script>alert(1)</script><style>p{}</style>ok", "ok");
        converts("<script>alert(1)</script >ok", "ok");
    }

    #[test]
    fn decodes_entities_as_text() {
        converts(
            "<div>a &lt;b&gt; &amp; c&nbsp;d &#39;e&#x27;</div>",
            "a <b> & c d 'e'",
        );
    }

    #[test]
    fn turns_an_out_of_range_numeric_entity_into_a_replacement_character() {
        converts("a &#99999999; b", "a \u{FFFD} b");
    }

    #[test]
    fn keeps_web_images_and_drops_other_image_sources() {
        converts(
            r#"<img src="https://x.dev/a.png">"#,
            "![](https://x.dev/a.png)",
        );
        converts(r#"<img src="data:image/png;base64,AAAA">"#, "");
    }

    #[test]
    fn never_lets_a_tag_through() {
        let fifty = format!("{}script{}x", "<".repeat(50), ">".repeat(50));
        for html in [
            "<scr<b>ipt>alert(1)",
            "<scr<script></script>ipt>alert(1)</script>ok",
            "<sty<style></style>le>p{}</style>ok",
            "<script>alert(1)</script >ok",
            &fifty,
            r#"<a href="https://x.dev"><i<b>mg src=x>go</a>"#,
            "<pre><scr<b>ipt>x</pre>",
            r#"<a href="https://x.dev"><img src="javascript:alert(1)">"#,
        ] {
            let markdown = html_to_markdown(html);
            let has_tag = markdown.split('<').skip(1).any(|rest| rest.contains('>'));
            assert!(!has_tag, "{html} -> {markdown}");
        }
    }

    #[test]
    fn keeps_escaped_markup_inside_a_code_block_as_text() {
        converts(
            "<pre>&lt;b&gt;bold&lt;/b&gt; &amp;lt;</pre>",
            "```\n<b>bold</b> &lt;\n```",
        );
    }

    #[test]
    fn stays_fast_on_crafted_input() {
        let spliced = format!(
            "{}{}",
            "<scr<script></script>ipt>".repeat(5_000),
            "<script>".repeat(20_000)
        );
        for (name, html) in [
            ("unclosed hrefs", "<a href=\"".repeat(20_000)),
            ("unclosed srcs", "<img src=''".repeat(20_000)),
            ("bare brackets", "<".repeat(200_000)),
            ("unclosed bold", "<b>".repeat(60_000)),
            ("spliced scripts", spliced),
            (
                "stray end tags",
                "<b>".repeat(20_000) + &"</i>".repeat(20_000),
            ),
        ] {
            let start = Instant::now();
            html_to_markdown(&html);
            // Quadratic work on these takes far longer, even unoptimized.
            assert!(start.elapsed() < Duration::from_millis(500), "{name}");
        }
    }

    #[test]
    fn closes_a_link_and_a_code_block_left_open_at_the_end() {
        converts(
            r#"<a href="https://x.dev">open label"#,
            "[open label](https://x.dev/)",
        );
        converts("<pre>unclosed <b>x", "```\nunclosed x\n```");
    }

    #[test]
    fn closes_the_first_link_when_a_second_one_opens() {
        converts(
            r#"<a href="https://a.dev">one <a href="https://b.dev">two</a> three</a>"#,
            "[one](https://a.dev/)[two](https://b.dev/) three",
        );
    }

    #[test]
    fn keeps_a_crafted_href_from_closing_the_link_and_opening_another() {
        converts(
            r#"<a href="https://a.dev/x)[e](javascript:alert(1))">lbl</a>"#,
            "[lbl](https://a.dev/x%29[e]%28javascript:alert%281%29%29)",
        );
        converts(
            r#"<a href="https://a.dev">a]b</a>"#,
            r"[a\]b](https://a.dev/)",
        );
        converts(
            r#"<a href="https://a.dev">a\]b</a>"#,
            r"[a\\\]b](https://a.dev/)",
        );
    }

    #[test]
    fn makes_a_code_fence_longer_than_any_backtick_run() {
        converts("<pre>```\nafter</pre>", "````\n```\nafter\n````");
    }

    // A code block inside a link breaks the link; pinned until that's handled.
    #[test]
    fn writes_a_code_block_inside_a_link_into_the_link_label() {
        converts(
            r#"<a href="https://a.dev">x<pre>code</pre>y</a>"#,
            "[x\n\n```\ncode\n```\n\ny](https://a.dev/)",
        );
    }

    #[test]
    fn renders_pre_blocks_as_fenced_code() {
        converts("<pre>line 1<br>line 2</pre>", "```\nline 1\nline 2\n```");
    }

    #[test]
    fn escapes_markup_and_wraps_each_line_in_a_div() {
        assert_eq!(
            text_to_html("a <b>\n\nc & d"),
            "<div>a &lt;b&gt;</div><div><br></div><div>c &amp; d</div>"
        );
    }

    #[test]
    fn round_trips_plain_text() {
        let text = "Line one\n\nLine two";
        assert_eq!(html_to_markdown(&text_to_html(text)), text);
    }
}
