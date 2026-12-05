//! The comment the merge reviewer posts on a PR whose verification report
//! asked for an agent's review, and the report it reads. The repo's CI gate
//! (`scripts/verify/gate.ts`) reads this format back, and
//! `scripts/verify/agentReview.test.ts` checks the two agree: change both
//! together.
//!
//! Ported from `sidecar/src/verify/agentReview.ts`.

use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::sshsig::{SshSigError, ssh_sign};

pub const AGENT_REVIEW_MARKER: &str = "<!-- yarvis-agent-review -->";
pub const REPORT_MARKER: &str = "<!-- yarvis-verify -->";

/// The SSH signature namespace, which the repo limits this key to.
pub const AGENT_REVIEW_NAMESPACE: &str = "yarvis-agent-review";

static REPORT_DATA: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"<!-- yarvis-verify-data ([A-Za-z0-9+/=]+) -->\s*<!-- yarvis-verify-sig [A-Za-z0-9+/=]+ -->\s*$",
    )
    .expect("valid regex")
});

static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("valid regex"));

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Auto,
    Visual,
    Agent,
    Human,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Visual => "visual",
            Self::Agent => "agent",
            Self::Human => "human",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskTier {
    Low,
    Standard,
    High,
}

/// The parts of a verification report's signed data the reviewer checks.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportData {
    pub version: u8,
    pub repo: String,
    pub pr: i64,
    pub head_sha: String,
    pub verdict: Verdict,
    /// The report's signed risk tier, which the reviewer weighs its approval against.
    pub risk_tier: RiskTier,
    /// The PR changes what the app shows, which a person checks rather than the reviewer.
    #[serde(default)]
    pub needs_visual: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedReport {
    pub data: ReportData,
    /// The data block's base64 text, which the review names by its SHA-256.
    pub payload: String,
    /// The report as people read it, without its data and signature blocks.
    pub text: String,
}

/// Reads a posted verification report. It doesn't check the signature: the
/// gate does, and a review of an unsigned report is refused there.
pub fn parse_report(body: &str) -> Option<ParsedReport> {
    let captures = REPORT_DATA.captures(body)?;
    let whole = captures.get(0)?;
    let payload = captures.get(1)?.as_str();
    let json = STANDARD.decode(payload).ok()?;
    let data: ReportData = serde_json::from_slice(&json).ok()?;
    if data.version != 2 || data.pr <= 0 {
        return None;
    }
    Some(ParsedReport {
        data,
        payload: payload.to_string(),
        text: body[..whole.start()].trim().to_string(),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Approve,
    Reject,
}

pub struct AgentReviewInput<'a> {
    pub repo: &'a str,
    pub pr: i64,
    pub head_sha: &'a str,
    /// The report's data block, exactly as posted.
    pub report_payload: &'a str,
    pub decision: Decision,
    /// One or two sentences, shown on the PR and kept in the signed data.
    pub reason: &'a str,
    /// When it is signed; the gate refuses one signed hours earlier.
    pub now: DateTime<Utc>,
}

/// The signed data, in the key order the sidecar wrote.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReviewData<'a> {
    version: u8,
    repo: &'a str,
    pr: i64,
    head_sha: &'a str,
    issued_at: String,
    report_digest: String,
    decision: Decision,
    reason: String,
}

