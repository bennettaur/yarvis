//! Reading the text GitHub writes when a PR or commit is reverted.
//! Ported from `sidecar/src/revertInvestigation/detect.ts`.

use std::sync::LazyLock;

use regex::Regex;

static REVERT_COMMIT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)This reverts commit ([0-9a-f]{7,40})").expect("valid regex"));

static NAMED_REVERT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bReverts?\s+(?:([\w.-]+)/([\w.-]+))?#(\d+)").expect("valid regex")
});

static LOOSE_REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|[^\w/])#(\d+)\b").expect("valid regex"));

/// The sha a revert commit's message names, or `None` for any other commit.
pub fn reverted_sha_of(message: &str) -> Option<String> {
    REVERT_COMMIT.captures(message).map(|c| c[1].to_string())
}

/// The PR number a revert PR undoes. GitHub's revert button writes
/// `Reverts owner/repo#N` in the body; a hand-written one may say `#N` alone.
/// A reference into another repo is not this repo's PR, so it gives `None`.
pub fn reverted_pr_number(title: &str, body: &str, owner: &str, repo: &str) -> Option<i64> {
    if !title.starts_with("Revert") {
        return None;
    }
    if let Some(named) = NAMED_REVERT.captures(body) {
        if let (Some(o), Some(r)) = (named.get(1), named.get(2))
            && (!o.as_str().eq_ignore_ascii_case(owner) || !r.as_str().eq_ignore_ascii_case(repo))
        {
            return None;
        }
        return named[3].parse().ok();
    }
    // The title first: GitHub puts the PR number there, while a body may name
    // unrelated issues.
    LOOSE_REFERENCE
        .captures(&format!("{title}\n{body}"))
        .and_then(|c| c[1].parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_sha_from_a_revert_commit_message() {
        assert_eq!(
            reverted_sha_of("Revert \"Add x\"\n\nThis reverts commit 0123abcdef0123abcdef.")
                .as_deref(),
            Some("0123abcdef0123abcdef")
        );
    }

    #[test]
    fn is_none_for_an_ordinary_commit() {
        assert_eq!(reverted_sha_of("Fix the widget"), None);
    }

    const TITLE: &str = "Revert \"Add x\"";

    #[test]
    fn reads_githubs_own_revert_body() {
        assert_eq!(
            reverted_pr_number(TITLE, "Reverts acme/widget#12", "acme", "widget"),
            Some(12)
        );
    }

    #[test]
    fn reads_a_bare_reference() {
        assert_eq!(
            reverted_pr_number(TITLE, "Backing out #34 for now", "acme", "widget"),
            Some(34)
        );
    }

    #[test]
    fn prefers_the_number_in_the_title_over_one_the_body_mentions() {
        assert_eq!(
            reverted_pr_number(
                "Revert \"Add x (#12)\"",
                "Also fixes #812",
                "acme",
                "widget"
            ),
            Some(12)
        );
    }

    #[test]
    fn ignores_a_reference_into_another_repo() {
        assert_eq!(
            reverted_pr_number(TITLE, "Reverts other/repo#12", "acme", "widget"),
            None
        );
    }

    #[test]
    fn ignores_a_pr_that_isnt_titled_revert() {
        assert_eq!(
            reverted_pr_number("Add x", "Reverts #12", "acme", "widget"),
            None
        );
    }
}
