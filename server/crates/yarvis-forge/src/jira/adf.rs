//! Atlassian Document Format (ADF), the JSON tree JIRA keeps rich text in.
//!
//! `adf_to_markdown` flattens the node types normal tickets use. An unknown
//! block recurses into its children and an unknown leaf drops out, so an odd
//! shape never fails. `text_to_adf` goes the other way without parsing
//! Markdown, so what the user typed is never mangled.

use serde_json::{Value, json};

fn children(node: &Value) -> &[Value] {
    node["content"].as_array().map_or(&[], Vec::as_slice)
}

fn text_attr<'a>(node: &'a Value, name: &str) -> Option<&'a str> {
    node["attrs"][name].as_str()
}

fn apply_marks(text: &str, marks: &Value) -> String {
    let mut out = text.to_string();
    for mark in marks.as_array().into_iter().flatten() {
        out = match mark["type"].as_str() {
            Some("strong") => format!("**{out}**"),
            Some("em") => format!("*{out}*"),
            Some("code") => format!("`{out}`"),
            Some("strike") => format!("~~{out}~~"),
            Some("link") => match text_attr(mark, "href").filter(|h| !h.is_empty()) {
                Some(href) => format!("[{out}]({href})"),
                None => out,
            },
            // Underline, colour and the like have no Markdown equivalent.
            _ => out,
        };
    }
    out
}

fn inline(node: &Value) -> String {
    match node["type"].as_str() {
        Some("text") => apply_marks(node["text"].as_str().unwrap_or(""), &node["marks"]),
        Some("hardBreak") => "\n".into(),
        Some("mention") => text_attr(node, "text").unwrap_or("@mention").into(),
        Some("emoji") => text_attr(node, "text")
            .or_else(|| text_attr(node, "shortName"))
            .unwrap_or("")
            .into(),
        Some("inlineCard") => text_attr(node, "url").unwrap_or("").into(),
        Some("date") => text_attr(node, "timestamp").unwrap_or("").into(),
        _ => inline_children(node),
    }
}

fn inline_children(node: &Value) -> String {
    children(node).iter().map(inline).collect()
}

fn blocks(nodes: &[Value], separator: &str) -> String {
    nodes.iter().map(block).collect::<Vec<_>>().join(separator)
}

fn list(node: &Value, ordered: bool) -> String {
    let items = children(node).iter().enumerate().map(|(i, item)| {
        let marker = if ordered {
            format!("{}.", i + 1)
        } else {
            "-".into()
        };
        let inner = blocks(children(item), "\n\n");
        let mut lines = inner.trim().split('\n');
        let mut out = format!("{marker} {}", lines.next().unwrap_or(""));
        // Continuation lines are indented to stay in the item.
        for line in lines {
            out.push('\n');
            if !line.is_empty() {
                out.push_str("  ");
                out.push_str(line);
            }
        }
        out
    });
    items.collect::<Vec<_>>().join("\n")
}

