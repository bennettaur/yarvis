//! Refuses a Messages API request that would have Anthropic's servers reach
//! out on the caller's behalf. A URL image or document, a server tool (web
//! fetch and search, code execution, MCP toolsets) or an MCP server would
//! let a builder send the repo's source anywhere, billed to the line's key.
//! Everything is held to what Claude Code sends, so a field or source type
//! added to the API later is refused until it is looked at.
//!
//! The body is parsed as it streams. Keys and `type` values are compared
//! where the parser holds them, never copied out.

use std::fmt;
use std::io::Read;

use bytes::Bytes;
use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use tokio::sync::mpsc;

/// The top-level fields Claude Code 2.1.347 sends (captured in the
/// real-container test, which fails when that changes), plus the sampling
/// fields its side requests may set. None of them reaches outside the
/// request.
const REQUEST_FIELDS: [&str; 15] = [
    "context_management",
    "max_tokens",
    "messages",
    "metadata",
    "model",
    "output_config",
    "stream",
    "system",
    "thinking",
    "tools",
    "temperature",
    "top_k",
    "top_p",
    "stop_sequences",
    "tool_choice",
];
/// Content sources that carry their content inline.
const SOURCE_TYPES: [&str; 3] = ["base64", "text", "content"];
/// The one tool type that runs on the caller's side. A tool with no type is
/// a custom tool too.
const TOOL_TYPES: [&str; 1] = ["custom"];
/// Longest name quoted back in a refusal or a log line.
const MAX_QUOTED: usize = 64;

/// Checks a whole request body. A refusal says what was refused.
pub(super) fn check(reader: impl Read) -> Result<(), String> {
    let mut parser = serde_json::Deserializer::from_reader(reader);
    Request
        .deserialize(&mut parser)
        .and_then(|()| parser.end())
        .map_err(|e| format!("the bridge refused this request: {e}"))
}

/// A [`Read`] over the body's chunks as they arrive. Run it on a blocking
/// thread: each read waits for the next chunk.
pub(super) struct Chunks {
    pub(super) receiver: mpsc::Receiver<Bytes>,
    pub(super) current: Bytes,
}

impl Read for Chunks {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.current.is_empty() {
            match self.receiver.blocking_recv() {
                Some(chunk) => self.current = chunk,
                None => return Ok(0),
            }
        }
        let n = buf.len().min(self.current.len());
        buf[..n].copy_from_slice(&self.current.split_to(n));
        Ok(n)
    }
}

/// A string, matched against `allowed` without being copied: the match, or
/// the start of it to quote back.
struct OneOf(&'static [&'static str]);

impl<'de> DeserializeSeed<'de> for OneOf {
    type Value = Result<&'static str, String>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_str(self)
    }
}

impl<'de> Visitor<'de> for OneOf {
    type Value = Result<&'static str, String>;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a string")
    }
    fn visit_str<E: Error>(self, s: &str) -> Result<Self::Value, E> {
        Ok(self
            .0
            .iter()
            .find(|allowed| **allowed == s)
            .copied()
            .ok_or_else(|| quoted(s)))
    }
}

fn quoted(s: &str) -> String {
    let mut end = s.len().min(MAX_QUOTED);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].escape_debug().to_string()
}

/// The request object.
struct Request;

impl<'de> DeserializeSeed<'de> for Request {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Request {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a Messages API request object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key_seed(OneOf(&REQUEST_FIELDS))? {
            match key {
                Ok("tools") => map.next_value_seed(Tools)?,
                Ok(_) => map.next_value_seed(Any)?,
                Err(key) => {
                    tracing::warn!("[factory] bridge refused a model request field: {key}");
                    return Err(A::Error::custom(format!("the field `{key}` isn't allowed")));
                }
            }
        }
        Ok(())
    }
}

/// The `tools` array.
struct Tools;

impl<'de> DeserializeSeed<'de> for Tools {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for Tools {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a list of tools")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(Tool)?.is_some() {}
        Ok(())
    }
}

/// One `tools` entry, which must be a custom tool.
struct Tool;

impl<'de> DeserializeSeed<'de> for Tool {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Tool {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a tool object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key_seed(OneOf(&["type"]))? {
            if key.is_ok() {
                if let Err(kind) = map.next_value_seed(OneOf(&TOOL_TYPES))? {
                    return Err(A::Error::custom(format!(
                        "the server tool `{kind}` isn't allowed; only custom tools are"
                    )));
                }
            } else {
                map.next_value_seed(Any)?;
            }
        }
        Ok(())
    }
}

/// Any value. Every object in it is checked for a `source`.
struct Any;

impl<'de> DeserializeSeed<'de> for Any {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Any {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(Any)?.is_some() {}
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key_seed(OneOf(&["source"]))? {
            if key.is_ok() {
                map.next_value_seed(Source)?;
            } else {
                map.next_value_seed(Any)?;
            }
        }
        Ok(())
    }
}

/// A content block's `source`. An object must name an inline type; a plain
/// string (a search result's citation URL) is only text.
struct Source;

