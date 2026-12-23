//! Merging a PR past its base branch's rules, for a user GitHub says may.
//!
//! The module is private to the GitHub feature, so an agent tool, a
//! heads-down pass or a job can't be wired to it by accident.

use serde::Serialize;
use yarvis_forge::github::{ClientError, GithubClient, MergeBypass, RequiredCheckState};
use yarvis_forge::types::pr::{MergeMethod, ReviewDecision};

use super::merge_queue::plural;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BypassOffer {
    /// The commit the rules were judged at.
    head_sha: String,
    base_ref: String,
    merge_methods: Vec<MergeMethod>,
    /// What the merge skips, worded for the confirmation. Never empty.
    rules: Vec<String>,
}

impl BypassOffer {
    /// `None` when branch rules don't block the PR, GitHub doesn't say the
    /// viewer may skip them, or something a bypass can't fix is in the way.
    pub(super) async fn read(
        gh: &GithubClient,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<Option<Self>, ClientError> {
        let bypass = gh.merge_bypass(owner, repo, number).await?;
        Ok(bypass.allowed.then(|| Self {
            rules: skipped_rules(&bypass),
            head_sha: bypass.head_sha,
            base_ref: bypass.base_ref,
            merge_methods: bypass.merge_methods,
        }))
    }

    /// Refuses a merge at another commit, or one that would skip something
    /// the user wasn't shown. A rule met since they looked doesn't matter.
    pub(super) fn check_confirmed(
        &self,
        head_sha: &str,
        confirmed: &[String],
    ) -> Result<(), String> {
        if self.head_sha != head_sha {
            return Err(
                "This pull request was pushed to since you opened it. Reload it and look again."
                    .into(),
            );
        }
        let unseen: Vec<&str> = self
            .rules
            .iter()
            .filter(|r| !confirmed.contains(r))
            .map(String::as_str)
            .collect();
        if unseen.is_empty() {
            return Ok(());
        }
        Err(format!(
            "What this merge skips has changed. It would now also skip: {}. Look again before merging.",
            unseen.join("; ")
        ))
    }
}

fn unjudged_rule(kind: &str, base: &str) -> String {
    let what = match kind {
        "UP_TO_DATE_BRANCH" => format!("the branch being up to date with {base}"),
        "LAST_PUSH_APPROVAL" => "approval of the latest push by someone else".into(),
        "REQUIRED_LINEAR_HISTORY" => "a linear history".into(),
        "REQUIRED_DEPLOYMENTS" => "required deployments".into(),
        "LOCK_BRANCH" => format!("{base} being locked"),
        "UPDATE" => format!("limits on who can update {base}"),
        "WORKFLOWS" => "required workflows".into(),
        other => other.to_lowercase().replace('_', " "),
    };
    format!("May not be met, GitHub doesn't say: {what}")
}

/// What merging past the rules skips: first what is known not to be met, then
/// what GitHub or the token leaves unsaid.
fn skipped_rules(b: &MergeBypass) -> Vec<String> {
    let base = if b.base_ref.is_empty() {
        "the base branch"
    } else {
        &b.base_ref
    };
    let mut out = Vec::new();
    match b.review_decision {
        Some(ReviewDecision::ChangesRequested) => {
            out.push("Changes requested by a reviewer".into())
        }
        Some(ReviewDecision::ReviewRequired) if b.requires_code_owner_review => {
            out.push("Missing required review, code owners included".into());
        }
        Some(ReviewDecision::ReviewRequired) => out.push("Missing required review".into()),
        Some(ReviewDecision::Approved) | None => {}
    }
    for (state, label) in [
        (RequiredCheckState::Failing, "Required check failing"),
        (RequiredCheckState::Pending, "Required check still running"),
        (
            RequiredCheckState::Missing,
            "Required check hasn't reported",
        ),
    ] {
        out.extend(
            b.required_checks
                .iter()
                .filter(|c| c.state == state)
                .map(|c| format!("{label}: {}", c.name)),
        );
    }
    if b.requires_resolved_threads && b.unresolved_threads > 0 {
        out.push(plural(
            b.unresolved_threads,
            "unresolved review thread",
            "unresolved review threads",
        ));
    }
    if b.requires_signatures && b.unsigned_commits > 0 {
        out.push(format!(
            "{} on a branch that requires signed commits",
            plural(b.unsigned_commits, "unsigned commit", "unsigned commits")
        ));
    }
    if b.behind {
        out.push(format!("Branch is behind {base}"));
    }
    if out.is_empty() {
        out.push("A branch rule GitHub doesn't name".into());
    }
    if b.checks_incomplete {
        out.push("Required checks Yarvis couldn't read".into());
    }
    if b.requires_resolved_threads && b.threads_truncated {
        out.push("Review threads past the first 100, which Yarvis didn't read".into());
    }
    if b.rules_incomplete {
        out.push(format!("Rules on {base} that Yarvis couldn't read"));
    }
    out.extend(b.unjudged_rules.iter().map(|k| unjudged_rule(k, base)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use yarvis_forge::github::RequiredCheck;

    fn bypass() -> MergeBypass {
        MergeBypass {
            allowed: true,
            head_sha: "a".repeat(40),
            base_ref: "main".into(),
            merge_methods: vec![MergeMethod::Squash],
            behind: false,
            review_decision: None,
            requires_code_owner_review: false,
            required_checks: vec![],
            checks_incomplete: false,
            requires_resolved_threads: false,
            unresolved_threads: 0,
            threads_truncated: false,
            requires_signatures: false,
            unsigned_commits: 0,
            unjudged_rules: vec![],
            rules_incomplete: false,
        }
    }

    fn check(name: &str, state: RequiredCheckState) -> RequiredCheck {
        RequiredCheck {
            name: name.into(),
            state,
        }
    }

    #[test]
    fn names_each_unmet_rule_and_leaves_out_the_met_ones() {
        let rules = skipped_rules(&MergeBypass {
            behind: true,
            review_decision: Some(ReviewDecision::ReviewRequired),
            required_checks: vec![
                check("audit", RequiredCheckState::Missing),
                check("build", RequiredCheckState::Passing),
                check("lint", RequiredCheckState::Pending),
                check("test", RequiredCheckState::Failing),
            ],
            requires_resolved_threads: true,
            unresolved_threads: 2,
            requires_signatures: true,
            unsigned_commits: 1,
            ..bypass()
        });
        assert_eq!(
            rules,
            [
                "Missing required review",
                "Required check failing: test",
                "Required check still running: lint",
                "Required check hasn't reported: audit",
                "2 unresolved review threads",
                "1 unsigned commit on a branch that requires signed commits",
                "Branch is behind main",
            ]
        );
    }

    #[test]
    fn leaves_out_threads_and_signatures_the_branch_doesnt_require() {
        let rules = skipped_rules(&MergeBypass {
            review_decision: Some(ReviewDecision::ChangesRequested),
            unresolved_threads: 2,
            unsigned_commits: 3,
            ..bypass()
        });
        assert_eq!(rules, ["Changes requested by a reviewer"]);
    }

    #[test]
    fn says_so_when_the_blocking_rule_is_unknown_or_couldnt_be_read() {
        assert_eq!(
            skipped_rules(&bypass()),
            ["A branch rule GitHub doesn't name"]
        );
        let rules = skipped_rules(&MergeBypass {
            checks_incomplete: true,
            rules_incomplete: true,
            unjudged_rules: vec!["CODE_SCANNING".into(), "UP_TO_DATE_BRANCH".into()],
            ..bypass()
        });
        assert_eq!(
            rules,
            [
                "A branch rule GitHub doesn't name",
                "Required checks Yarvis couldn't read",
                "Rules on main that Yarvis couldn't read",
                "May not be met, GitHub doesn't say: code scanning",
                "May not be met, GitHub doesn't say: the branch being up to date with main",
            ]
        );
    }

    #[test]
    fn accepts_a_rule_met_since_but_not_a_new_one_or_another_commit() {
        let offer = BypassOffer {
            head_sha: "a".repeat(40),
            base_ref: "main".into(),
            merge_methods: vec![MergeMethod::Squash],
            rules: vec!["Missing required review".into()],
        };
        let seen = |rules: &[&str]| rules.iter().map(|r| r.to_string()).collect::<Vec<_>>();
        let head = "a".repeat(40);
        assert!(
            offer
                .check_confirmed(
                    &head,
                    &seen(&["Missing required review", "Branch is behind main"])
                )
                .is_ok()
        );
        let refused = offer
            .check_confirmed(&head, &seen(&["Branch is behind main"]))
            .unwrap_err();
        assert!(refused.contains("Missing required review"), "{refused}");
        assert!(
            offer
                .check_confirmed(&"b".repeat(40), &seen(&["Missing required review"]))
                .is_err()
        );
    }
}
