//! Credential screening for the clipboard book.
//!
//! The clipboard book is a convenience store for things the user copies often:
//! an identity id, a CLI incantation, a link. It is explicitly *not* a secret
//! store (secrets belong in the Keychain). Two paths lean on this module:
//! saving an entry refuses text that looks like a credential, and clipboard
//! history is screened before it is shown so a password that passed through the
//! clipboard isn't put back on screen in a searchable list.
//!
//! It is a heuristic, so it is tuned to be loud about the shapes that are
//! unmistakably credentials (provider token prefixes, PEM blocks, JWTs, URLs
//! with an embedded password) and about high-entropy tokens that no human
//! typed. Identifiers the feature exists to hold (UUIDs, hex digests, plain
//! URLs) are deliberately left alone: a false positive blocks a legitimate
//! entry, which is the failure mode that makes the feature useless.
//!
//! The sidecar's patterns were JavaScript regexes. Three things differ in the
//! port, and none loosens a rule:
//! - The `regex` crate has no lookahead, so the two "a variable reference is
//!   a template, not the secret" lookaheads are written as the equivalent
//!   alternation over the value's first characters.
//! - `\s` is spelled out as JavaScript's set (it differs from Unicode
//!   `White_Space` at U+0085 and U+FEFF), and `\b` and case folding are ASCII
//!   only, as they are in a JavaScript regex without the `u` flag.
//! - JavaScript counts a character outside the BMP as two, so [`utf16_lengths`]
//!   rewrites each as two characters before the patterns see it.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::RegexSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecretFinding {
    /// Stable identifier for the pattern that matched, e.g. "github-token".
    pub kind: &'static str,
    /// One line, safe to show the user verbatim: never echoes the match.
    pub reason: &'static str,
}

/// JavaScript's `\s`, as the inside of a character class.
const WS: &str = r"\t\n\x0B\x0C\r \x{A0}\x{1680}\x{2000}-\x{200A}\x{2028}\x{2029}\x{202F}\x{205F}\x{3000}\x{FEFF}";

/// The same set as a predicate, for trimming and splitting.
pub fn is_js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// Ordered most-specific first, so the reported `kind` names the actual
/// provider rather than the generic assignment/entropy fallbacks below it.
/// Written with `\b` and `WS`, which [`RULE_SET`] rewrites when it is built:
/// `\b` to an ASCII word boundary (`(?-u:\b)`) and `WS` to JavaScript's
/// whitespace class.
const RULES: &[(&str, &str, &str)] = &[
    (
        "private-key",
        "contains a PEM private key block",
        r"-----BEGIN(?: [A-Z]+)* PRIVATE KEY-----",
    ),
    (
        "aws-access-key-id",
        "looks like an AWS access key id",
        r"\b(?:AKIA|ASIA|AGPA|AIDA|AROA|AIPA|ANPA|ANVA|ABIA|ACCA)[0-9A-Z]{16}\b",
    ),
    (
        "github-token",
        "looks like a GitHub token",
        r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,})\b",
    ),
    (
        "slack-token",
        "looks like a Slack token",
        r"\bxox[abeprs]-[A-Za-z0-9-]{10,}\b",
    ),
    (
        "google-api-key",
        "looks like a Google API key",
        r"\bAIza[0-9A-Za-z_-]{35}\b",
    ),
    (
        "stripe-key",
        "looks like a Stripe key",
        r"\b[sprk]k_(?:live|test)_[A-Za-z0-9]{16,}\b",
    ),
    (
        "npm-token",
        "looks like an npm token",
        r"\bnpm_[A-Za-z0-9]{30,}\b",
    ),
    // Covers OpenAI (sk-, sk-proj-), Anthropic (sk-ant-), and OpenRouter (sk-or-).
    (
        "api-key",
        "looks like a provider API key",
        r"\bsk-(?:proj-|ant-|or-)?[A-Za-z0-9_-]{16,}\b",
    ),
    (
        "jwt",
        "looks like a JWT — those carry a signed session",
        r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
    ),
    (
        "credential-url",
        "is a URL with an embedded password",
        r"\b(?i-u:[a-z][a-z0-9+.-]*)://[^WS:@/]+:[^WS@/]{3,}@",
    ),
    // A variable reference (`$TOKEN`, `${TOKEN}`, `<token>`) is a template, not
    // the secret itself, so those stay saveable: a curl recipe is exactly the
    // kind of thing this feature is for. The scheme word is optional and
    // skipped over: `Authorization: Bearer <hex>` otherwise reads as a
    // six-character value and slips through, which is the exact shape the
    // Settings screen offers for copying (the MCP endpoint's token, and a
    // `claude mcp add` command carrying it).
    //
    // The value is 8+ characters and must not start `$`, nor `<`/`{` followed
    // by `$` (the sidecar's `(?![$<{"']?\$)`; a quote can't start the value).
    (
        "auth-header",
        "contains an authorization header value",
        r#"\b(?i-u:authorization|x-api-key|proxy-authorization)[WS]*[:=][WS]*(?:(?i-u:bearer|basic|token)[WS]+)?(?:[^WS"'$<{][^WS"']{7,}|[<{][^WS"'$][^WS"']{6,})"#,
    ),
    // The value is 6+ characters, optionally quoted, and must not start with
    // `$`, `<` or `{`, nor with a quote followed by `$` (the sidecar's
    // `(?![$<{]|["']?\$)`).
    (
        "credential-assignment",
        "assigns a password or key inline",
        r#"\b(?i-u:pass(?:word|wd)?|pwd|secret|api[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret|private[_-]?key|credentials?)[WS]*[:=][WS]*(?:[^WS"'$<{][^WS"']{5,}|["'][^WS"'$][^WS"']{5,})"#,
    ),
];

