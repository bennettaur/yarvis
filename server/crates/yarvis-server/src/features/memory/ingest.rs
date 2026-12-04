//! Document ingest: a pasted text or a fetched page, chunked and stored as
//! `doc` memories so it can be recalled semantically.

use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::Serialize;
use serde_json::{Map, Value};
use yarvis_llm::error::client_error;
use yarvis_llm::untrusted::{UntrustedGetError, get_untrusted};
use yarvis_llm::url_safety::OutboundUrlOptions;

use super::embedder::Embedder;
use super::store::{MemoryInput, MemoryStore, MemoryWrite};
use super::{MemoryError, MemoryKind, is_js_space, utf16_len, utf16_prefix};

/// Hard cap on a fetched document, after which the fetch is abandoned.
const MAX_FETCH_BYTES: usize = 5 * 1024 * 1024;

/// One deadline for the fetch and its body, so a slow host can't hold a
/// request open.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// Target size for a single embedded chunk, in UTF-16 units as the sidecar
/// counted them.
pub const CHUNK_CHARS: usize = 1000;

const USER_AGENT: &str = "yarvis/0.1 (+local assistant)";

static SCRIPT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<script.*?</script>").unwrap());
static STYLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<style.*?</style>").unwrap());
static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
static TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap());

/// The entities decoded, in the order the sidecar replaced them: `&amp;lt;`
/// becomes `<`, as it did there.
static ENTITIES: LazyLock<[(Regex, &str); 6]> = LazyLock::new(|| {
    [
        ("&nbsp;", " "),
        ("&amp;", "&"),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
    ]
    .map(|(entity, text)| (Regex::new(&format!("(?i){entity}")).unwrap(), text))
});

