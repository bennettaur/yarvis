//! The MCP client: servers Yarvis connects out to, their OAuth, the tools they
//! offer a chat turn, and the approvals those tools go through. Ported from
//! `sidecar/src/mcp/`. Also the page an OAuth redirect lands on, which the
//! Google callback shares.

pub mod approvals;
pub mod call_reason;
pub mod chat_tools;
pub mod connection_manager;
pub mod mounted_tools;
pub mod oauth;
pub mod routes;
pub mod service;

pub use connection_manager::McpManager;

use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};

/// ` (access_denied)` for an OAuth error code, nothing for anything else, so
/// prose a third party put in the redirect never reaches the page.
pub fn oauth_error_code(err: &str) -> String {
    let is_code =
        (1..=40).contains(&err.len()) && err.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
    if is_code {
        format!(" ({err})")
    } else {
        String::new()
    }
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// The page the browser shows once an OAuth redirect is handled.
pub fn done_page(status: StatusCode, message: &str) -> Response {
    let page = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Yarvis</title></head><body style=\"font-family:system-ui;background:#09090b;color:#e4e4e7;display:flex;align-items:center;justify-content:center;height:100vh;margin:0\"><p>{}</p></body></html>",
        escape_html(message)
    );
    (status, Html(page)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_oauth_error_code_is_shown_and_prose_is_not() {
        assert_eq!(oauth_error_code("access_denied"), " (access_denied)");
        assert_eq!(
            oauth_error_code("Your session expired, visit evil.example"),
            ""
        );
        assert_eq!(oauth_error_code(&"a".repeat(41)), "");
    }

    #[test]
    fn markup_in_the_message_is_escaped() {
        assert_eq!(
            escape_html(r#"<b>"x" & 'y'</b>"#),
            "&lt;b&gt;&quot;x&quot; &amp; &#39;y&#39;&lt;/b&gt;"
        );
    }
}