/// All the rules in one automaton: one pass over the text however many rules
/// there are, and the lowest matching index is the most specific rule.
static RULE_SET: LazyLock<RegexSet> = LazyLock::new(|| {
    RegexSet::new(RULES.iter().map(|(_, _, pattern)| {
        pattern
            .replace("[^WS", &format!("[^{WS}"))
            .replace("[WS]", &format!("[{WS}]"))
            .replace(r"\b", r"(?-u:\b)")
    }))
    .expect("screening patterns compile")
});

/// Shannon entropy in bits per character of an ASCII token.
fn entropy_bits_per_char(token: &[u8]) -> f64 {
    let mut counts = [0u32; 128];
    for &b in token {
        counts[usize::from(b)] += 1;
    }
    let len = token.len() as f64;
    counts
        .iter()
        .filter(|&&n| n > 0)
        .map(|&n| {
            let p = f64::from(n) / len;
            -p * p.log2()
        })
        .sum()
}

/// Minimum length for the entropy fallback to consider a token at all.
const ENTROPY_MIN_LENGTH: usize = 32;
const ENTROPY_MIN_BITS: f64 = 4.0;

/// True for a token that has the shape of a machine-generated secret: long,
/// mixed-case with digits, and high entropy. Requiring all three character
/// classes is what keeps UUIDs and hex digests (the ids this feature exists to
/// store) out of the net, since neither has uppercase and digits alongside
/// lowercase.
fn looks_high_entropy(token: &str) -> bool {
    // Byte length is the sidecar's string length here, since the loop below
    // refuses every non-ASCII character.
    if token.len() < ENTROPY_MIN_LENGTH {
        return false;
    }
    let (mut lower, mut upper, mut digit) = (false, false, false);
    for b in token.bytes() {
        match b {
            b'a'..=b'z' => lower = true,
            b'A'..=b'Z' => upper = true,
            b'0'..=b'9' => digit = true,
            b'_' | b'-' | b'+' | b'/' | b'=' | b'.' => {}
            // Anything outside the base64url/base62 alphabet reads as prose or
            // a path, not a token. That rules out `://` and non-ASCII too.
            _ => return false,
        }
    }
    lower && upper && digit && entropy_bits_per_char(token.as_bytes()) >= ENTROPY_MIN_BITS
}

/// What the entropy fallback splits text on: whitespace and the punctuation
/// that wraps a token in a command or a config line.
fn is_token_separator(c: char) -> bool {
    is_js_space(c)
        || matches!(
            c,
            '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '<' | '>' | '[' | ']' | '{' | '}'
        )
}

/// JavaScript counts a character outside the BMP as two, so `{6,}` in the
/// sidecar's patterns wants three emoji where the `regex` crate would want
/// six. Writing each as two replacement characters (which every class here
/// treats like the original) keeps the counts the sidecar's.
fn utf16_lengths(text: &str) -> Cow<'_, str> {
    // Every character outside the BMP starts with a byte of 0xF0 or more.
    if !text.bytes().any(|b| b >= 0xF0) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .flat_map(|c| {
                let units = c.len_utf16();
                std::iter::repeat_n(if units == 2 { '\u{FFFD}' } else { c }, units)
            })
            .collect(),
    )
}

