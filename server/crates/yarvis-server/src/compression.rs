//! Compresses the feature routes' answers and the web UI's files, for phones and
//! other clients that reach the server over a network.
//!
//! Only types that shrink, and only answers whose whole length is known. That
//! leaves out server-sent events and every other stream, which a compressor
//! would hold back, and audio, fonts and pictures, which are compressed already.
//!
//! No lasting credential the server hands out may be in a compressed answer:
//! someone who watches the encrypted traffic and can get guesses into the same
//! answer could read it from the answer's size (BREACH). A code made fresh for
//! each answer, like an OAuth `state`, is safe. So:
//! - Only [`crate::features::router`] and [`crate::web::fallback`] use this
//!   layer. Sign-in, devices, approvals, the vault and core commands don't.
//! - A feature route that answers with a credential marks it
//!   `Cache-Control: no-store`, which is never compressed.
//!
//! No other site can make a client ask with guesses of its own, since every
//! compressed API route takes its token in a header and none reads a cookie. One
//! risk is accepted: a credential in the user's own content, such as a chat, a
//! diff or an MCP server's address, is in answers that are compressed, but an
//! attacker would have to get many guesses into that same answer.

use axum::body::HttpBody;
use axum::http::{Response, header};
use tower_http::CompressionLevel;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::Predicate;

/// About one network packet: a smaller answer arrives no sooner compressed.
const MIN_BYTES: u64 = 1024;

/// An answer is compressed in one go on a runtime thread. gzip's usual level
/// holds that thread twice as long on a 5 MB answer (60 ms) to save 4%.
const LEVEL: CompressionLevel = CompressionLevel::Precise(4);

pub fn layer() -> CompressionLayer<WholeAnswer> {
    CompressionLayer::new()
        .quality(LEVEL)
        .compress_when(WholeAnswer)
}

#[derive(Clone, Copy)]
pub struct WholeAnswer;

impl Predicate for WholeAnswer {
    fn should_compress<B: HttpBody>(&self, response: &Response<B>) -> bool {
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
        };
        // A file is read in pieces, so only its header knows its length.
        let length = response
            .body()
            .size_hint()
            .exact()
            .or_else(|| header(header::CONTENT_LENGTH).and_then(|length| length.parse().ok()));
        length.is_some_and(|length| length >= MIN_BYTES)
            && header(header::CONTENT_TYPE).is_some_and(shrinks)
            // The answer carries a credential; see BREACH above.
            && !header(header::CACHE_CONTROL).is_some_and(|value| value.contains("no-store"))
    }
}

fn shrinks(content_type: &str) -> bool {
    let kind = content_type.split(';').next().unwrap_or_default().trim();
    matches!(
        kind,
        "application/json"
            | "application/javascript"
            | "application/wasm"
            | "image/svg+xml"
            | "text/css"
            | "text/html"
            | "text/javascript"
            | "text/plain"
    )
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use futures_util::stream;

    use super::*;

    fn compresses(kind: &str, cache: Option<&str>, body: Body) -> bool {
        let mut response = Response::builder().header(header::CONTENT_TYPE, kind);
        if let Some(cache) = cache {
            response = response.header(header::CACHE_CONTROL, cache);
        }
        WholeAnswer.should_compress(&response.body(body).unwrap())
    }

    fn long() -> Body {
        Body::from("a".repeat(MIN_BYTES as usize))
    }

    #[test]
    fn compresses_long_text_and_nothing_already_compressed() {
        for kind in [
            "application/json",
            "text/html",
            "text/javascript; charset=utf-8",
            "image/svg+xml",
        ] {
            assert!(compresses(kind, None, long()), "{kind}");
        }
        for kind in [
            "audio/wav",
            "audio/mpeg",
            "image/png",
            "font/woff2",
            "application/zip",
            "text/event-stream",
        ] {
            assert!(!compresses(kind, None, long()), "{kind}");
        }
        assert!(!compresses("application/json", None, Body::from("{}")));
    }

    #[test]
    fn leaves_streams_of_any_type_alone() {
        let chunks = stream::iter([Ok::<_, std::io::Error>("a".repeat(5000))]);
        assert!(!compresses("text/plain", None, Body::from_stream(chunks)));
    }

    #[test]
    fn leaves_an_answer_with_a_credential_alone() {
        assert!(!compresses("application/json", Some("no-store"), long()));
    }
}
