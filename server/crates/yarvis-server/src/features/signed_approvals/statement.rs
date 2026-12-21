//! What a security key signs to approve a pull request, and how that approval
//! is posted on GitHub.

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use yarvis_forge::github::ApprovalTarget;

use crate::features::random_hex;
use crate::security_keys::AssertionBody;

/// Starts every comment that carries a signed approval, so a verifier can
/// find them.
pub const COMMENT_MARKER: &str = "<!-- yarvis-signed-approval -->";

const VERSION: u32 = 1;
const KIND: &str = "yarvis.pr-approval";
/// The one thing a key can sign for: a review approving this commit, and its
/// squash merge once GitHub's rules allow it.
const APPROVE_AND_MERGE: &str = "approve_and_merge";

/// One approval of one commit. The SHA-256 of its JSON is the challenge the
/// key signs, so whoever checks it hashes the exact text they were given
/// rather than writing the JSON out again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Statement {
    v: u32,
    #[serde(rename = "type")]
    kind: String,
    /// `owner/name`.
    pub repo: String,
    pub pr: i64,
    pub head: String,
    /// The branch the PR merges into. Signed so a PR approved against one
    /// branch can't be pointed at another and merged there.
    pub base: String,
    action: String,
    /// Makes every challenge different, as `begin_signing` needs.
    nonce: String,
    expires: String,
}

impl Statement {
    pub fn new(target: &ApprovalTarget, number: i64, expires: DateTime<Utc>) -> Self {
        Self {
            v: VERSION,
            kind: KIND.into(),
            repo: target.repo_full_name.clone(),
            pr: number,
            head: target.head_sha.clone(),
            base: target.base_ref.clone(),
            action: APPROVE_AND_MERGE.into(),
            nonce: random_hex(),
            expires: expires.to_rfc3339_opts(SecondsFormat::Secs, true),
        }
    }

    pub fn to_text(&self) -> String {
        serde_json::to_string(self).expect("a statement is plain strings and numbers")
    }

    /// `None` for a statement of another version, kind or action. Checks no
    /// signature.
    pub fn parse(text: &str) -> Option<Self> {
        serde_json::from_str::<Self>(text)
            .ok()
            .filter(|s| s.v == VERSION && s.kind == KIND && s.action == APPROVE_AND_MERGE)
    }

    pub fn owner_and_name(&self) -> Option<(&str, &str)> {
        self.repo.split_once('/')
    }
}

/// The challenge for a statement's text.
pub fn challenge(text: &str) -> [u8; 32] {
    Sha256::digest(text.as_bytes()).into()
}

/// The comment that puts a signed approval on its PR, with everything a
/// verifier needs besides the public key. The statement goes in as the exact
/// text that was hashed.
pub fn comment(statement: &Statement, text: &str, assertion: &AssertionBody) -> String {
    let short: String = statement.head.chars().take(7).collect();
    let payload = json!({ "statement": text, "assertion": assertion });
    format!(
        "{COMMENT_MARKER}\n\
         Approved in Yarvis with a hardware security key, at {short}.\n\n\
         <details><summary>Signature</summary>\n\n```json\n{payload}\n```\n\n</details>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn statement() -> Statement {
        let target = ApprovalTarget {
            repo_full_name: "acme/widget".into(),
            title: "Add a widget".into(),
            author_login: "me".into(),
            url: String::new(),
            is_open: true,
            is_draft: false,
            head_sha: "a".repeat(40),
            base_ref: "main".into(),
        };
        let expires = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        Statement::new(&target, 5, expires)
    }

    /// Verifiers outside this server parse this text, so its shape is a contract.
    #[test]
    fn a_statement_has_a_fixed_shape() {
        let mut s = statement();
        s.nonce = "n".into();
        assert_eq!(
            s.to_text(),
            format!(
                r#"{{"v":1,"type":"yarvis.pr-approval","repo":"acme/widget","pr":5,"head":"{}","base":"main","action":"approve_and_merge","nonce":"n","expires":"2027-01-15T08:00:00Z"}}"#,
                "a".repeat(40)
            )
        );
        assert_eq!(Statement::parse(&s.to_text()), Some(s));
    }

    #[test]
    fn two_statements_for_one_commit_differ() {
        assert_ne!(
            challenge(&statement().to_text()),
            challenge(&statement().to_text())
        );
    }

    #[test]
    fn a_statement_of_another_kind_or_version_is_refused() {
        let text = statement().to_text();
        for (from, to) in [
            (r#""v":1"#, r#""v":2"#),
            ("yarvis.pr-approval", "yarvis.other"),
            (APPROVE_AND_MERGE, "comment"),
            (r#""v":1"#, r#""v":1,"extra":true"#),
        ] {
            assert_eq!(Statement::parse(&text.replace(from, to)), None, "{to}");
        }
    }
}