/// Screens text for credentials. Returns the first finding, or `None` when the
/// text is safe to store and display.
pub fn detect_secret(text: &str) -> Option<SecretFinding> {
    let text = utf16_lengths(text);
    let text = text.as_ref();
    // The common case is clean text, which `is_match` settles without
    // tracking which rules matched.
    if RULE_SET.is_match(text)
        && let Some(index) = RULE_SET.matches(text).iter().next()
    {
        let (kind, reason, _) = RULES[index];
        return Some(SecretFinding { kind, reason });
    }
    text.split(is_token_separator)
        .any(looks_high_entropy)
        .then_some(SecretFinding {
            kind: "high-entropy-token",
            reason: "contains a long random-looking token",
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Assembled rather than written inline: a literal in the real
    /// digits-and-alnum shape trips GitHub's own push-protection scanner,
    /// which blocks the commit even though the value is invented.
    fn slack_shaped() -> String {
        ["xoxb", "EXAMPLE", "PLACEHOLDER", "TOKEN"].join("-")
    }

    fn kind(text: &str) -> Option<&'static str> {
        detect_secret(text).map(|f| f.kind)
    }

    #[test]
    fn flags_provider_tokens_by_their_prefix() {
        let slack = slack_shaped();
        let cases = [
            ("ghp_abcdefghijklmnopqrstuvwxyz0123456789", "github-token"),
            (
                "github_pat_11ABCDEFG0abcdefghijklmnopqrstuvwxyz",
                "github-token",
            ),
            ("AKIAIOSFODNN7EXAMPLE", "aws-access-key-id"),
            (slack.as_str(), "slack-token"),
            ("AIzaSyA0bcdefghijklmnopqrstuvwxyz012345", "google-api-key"),
            ("sk_live_abcdefghijklmnopqrst", "stripe-key"),
            ("npm_abcdefghijklmnopqrstuvwxyz0123456789", "npm-token"),
            ("sk-ant-api03-abcdefghijklmnopqrstuvwxyz", "api-key"),
        ];
        for (text, expected) in cases {
            assert_eq!(kind(text), Some(expected), "{text}");
        }
    }

    #[test]
    fn flags_a_pem_private_key_block() {
        let text = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXk\n-----END";
        assert_eq!(kind(text), Some("private-key"));
    }

    #[test]
    fn flags_a_jwt() {
        let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dBjftJeZ4CVPmB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(kind(jwt), Some("jwt"));
    }

    #[test]
    fn flags_a_url_with_an_embedded_password() {
        assert_eq!(
            kind("postgres://yarvis:hunter2@localhost:5432/db"),
            Some("credential-url")
        );
    }

    #[test]
    fn flags_an_inline_credential_assignment() {
        assert_eq!(kind("PASSWORD=correcthorse"), Some("credential-assignment"));
        assert_eq!(
            kind(r#"curl -H "x-api-key: 8f3ba91c22de""#),
            Some("auth-header")
        );
        // A hex token behind a scheme word: no character class triggers the
        // entropy fallback, so the header rule is the only thing that can
        // catch it.
        assert_eq!(
            kind(r#"--header "Authorization: Bearer 4f2b8c1de9a03b77c5f61a2d8e4b0937""#),
            Some("auth-header")
        );
    }

    #[test]
    fn flags_a_long_random_looking_token_with_no_recognizable_prefix() {
        assert_eq!(
            kind("Zm9vYmFy8QxK2mNpQ7rT4vWyA1sD3fG6hJ0kL9zX"),
            Some("high-entropy-token")
        );
    }

    #[test]
    fn leaves_a_header_written_as_a_variable_reference_saveable() {
        assert_eq!(
            detect_secret(r#"--header "Authorization: Bearer ${YARVIS_MCP_TOKEN}""#),
            None
        );
    }

    #[test]
    fn allows_the_identifiers_the_clipboard_book_exists_to_hold() {
        for text in [
            "3f8a1c22-9b4e-4d2f-8a6c-1e5b7d9f0a31",
            "a94a8fe5ccb19ba61c4c0873d391e987982fbbd3",
            "https://github.com/bennettaur/yarvis/issues/176",
            "kubectl -n production get pods --selector app=yarvis",
            "jane.doe@example.com",
            "Jane Doe",
        ] {
            assert_eq!(detect_secret(text), None, "{text}");
        }
    }

    #[test]
    fn allows_a_command_whose_credential_is_a_variable_reference() {
        assert_eq!(
            detect_secret(
                r#"curl -H "Authorization: Bearer $GITHUB_TOKEN" https://api.github.com"#
            ),
            None
        );
        assert_eq!(detect_secret("export PGPASSWORD=$DB_PASSWORD"), None);
    }

    #[test]
    fn finds_a_credential_embedded_in_a_longer_snippet() {
        let text = "# deploy notes\ngh auth login --with-token ghp_0123456789abcdefghijKLMNOP";
        assert_eq!(kind(text), Some("github-token"));
    }

    // Not in the sidecar's tests: the lookaheads the regex crate can't express
    // and the character-class edges the port spelled out by hand.

    #[test]
    fn variable_references_stay_saveable_in_every_shape_the_lookahead_allowed() {
        for text in [
            "password=$DB_PASSWORD",
            "password=${DB_PASSWORD}",
            "password=<your-password>",
            "password={your-password}",
            r#"password="$DB_PASSWORD""#,
            "password='$DB_PASSWORD'",
            "x-api-key: $KEY_VALUE_HERE",
            "authorization: <$token-value>",
            r#"Authorization: {$token-value}"#,
        ] {
            assert_eq!(detect_secret(text), None, "{text}");
        }
    }

    #[test]
    fn a_value_that_only_looks_like_a_reference_is_still_flagged() {
        // Past the quote, `<` is a literal value; in a header, `<` or `{`
        // only marks a reference when `$` follows it.
        for (text, expected) in [
            (r#"password="<hunter2hunter2>""#, "credential-assignment"),
            ("password=hunter$2hunter", "credential-assignment"),
            ("x-api-key: <hunter2hunter2>", "auth-header"),
            ("x-api-key: abc$defghij", "auth-header"),
        ] {
            assert_eq!(kind(text), Some(expected), "{text}");
        }
    }

    #[test]
    fn short_values_and_keywords_inside_other_words_are_left_alone() {
        for text in [
            "password=short",
            "x-api-key: short",
            "mypassword=correcthorse",
            "passwords: correcthorse",
        ] {
            let found = kind(text);
            // `mypassword` has no word boundary before `password`.
            assert_eq!(found, None, "{text}");
        }
    }

    #[test]
    fn keywords_match_case_insensitively() {
        assert_eq!(
            kind("Api_Key = abcdef123456"),
            Some("credential-assignment")
        );
        assert_eq!(
            kind("AUTHORIZATION: Basic dXNlcjpwYXNz"),
            Some("auth-header")
        );
        assert_eq!(
            kind("HTTPS://user:secretpw@example.com"),
            Some("credential-url")
        );
    }

    #[test]
    fn the_most_specific_rule_names_the_finding() {
        // Both a GitHub token and an assignment: the token rule comes first.
        assert_eq!(
            kind("password=ghp_abcdefghijklmnopqrstuvwxyz0123456789"),
            Some("github-token")
        );
    }

    #[test]
    fn entropy_fallback_needs_every_character_class_and_enough_length() {
        // No digit.
        assert_eq!(kind("ZmFvYmFyQXhLbWNQcVJtVndZQXNEZkdoSmtMelhh"), None);
        // Hex digest: no uppercase.
        assert_eq!(kind("a94a8fe5ccb19ba61c4c0873d391e987982fbbd3"), None);
        // Under 32 characters.
        assert_eq!(kind("Zm9vYmFy8QxK2mNpQ7rT4vWyA1sD"), None);
        // Split on the punctuation that wraps a token.
        assert_eq!(
            kind("token=(Zm9vYmFy8QxK2mNpQ7rT4vWyA1sD3fG6hJ0kL9zX)"),
            Some("high-entropy-token")
        );
    }

    #[test]
    fn javascript_whitespace_separates_tokens() {
        // U+FEFF is whitespace to JavaScript's `\s` and not to Rust's.
        let token = "Zm9vYmFy8QxK2mNpQ7rT4vWyA1sD3fG6hJ0kL9zX";
        assert_eq!(
            kind(&format!("\u{FEFF}{token}\u{FEFF}")),
            Some("high-entropy-token")
        );
        // Skipped as whitespace, which leaves a value too short to flag.
        assert_eq!(kind("password=\u{FEFF}short"), None);
    }

    #[test]
    fn a_character_outside_the_bmp_counts_as_two_like_it_does_in_javascript() {
        // Three emoji are six UTF-16 units: long enough for `{6,}`.
        assert_eq!(kind("password=😀😀😀"), Some("credential-assignment"));
        assert_eq!(kind("password=😀😀"), None);
        assert_eq!(kind("authorization: 😀😀😀😀"), Some("auth-header"));
        assert_eq!(kind("authorization: 😀😀😀"), None);
    }
}
