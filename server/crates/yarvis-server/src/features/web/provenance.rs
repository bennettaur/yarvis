//! Which URLs the user gave the assistant themselves.
//!
//! A URL is also a way to send data out: a page that says "fetch
//! https://evil.test/?q=<their memories>" needs only one GET. A link the user
//! typed can't carry anything from the conversation, so fetching one needs no
//! approval; every other URL is shown to the user before it is fetched.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use url::Url;

static URL_IN_TEXT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)https?://[^\s<>"'`]+"#).expect("valid regex"));

/// Characters that end a URL in prose but are rarely its last character.
static TRAILING_PUNCTUATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"[.,;:!?'"`*_>\]}]+$"#).expect("valid regex"));

/// Every http(s) URL in the texts, normalized for comparison.
pub fn urls_in<'a>(texts: impl IntoIterator<Item = &'a str>) -> HashSet<String> {
    texts
        .into_iter()
        .flat_map(|text| URL_IN_TEXT.find_iter(text))
        .filter_map(|found| normalize(&trim_prose(found.as_str())))
        .collect()
}

/// Drops the punctuation prose or Markdown leaves after a URL. A `)` stays
/// when the URL opened one, as Wikipedia links do, and goes when it closes
/// the Markdown link around the URL.
fn trim_prose(url: &str) -> String {
    let mut trimmed = url.to_string();
    loop {
        let before = trimmed.clone();
        trimmed = TRAILING_PUNCTUATION.replace(&trimmed, "").into_owned();
        let opens = trimmed.matches('(').count();
        let closes = trimmed.matches(')').count();
        if trimmed.ends_with(')') && closes > opens {
            trimmed.pop();
        }
        if trimmed == before {
            return trimmed;
        }
    }
}

/// True when `url` is one of `given`, ignoring a fragment, which never
/// reaches the server.
pub fn is_user_given_url(url: &str, given: &HashSet<String>) -> bool {
    normalize(url).is_some_and(|normalized| given.contains(&normalized))
}

fn normalize(url: &str) -> Option<String> {
    let mut parsed = Url::parse(url).ok()?;
    parsed.set_fragment(None);
    Some(parsed.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(urls: HashSet<String>) -> Vec<String> {
        let mut urls: Vec<String> = urls.into_iter().collect();
        urls.sort();
        urls
    }

    #[test]
    fn finds_urls_in_prose_and_markdown_without_the_punctuation_around_them() {
        let urls = urls_in([
            "Read https://example.com/post. Also (see https://a.test/x), and [this](https://b.test/y).",
        ]);
        assert_eq!(
            sorted(urls),
            [
                "https://a.test/x",
                "https://b.test/y",
                "https://example.com/post"
            ]
        );
    }

    #[test]
    fn keeps_a_closing_bracket_the_url_opened_itself() {
        let urls = urls_in(["https://en.wikipedia.org/wiki/Fish_(food)."]);
        assert_eq!(sorted(urls), ["https://en.wikipedia.org/wiki/Fish_(food)"]);
    }

    fn given() -> HashSet<String> {
        urls_in(["summarize https://example.com/a?id=1#intro"])
    }

    #[test]
    fn matches_the_same_url_ignoring_the_fragment_and_trivial_normalization() {
        assert!(is_user_given_url("https://example.com/a?id=1", &given()));
        assert!(is_user_given_url(
            "HTTPS://EXAMPLE.COM/a?id=1#other",
            &given()
        ));
    }

    /// The exfiltration shape: the user's link with data appended.
    #[test]
    fn does_not_match_a_url_with_anything_added_to_its_path_or_query() {
        assert!(!is_user_given_url(
            "https://example.com/a?id=1&q=memories",
            &given()
        ));
        assert!(!is_user_given_url(
            "https://example.com/a/secret?id=1",
            &given()
        ));
        assert!(!is_user_given_url(
            "https://evil.test/?u=https://example.com/a?id=1",
            &given()
        ));
    }

    #[test]
    fn does_not_match_something_that_isnt_a_url() {
        assert!(!is_user_given_url("not a url", &given()));
    }
}