/// Collapses runs of whitespace to one space and trims the ends.
fn collapse_whitespace(text: &str) -> String {
    text.split(is_js_space)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Strips HTML to readable text: drops script and style blocks, removes tags,
/// and decodes the handful of entities that show up most. Good enough to feed
/// article text into the embedder, not an HTML parser.
pub fn html_to_text(html: &str) -> String {
    let text = SCRIPT.replace_all(html, " ");
    let text = STYLE.replace_all(&text, " ");
    let mut text = TAG.replace_all(&text, " ").into_owned();
    for (entity, replacement) in ENTITIES.iter() {
        if let std::borrow::Cow::Owned(replaced) = entity.replace_all(&text, *replacement) {
            text = replaced;
        }
    }
    collapse_whitespace(&text)
}

/// The sidecar's `/(?<=[.!?])\s+|\n{2,}/` split: after sentence punctuation
/// at a run of whitespace, and anywhere at a run of blank lines. Rust's regex
/// has no lookbehind, so it is a scan.
fn split_units(text: &str) -> Vec<&str> {
    let mut units = Vec::new();
    let mut start = 0;
    let mut prev: Option<char> = None;
    let mut chars = text.char_indices().peekable();
    while let Some((pos, c)) = chars.next() {
        let run: Option<fn(char) -> bool> =
            if is_js_space(c) && matches!(prev, Some('.' | '!' | '?')) {
                Some(is_js_space)
            } else if c == '\n' && chars.peek().is_some_and(|&(_, next)| next == '\n') {
                Some(|n| n == '\n')
            } else {
                None
            };
        let Some(in_run) = run else {
            prev = Some(c);
            continue;
        };
        let mut end = pos + c.len_utf8();
        let mut last = c;
        while let Some(&(p, next)) = chars.peek() {
            if !in_run(next) {
                break;
            }
            end = p + next.len_utf8();
            last = next;
            chars.next();
        }
        units.push(&text[start..pos]);
        start = end;
        prev = Some(last);
    }
    units.push(&text[start..]);
    units
}

/// Splits text into chunks of roughly `max_chars`, breaking on paragraph then
/// sentence boundaries so chunks stay coherent for recall. A single unit over
/// the limit is hard-split so nothing is dropped.
pub fn chunk_text(text: &str, max_chars: usize) -> Vec<String> {
    let clean = text.trim_matches(is_js_space);
    if clean.is_empty() {
        return Vec::new();
    }
    if utf16_len(clean) <= max_chars {
        return vec![clean.to_string()];
    }
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_len = 0;
    for unit in split_units(clean) {
        let piece = unit.trim_matches(is_js_space);
        if piece.is_empty() {
            continue;
        }
        let piece_len = utf16_len(piece);
        if !current.is_empty() && current_len + piece_len + 1 > max_chars {
            chunks.push(std::mem::take(&mut current));
            current_len = 0;
        }
        if piece_len > max_chars {
            let mut rest = piece;
            while !rest.is_empty() {
                let mut head = utf16_prefix(rest, max_chars);
                if head.is_empty() {
                    // A limit smaller than one character still moves forward.
                    head = &rest[..rest.chars().next().map_or(0, char::len_utf8)];
                }
                chunks.push(head.trim_matches(is_js_space).to_string());
                rest = &rest[head.len()..];
            }
            continue;
        }
        if !current.is_empty() {
            current.push(' ');
            current_len += 1;
        }
        current.push_str(piece);
        current_len += piece_len;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IngestResult {
    pub source: String,
    pub chunks: usize,
}

/// Chunks a document and stores each chunk as a `doc` memory recording its
/// source, title and position, embedded and inserted in one batch.
pub async fn ingest_document(
    store: &MemoryStore,
    embedder: &Embedder,
    text: &str,
    source: &str,
    title: Option<&str>,
) -> Result<IngestResult, MemoryError> {
    let chunks = chunk_text(text, CHUNK_CHARS);
    let of = chunks.len();
    let title = title.unwrap_or(source);
    let items: Vec<MemoryInput> = chunks
        .into_iter()
        .enumerate()
        .map(|(i, content)| {
            let metadata = Map::from_iter([
                ("source".to_string(), Value::from(source)),
                ("title".to_string(), Value::from(title)),
                ("chunk".to_string(), Value::from(i)),
                ("of".to_string(), Value::from(of)),
            ]);
            MemoryInput {
                content,
                write: MemoryWrite {
                    kind: Some(MemoryKind::Doc),
                    metadata: Some(metadata),
                    ..MemoryWrite::default()
                },
            }
        })
        .collect();
    store.add_many(embedder, items).await?;
    Ok(IngestResult {
        source: source.to_string(),
        chunks: of,
    })
}

/// A fetched page's text and title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedText {
    pub text: String,
    pub title: String,
}

/// Fetches a URL and returns its body as plain text (HTML stripped), through
/// [`get_untrusted`]: the SSRF check on every redirect hop, a connection to
/// the checked address, a size cap, and a deadline covering the body read.
/// The error is the message the route answers with. `options` relaxes the
/// check only for tests against a local server.
pub async fn fetch_url_text(url: &str, options: OutboundUrlOptions) -> Result<FetchedText, String> {
    let response = get_untrusted(
        url,
        &[("user-agent", USER_AGENT)],
        MAX_FETCH_BYTES,
        FETCH_TIMEOUT,
        options,
    )
    .await
    .map_err(|e| match e {
        UntrustedGetError::Fetch(e) => client_error(&e),
        other => other.to_string(),
    })?;
    if !(200..300).contains(&response.status) {
        return Err(format!("fetch {url} -> {}", response.status));
    }
    let body = match response.body {
        Some(body) if !matches!(response.status, 204 | 205) => body,
        _ => return Err("empty response body".into()),
    };
    let body = String::from_utf8_lossy(&body);
    // `TextDecoder` drops a leading byte-order mark.
    let body = body.strip_prefix('\u{feff}').unwrap_or(&body);
    if response
        .content_type
        .as_deref()
        .is_some_and(|t| t.contains("html"))
    {
        let title = TITLE
            .captures(body)
            .and_then(|c| c.get(1))
            .map_or_else(|| url.to_string(), |m| html_to_text(m.as_str()));
        return Ok(FetchedText {
            text: html_to_text(body),
            title,
        });
    }
    Ok(FetchedText {
        text: body.to_string(),
        title: url.to_string(),
    })
}