/// The comment's markdown, ending in its signed data block.
pub fn render_agent_review(
    input: &AgentReviewInput<'_>,
    private_key: &str,
) -> Result<String, SshSigError> {
    let data = ReviewData {
        version: 1,
        repo: input.repo,
        pr: input.pr,
        head_sha: input.head_sha,
        issued_at: input.now.to_rfc3339_opts(SecondsFormat::Millis, true),
        report_digest: hex(&Sha256::digest(input.report_payload.as_bytes())),
        decision: input.decision,
        reason: input.reason.chars().take(300).collect(),
    };
    let json = serde_json::to_string(&data).expect("review data serializes");
    let payload = STANDARD.encode(json);
    let signature = STANDARD.encode(ssh_sign(&payload, AGENT_REVIEW_NAMESPACE, private_key)?);
    let title = match input.decision {
        Decision::Approve => "🤖 Merge reviewer: approve",
        Decision::Reject => "🤖 Merge reviewer: needs a human",
    };
    // Model-written, so shown as code: no link, image or @-mention in it renders.
    // All whitespace becomes one space, since any line ending (a bare \r too)
    // would end the code span, and angle brackets are swapped out besides.
    let reason = format!(
        "`{}`",
        WHITESPACE
            .replace_all(&data.reason, " ")
            .replace('`', "'")
            .replace('<', "‹")
            .replace('>', "›")
    );
    let short_sha: String = input.head_sha.chars().take(7).collect();
    Ok([
        AGENT_REVIEW_MARKER.to_string(),
        format!("## {title}"),
        String::new(),
        reason,
        String::new(),
        format!("<sub>For `{short_sha}` and the verification report posted for it.</sub>"),
        format!("<!-- yarvis-agent-review-data {payload} -->"),
        format!("<!-- yarvis-agent-review-sig {signature} -->"),
    ]
    .join("\n"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::super::sshsig::tests::new_der_key;
    use super::*;

    fn report(data: serde_json::Value) -> String {
        let payload = STANDARD.encode(data.to_string());
        format!(
            "{REPORT_MARKER}\n## Needs an agent\n<!-- yarvis-verify-data {payload} -->\n<!-- yarvis-verify-sig c2ln -->"
        )
    }

    #[test]
    fn reads_a_report_and_drops_its_data_blocks_from_the_text() {
        let parsed = parse_report(&report(serde_json::json!({
            "version": 2, "repo": "o/r", "pr": 7, "headSha": "abc",
            "verdict": "agent", "riskTier": "standard", "extra": [1]
        })))
        .unwrap();
        assert_eq!(parsed.data.verdict, Verdict::Agent);
        assert_eq!(parsed.data.needs_visual, None);
        assert_eq!(parsed.text, format!("{REPORT_MARKER}\n## Needs an agent"));
    }

    #[test]
    fn refuses_another_version_a_bad_pr_or_no_data_block() {
        let base = serde_json::json!({
            "version": 2, "repo": "o/r", "pr": 7, "headSha": "abc",
            "verdict": "agent", "riskTier": "standard"
        });
        let mut v1 = base.clone();
        v1["version"] = 1.into();
        assert!(parse_report(&report(v1)).is_none());
        let mut zero = base.clone();
        zero["pr"] = 0.into();
        assert!(parse_report(&report(zero)).is_none());
        assert!(parse_report("no report here").is_none());
    }

    #[test]
    fn renders_the_reason_as_one_line_of_code_with_its_angle_brackets_swapped() {
        let body = render_agent_review(
            &AgentReviewInput {
                repo: "o/r",
                pr: 7,
                head_sha: &"b".repeat(40),
                report_payload: "abc",
                decision: Decision::Reject,
                reason: "Looks\r\nodd <img> `x`",
                now: Utc::now(),
            },
            &new_der_key(),
        )
        .unwrap();
        assert!(body.starts_with(AGENT_REVIEW_MARKER));
        assert!(body.contains("## 🤖 Merge reviewer: needs a human"));
        assert!(body.contains("`Looks odd ‹img› 'x'`"));
        assert!(body.contains("<sub>For `bbbbbbb` and"));
        let data_line = body
            .lines()
            .find(|l| l.starts_with("<!-- yarvis-agent-review-data "))
            .unwrap();
        let payload = data_line
            .trim_start_matches("<!-- yarvis-agent-review-data ")
            .trim_end_matches(" -->");
        let data: serde_json::Value =
            serde_json::from_slice(&STANDARD.decode(payload).unwrap()).unwrap();
        assert_eq!(data["decision"], "reject");
        assert_eq!(data["reportDigest"], hex(&Sha256::digest(b"abc")));
        assert!(data["issuedAt"].as_str().unwrap().ends_with('Z'));
    }
}