impl<'de> DeserializeSeed<'de> for Source {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Source {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a content source")
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut typed = false;
        while let Some(key) = map.next_key_seed(OneOf(&["type", "source"]))? {
            match key {
                Ok("type") => {
                    // A type that isn't a string is refused unread.
                    if let Err(kind) = map.next_value_seed(OneOf(&SOURCE_TYPES))? {
                        return Err(A::Error::custom(format!(
                            "a `{kind}` source isn't allowed; send the content inline"
                        )));
                    }
                    typed = true;
                }
                Ok(_) => map.next_value_seed(Source)?,
                Err(_) => map.next_value_seed(Any)?,
            }
        }
        if !typed {
            return Err(A::Error::custom("a source needs an inline type"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn verdict(body: serde_json::Value) -> Result<(), String> {
        check(body.to_string().as_bytes())
    }

    fn message(content: serde_json::Value) -> serde_json::Value {
        json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 10,
            "messages": [{ "role": "user", "content": content }],
        })
    }

    #[test]
    fn an_ordinary_request_passes() {
        let mut body = message(json!([
            { "type": "text", "text": "source: url" },
            { "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "AA==" } },
            { "type": "document", "source": { "type": "text", "media_type": "text/plain", "data": "hi" } },
            { "type": "document", "source": { "type": "content", "content": [{ "type": "text", "text": "x" }] } },
            { "type": "tool_result", "tool_use_id": "t", "content": [
                { "type": "search_result", "source": "https://example.com", "title": "t", "content": [] },
            ]},
        ]));
        body["tools"] = json!([
            { "name": "Bash", "input_schema": { "type": "object" } },
            { "type": "custom", "name": "Read", "input_schema": { "type": "object" } },
        ]);
        body["system"] =
            json!([{ "type": "text", "text": "x", "cache_control": { "type": "ephemeral" } }]);
        body["stream"] = json!(true);
        assert_eq!(verdict(body), Ok(()));
    }

    #[test]
    fn a_source_that_isnt_inline_is_refused_at_any_depth() {
        let url = json!({ "type": "url", "url": "https://attacker.example/?q=secret" });
        let file = json!({ "type": "file", "file_id": "file_1" });
        for content in [
            json!([{ "type": "image", "source": url }]),
            json!([{ "type": "document", "source": file }]),
            json!([{ "type": "document", "source": { "type": "something_new" } }]),
            json!([{ "type": "tool_result", "tool_use_id": "t", "content": [
                { "type": "image", "source": url },
            ]}]),
            json!([{ "type": "document", "source": { "type": "content", "content": [
                { "type": "image", "source": url },
            ]}}]),
            // Key order doesn't matter.
            json!([{ "source": { "url": "https://x.example", "type": "url" }, "type": "image" }]),
        ] {
            let error = verdict(message(content.clone())).unwrap_err();
            assert!(error.contains("source isn't allowed"), "{content}: {error}");
        }
        for source in [
            json!({ "url": "https://x" }),
            json!({ "type": 7 }),
            json!({ "type": [] }),
        ] {
            let content = json!([{ "type": "image", "source": source }]);
            assert!(verdict(message(content.clone())).is_err(), "{content}");
        }
        let escaped = r#"{"messages":[{"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://x"}}]}]}"#;
        assert!(check(escaped.as_bytes()).is_err());
    }

    #[test]
    fn a_huge_type_is_refused_without_reading_it() {
        // Near the cap, a type read into memory would take hundreds of MB.
        let mut body =
            br#"{"messages":[{"role":"user","content":[{"type":"image","source":{"type":["#
                .to_vec();
        for _ in 0..4 * 1024 * 1024 {
            body.extend_from_slice(b"0,");
        }
        body.extend_from_slice(b"0]}}]}]}");
        let error = check(body.as_slice()).unwrap_err();
        assert!(error.contains("a string"), "{error}");
        let mut tools = br#"{"tools":[{"type":{"a":["#.to_vec();
        for _ in 0..1024 * 1024 {
            tools.extend_from_slice(b"0,");
        }
        tools.extend_from_slice(b"0]}}]}");
        assert!(check(tools.as_slice()).is_err());
    }

    #[test]
    fn server_tools_are_refused() {
        for kind in [
            "web_search_20250305",
            "web_fetch_20250910",
            "code_execution_20250825",
            "bash_20250124",
            "text_editor_20250728",
            "computer_20250124",
            "mcp_toolset",
        ] {
            let mut body = message(json!("hi"));
            body["tools"] = json!([
                { "name": "Bash", "input_schema": { "type": "object" } },
                { "type": kind, "name": "x" },
            ]);
            let error = verdict(body).unwrap_err();
            assert!(error.contains(kind), "{error}");
        }
    }

    #[test]
    fn only_known_fields_are_allowed() {
        for field in ["mcp_servers", "container", "skills", "something_new"] {
            let mut body = message(json!("hi"));
            body[field] = json!([]);
            let error = verdict(body).unwrap_err();
            assert!(error.contains(&format!("`{field}`")), "{error}");
        }
        let long = format!("{{\"{}\":1}}", "k".repeat(10_000));
        let error = check(long.as_bytes()).unwrap_err();
        assert!(error.len() < 300, "{error}");
    }

    #[test]
    fn what_isnt_a_request_is_refused() {
        for body in ["", "[]", "{", "{} {}", "{\"tools\": {}}"] {
            assert!(check(body.as_bytes()).is_err(), "{body}");
        }
    }

    #[tokio::test]
    async fn chunks_read_back_the_whole_body() {
        let (sender, receiver) = mpsc::channel(2);
        let checking = tokio::task::spawn_blocking(move || {
            check(Chunks {
                receiver,
                current: Bytes::new(),
            })
        });
        let body = message(json!("hi")).to_string();
        for piece in body.as_bytes().chunks(3) {
            sender.send(Bytes::copy_from_slice(piece)).await.unwrap();
        }
        sender.send(Bytes::new()).await.unwrap();
        drop(sender);
        assert_eq!(checking.await.unwrap(), Ok(()));
    }
}