fn quote(node: &Value) -> String {
    blocks(children(node), "\n\n")
        .split('\n')
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn block(node: &Value) -> String {
    match node["type"].as_str() {
        Some("paragraph") => inline_children(node),
        Some("heading") => {
            let level = node["attrs"]["level"].as_f64().unwrap_or(1.0);
            let hashes = "#".repeat(level.clamp(1.0, 6.0) as usize);
            format!("{hashes} {}", inline_children(node))
        }
        Some("bulletList") => list(node, false),
        Some("orderedList") => list(node, true),
        Some("codeBlock") => {
            let language = text_attr(node, "language").unwrap_or("");
            let code: String = children(node)
                .iter()
                .filter_map(|n| n["text"].as_str())
                .collect();
            format!("```{language}\n{code}\n```")
        }
        // Panels have no Markdown equivalent, so a quote keeps their text.
        Some("blockquote" | "panel") => quote(node),
        Some("rule") => "---".into(),
        // Attachments can't be inlined here.
        Some("mediaGroup" | "mediaSingle") => "_(attachment)_".into(),
        Some("table") => table(node),
        _ => blocks(children(node), "\n\n"),
    }
}

/// Replaces each run of more than `max_run` newlines with `replacement`.
fn collapse_newlines(text: &str, max_run: usize, replacement: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0;
    let flush = |out: &mut String, run: &mut usize| {
        if *run > max_run {
            out.push_str(replacement);
        } else {
            out.extend(std::iter::repeat_n('\n', *run));
        }
        *run = 0;
    };
    for c in text.chars() {
        if c == '\n' {
            run += 1;
        } else {
            flush(&mut out, &mut run);
            out.push(c);
        }
    }
    flush(&mut out, &mut run);
    out
}

fn cell_text(cell: &Value) -> String {
    let text = blocks(children(cell), " ");
    // Backslashes first, so a literal one can't merge with the pipe escaping.
    collapse_newlines(&text, 0, " ")
        .replace('\\', "\\\\")
        .replace('|', "\\|")
        .trim()
        .to_string()
}

fn table(node: &Value) -> String {
    let rows: Vec<Vec<String>> = children(node)
        .iter()
        .filter(|row| row["type"] == "tableRow")
        .map(|row| children(row).iter().map(cell_text).collect())
        .collect();
    let Some((header, body)) = rows.split_first() else {
        return String::new();
    };
    let line = |cells: &[String]| format!("| {} |", cells.join(" | "));
    let mut lines = vec![line(header), line(&vec!["---".to_string(); header.len()])];
    lines.extend(body.iter().map(|row| line(row)));
    lines.join("\n")
}

/// Flattens an ADF document into Markdown. Anything that isn't one is empty.
pub fn adf_to_markdown(doc: &Value) -> String {
    let markdown = blocks(children(doc), "\n\n");
    collapse_newlines(&markdown, 2, "\n\n").trim().to_string()
}

/// Wraps plain text in an ADF document: blank lines separate paragraphs and
/// single newlines become hard breaks. Blank text is an empty document, which
/// clears a field.
pub fn text_to_adf(text: &str) -> Value {
    let text = text.replace("\r\n", "\n");
    if text.trim().is_empty() {
        return json!({ "version": 1, "type": "doc", "content": [] });
    }
    // A longer run of newlines still separates just two paragraphs.
    let text = collapse_newlines(&text, 2, "\n\n");
    let paragraphs: Vec<Value> = text
        .split("\n\n")
        .map(|paragraph| {
            let mut nodes = Vec::new();
            for (i, line) in paragraph.split('\n').enumerate() {
                if i > 0 {
                    nodes.push(json!({ "type": "hardBreak" }));
                }
                if !line.is_empty() {
                    nodes.push(json!({ "type": "text", "text": line }));
                }
            }
            json!({ "type": "paragraph", "content": nodes })
        })
        .collect();
    json!({ "version": 1, "type": "doc", "content": paragraphs })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(content: Value) -> Value {
        json!({ "type": "doc", "content": content })
    }

    fn para(text: &str) -> Value {
        json!({ "type": "paragraph", "content": [{ "type": "text", "text": text }] })
    }

    fn marked(text: &str, mark: &str) -> Value {
        json!({ "type": "text", "text": text, "marks": [{ "type": mark }] })
    }

    fn plain(text: &str) -> Value {
        json!({ "type": "text", "text": text })
    }

    fn item(text: &str) -> Value {
        json!({ "type": "listItem", "content": [para(text)] })
    }

    #[test]
    fn renders_paragraphs_with_inline_marks() {
        let content = json!([{ "type": "paragraph", "content": [
            plain("Hello "), marked("bold", "strong"), plain(" and "), marked("code", "code"),
        ] }]);
        assert_eq!(adf_to_markdown(&doc(content)), "Hello **bold** and `code`");
    }

    #[test]
    fn renders_links_headings_and_lists() {
        let content = json!([
            { "type": "heading", "attrs": { "level": 2 }, "content": [plain("Title")] },
            { "type": "paragraph", "content": [{ "type": "text", "text": "site",
                "marks": [{ "type": "link", "attrs": { "href": "https://example.com" } }] }] },
            { "type": "bulletList", "content": [item("one"), item("two")] },
        ]);
        assert_eq!(
            adf_to_markdown(&doc(content)),
            "## Title\n\n[site](https://example.com)\n\n- one\n- two"
        );
    }

    #[test]
    fn indents_a_list_items_continuation_lines() {
        let content = json!([{ "type": "bulletList", "content": [
            { "type": "listItem", "content": [para("one"), para("more")] },
        ] }]);
        assert_eq!(adf_to_markdown(&doc(content)), "- one\n\n  more");
    }

    #[test]
    fn renders_code_blocks_with_language() {
        let content = json!([{ "type": "codeBlock", "attrs": { "language": "ts" },
            "content": [plain("const x = 1;")] }]);
        assert_eq!(adf_to_markdown(&doc(content)), "```ts\nconst x = 1;\n```");
    }

    #[test]
    fn renders_mentions_and_hard_breaks() {
        let content = json!([{ "type": "paragraph", "content": [
            { "type": "mention", "attrs": { "text": "@Jane" } },
            { "type": "hardBreak" },
            plain("line two"),
        ] }]);
        assert_eq!(adf_to_markdown(&doc(content)), "@Jane\nline two");
    }

    #[test]
    fn returns_empty_string_for_null_or_empty_documents() {
        assert_eq!(adf_to_markdown(&Value::Null), "");
        assert_eq!(adf_to_markdown(&doc(json!([]))), "");
    }

    #[test]
    fn recurses_through_unknown_block_nodes() {
        let content = json!([{ "type": "someFutureNode", "content": [para("kept")] }]);
        assert_eq!(adf_to_markdown(&doc(content)), "kept");
    }

    #[test]
    fn splits_blank_lines_into_paragraphs_and_newlines_into_breaks() {
        let adf = text_to_adf("line one\nline two\n\nsecond para");
        assert_eq!(text_to_adf("line one\nline two\n\n\nsecond para"), adf);
        assert_eq!(
            adf["content"],
            json!([
                { "type": "paragraph", "content": [
                    plain("line one"), { "type": "hardBreak" }, plain("line two"),
                ] },
                para("second para"),
            ])
        );
    }

    #[test]
    fn yields_an_empty_document_for_blank_input() {
        assert_eq!(
            text_to_adf("   "),
            json!({ "version": 1, "type": "doc", "content": [] })
        );
    }

    #[test]
    fn round_trips_plain_multi_paragraph_text() {
        let text = "First paragraph.\n\nSecond paragraph.";
        assert_eq!(adf_to_markdown(&text_to_adf(text)), text);
    }

    #[test]
    fn normalizes_crlf_to_lf() {
        assert_eq!(
            text_to_adf("a\r\nb")["content"],
            json!([{ "type": "paragraph", "content": [
                plain("a"), { "type": "hardBreak" }, plain("b"),
            ] }])
        );
    }

    #[test]
    fn numbers_ordered_lists() {
        let content =
            json!([{ "type": "orderedList", "content": [item("first"), item("second")] }]);
        assert_eq!(adf_to_markdown(&doc(content)), "1. first\n2. second");
    }

    #[test]
    fn renders_blockquotes_and_horizontal_rules() {
        let content =
            json!([{ "type": "blockquote", "content": [para("quoted")] }, { "type": "rule" }]);
        assert_eq!(adf_to_markdown(&doc(content)), "> quoted\n\n---");
    }

    #[test]
    fn renders_a_table_and_escapes_pipes_and_backslashes() {
        let cell = |text: &str| json!({ "type": "tableCell", "content": [para(text)] });
        let content = json!([{ "type": "table", "content": [
            { "type": "tableRow", "content": [cell("a"), cell("b")] },
            { "type": "tableRow", "content": [cell("c | d"), cell("x\\y")] },
        ] }]);
        assert_eq!(
            adf_to_markdown(&doc(content)),
            "| a | b |\n| --- | --- |\n| c \\| d | x\\\\y |"
        );
    }

    #[test]
    fn applies_em_and_strike_and_leaves_a_link_without_href_bare() {
        let content = json!([{ "type": "paragraph", "content": [
            marked("italic", "em"), plain(" and "), marked("gone", "strike"),
            plain(" and "), marked("plain", "link"),
        ] }]);
        assert_eq!(
            adf_to_markdown(&doc(content)),
            "*italic* and ~~gone~~ and plain"
        );
    }
}
