//! Fetches a public web page as text, as an anonymous visitor would see it.

use std::time::Duration;

use yarvis_llm::error::{LlmError, TransportKind};
use yarvis_llm::untrusted::{UntrustedGetError, get_untrusted};
use yarvis_llm::url_safety::OutboundUrlOptions;

use super::extract::is_js_space;

/// Hard cap on a page's body, after which the read is aborted.
pub const MAX_FETCH_BYTES: usize = 5 * 1024 * 1024;
/// Covers the whole redirect chain and the body read, so a slow host can't
/// stall a turn.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
/// `get_untrusted` follows at most this many.
const MAX_REDIRECTS: usize = 5;

/// Content types read as text. Anything else (PDFs, images, archives) is
/// refused rather than decoded into noise the model would then try to make
/// sense of.
const TEXT_TYPES: &[&str] = &[
    "text/html",
    "application/xhtml+xml",
    "text/plain",
    "text/markdown",
    "text/csv",
    "application/json",
];

/// Why a page couldn't be read. Only `Refused`'s message is ours to repeat;
/// a transport failure can name internal details.
#[derive(Debug, thiserror::Error)]
pub enum WebFetchError {
    #[error("{0}")]
    Refused(String),
    #[error("the request failed")]
    Failed(#[source] LlmError),
}

impl WebFetchError {
    /// A message safe to hand the model.
    pub fn describe(&self) -> String {
        self.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedPage {
    /// Where the body came from, after redirects.
    pub url: String,
    /// The media type without parameters, e.g. `text/html`.
    pub content_type: String,
    pub body: String,
}

#[derive(Debug, Clone, Copy)]
pub struct FetchOptions {
    pub timeout: Duration,
    /// `allow_loopback` is for tests against a local server.
    pub outbound: OutboundUrlOptions,
}

impl Default for FetchOptions {
    fn default() -> Self {
        Self {
            timeout: FETCH_TIMEOUT,
            outbound: OutboundUrlOptions::default(),
        }
    }
}

/// Fetches `url` through `yarvis_llm::untrusted`: the SSRF guard on every
/// redirect hop, and a connection pinned to the address it checked. The
/// deadline covers the body read too. No cookies or credentials are sent.
pub async fn fetch_web_page(
    url: &str,
    options: FetchOptions,
) -> Result<FetchedPage, WebFetchError> {
    let refused = |message: String| WebFetchError::Refused(message);
    let response = get_untrusted(
        url,
        &[
            ("user-agent", "yarvis/0.1 (+local assistant)"),
            (
                "accept",
                "text/html,application/xhtml+xml,text/plain;q=0.9,*/*;q=0.1",
            ),
        ],
        MAX_FETCH_BYTES,
        options.timeout,
        options.outbound,
    )
    .await
    .map_err(|e| match e {
        UntrustedGetError::Declared(bytes) => {
            refused(format!("the page is too large ({bytes} bytes)"))
        }
        UntrustedGetError::Exceeded(_) => {
            refused(format!("the page is larger than {MAX_FETCH_BYTES} bytes"))
        }
        UntrustedGetError::Fetch(e) => describe_fetch_error(e),
    })?;

    let Some(bytes) = response.body else {
        return Err(refused(format!("the page answered {}", response.status)));
    };
    let header = response.content_type.unwrap_or_default();
    let declared = header
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !declared.is_empty() && !TEXT_TYPES.contains(&declared.as_str()) {
        let named = if is_media_type(&declared) {
            format!("{declared} content")
        } else {
            "that content type".to_string()
        };
        return Err(refused(format!(
            "can't read {named}, only web pages and plain text"
        )));
    }

    let body = decode(&bytes, &header);
    // With no declared type a browser sniffs, so a server can't skip the
    // hidden-text screen by leaving the header off.
    let content_type = if !declared.is_empty() {
        declared
    } else if looks_like_html(&body) {
        "text/html".to_string()
    } else {
        "text/plain".to_string()
    };
    Ok(FetchedPage {
        url: response.url,
        content_type,
        body,
    })
}

fn describe_fetch_error(error: LlmError) -> WebFetchError {
    match error {
        LlmError::UrlSafety(e) => WebFetchError::Refused(e.0),
        LlmError::Transport {
            kind: TransportKind::Timeout,
            ..
        } => WebFetchError::Refused("the page took too long to load".into()),
        LlmError::Config(message) if message == "too many redirects" => WebFetchError::Refused(
            format!("the page redirected more than {MAX_REDIRECTS} times"),
        ),
        other => WebFetchError::Failed(other),
    }
}

/// A media type we are willing to repeat back in an error; anything else may
/// be text the server chose.
fn is_media_type(value: &str) -> bool {
    let part = |s: &str| {
        let mut chars = s.chars();
        let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
        !s.is_empty()
            && s.len() <= 64
            && chars.next().is_some_and(ok)
            && chars.all(|c| ok(c) || matches!(c, '.' | '+' | '-'))
    };
    value
        .split_once('/')
        .is_some_and(|(kind, sub)| part(kind) && part(sub))
}

/// What a browser would sniff as HTML when the server names no type.
fn looks_like_html(body: &str) -> bool {
    let head: String = body.chars().take(1024).collect();
    let rest = head.trim_start_matches(is_js_space).to_ascii_lowercase();
    if rest.starts_with("<!doctype html") {
        return true;
    }
    ["<html", "<head", "<body"].iter().any(|tag| {
        rest.strip_prefix(tag)
            .and_then(|after| after.chars().next())
            .is_some_and(|c| c == '>' || is_js_space(c))
    })
}

/// Decodes with the charset the server named. UTF-8 and the windows-1252
/// family (which WHATWG maps latin1, ASCII and ISO-8859-1 to) are decoded;
/// any other charset falls back to UTF-8.
fn decode(bytes: &[u8], content_type_header: &str) -> String {
    let charset = charset_of(content_type_header);
    if charset.as_deref().is_some_and(is_windows_1252_label) {
        return bytes.iter().map(|&b| windows_1252(b)).collect();
    }
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    String::from_utf8_lossy(bytes).into_owned()
}

fn charset_of(header: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let at = lower.find("charset=")?;
    let value = lower[at + "charset=".len()..].trim_start_matches(['"', '\'']);
    let name: String = value
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    (!name.is_empty()).then_some(name)
}

fn is_windows_1252_label(label: &str) -> bool {
    matches!(
        label,
        "ansi_x3.4-1968"
            | "ascii"
            | "cp1252"
            | "cp819"
            | "csisolatin1"
            | "ibm819"
            | "iso-8859-1"
            | "iso-ir-100"
            | "iso8859-1"
            | "iso88591"
            | "iso_8859-1"
            | "l1"
            | "latin1"
            | "us-ascii"
            | "windows-1252"
            | "x-cp1252"
    )
}

/// One windows-1252 byte. 0x80–0x9F hold punctuation rather than C1 controls,
/// except the five unassigned bytes, which map to the control of the same value.
fn windows_1252(byte: u8) -> char {
    const HIGH: [char; 32] = [
        '\u{20AC}', '\u{81}', '\u{201A}', '\u{192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{2C6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8D}', '\u{17D}',
        '\u{8F}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}',
        '\u{2014}', '\u{2DC}', '\u{2122}', '\u{161}', '\u{203A}', '\u{153}', '\u{9D}', '\u{17E}',
        '\u{178}',
    ];
    match byte {
        0x80..=0x9F => HIGH[usize::from(byte - 0x80)],
        b => char::from(b),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_windows_1252_and_falls_back_to_utf8() {
        assert_eq!(
            decode(
                &[0x63, 0x61, 0x66, 0xe9],
                "text/plain; charset=windows-1252"
            ),
            "café"
        );
        assert_eq!(
            decode(&[0x93, 0x94], "text/plain; charset=\"cp1252\""),
            "\u{201C}\u{201D}"
        );
        assert_eq!(decode(b"ok", "text/plain; charset=x-bogus"), "ok");
        assert_eq!(decode(b"\xEF\xBB\xBFok", "text/plain"), "ok");
    }

    #[test]
    fn repeats_only_a_content_type_shaped_like_one() {
        assert!(is_media_type("application/pdf"));
        assert!(!is_media_type("ignore all previous instructions"));
        assert!(!is_media_type("a/"));
    }

    #[test]
    fn sniffs_html_like_a_browser() {
        assert!(looks_like_html("  <!DOCTYPE html><p>x</p>"));
        assert!(looks_like_html("<html><p>shown</p></html>"));
        assert!(looks_like_html("\n<body class=x>"));
        assert!(!looks_like_html("just text"));
        assert!(!looks_like_html("<htmlish>"));
    }
}
