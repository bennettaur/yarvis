//! Merging a PR past its base branch's rules, for a user GitHub says may.
//!
//! The module is private to the GitHub feature, so an agent tool, a
//! heads-down pass or a job can't be wired to it by accident.

use serde::{Deserialize, Serialize};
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

/// Why the ordinary merge must not go ahead, or `None` when no rule is in its
/// way. GitHub skips the rules without saying so for a viewer who may, so
/// this can't be left to it.
pub(super) fn ordinary_merge_refusal(bypass: &MergeBypass) -> Option<String> {
    if bypass.merge_queue == Some(true) {
        return Some(format!(
            "{} merges through a merge queue, which merging from here would skip. Add this pull request to the queue on GitHub.",
            base_name(bypass)
        ));
    }
    match bypass.merge_state.as_str() {
        // Conflicts and drafts aren't rules, and GitHub refuses those itself.
        "CLEAN" | "HAS_HOOKS" | "UNSTABLE" | "DIRTY" | "DRAFT" if bypass.merge_queue.is_some() => None,
        "BLOCKED" | "BEHIND" => Some(
            "Branch rules block this pull request. Reload it to see where it stands.".into(),
        ),
        _ => Some(
            "GitHub hasn't worked out whether this pull request can merge yet. Try again in a moment.".into(),
        ),
    }
}

/// What the user agreed to in the confirmation.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConfirmedBypass {
    pub(super) method: MergeMethod,
    pub(super) head_sha: String,
    base_ref: String,
    /// The rules it named, as the offer worded them.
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

    /// Refuses a merge at another commit, into another branch, or one that
    /// would skip something the user wasn't shown. A rule met since they
    /// looked doesn't matter.
    pub(super) fn check_confirmed(&self, confirmed: &ConfirmedBypass) -> Result<(), String> {
        if self.head_sha != confirmed.head_sha {
            return Err(
                "This pull request was pushed to since you opened it. Reload it and look again."
                    .into(),
            );
        }
        if self.base_ref != confirmed.base_ref {
            return Err(format!(
                "This pull request now merges into {}, not {}. Look again before merging.",
                self.base_ref, confirmed.base_ref
            ));
        }
        if !self.merge_methods.contains(&confirmed.method) {
            return Err(format!(
                "{} doesn't allow that way of merging. Pick another.",
                self.base_ref
            ));
        }
        let unseen: Vec<&str> = self
            .rules
            .iter()
            .filter(|r| !confirmed.rules.contains(r))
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

fn base_name(b: &MergeBypass) -> &str {
    if b.base_ref.is_empty() {
        "the base branch"
    } else {
        &b.base_ref
    }
}

fn unjudged_rule(kind: &str, base: &str) -> String {
    let what = match kind {
        "LOCK_BRANCH" => return format!("{base} is locked"),
        "UPDATE" => return format!("{base} limits who can update it"),
        "UP_TO_DATE_BRANCH" => format!("the branch being up to date with {base}"),
        "LAST_PUSH_APPROVAL" => "approval of the latest push by someone else".into(),
        "REQUIRED_REVIEWERS" => "review by the people a rule names".into(),
        "REQUIRED_LINEAR_HISTORY" => "a linear history".into(),
        "REQUIRED_DEPLOYMENTS" => "required deployments".into(),
        "WORKFLOWS" => "required workflows".into(),
        other => other.to_lowercase().replace('_', " "),
    };
    format!("May not be met (GitHub doesn't say): {what}")
}

/// What merging past the rules skips: first what is known not to be met, then
/// what GitHub or the token leaves unsaid.
fn skipped_rules(b: &MergeBypass) -> Vec<String> {
    let base = base_name(b);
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
    // GitHub says something blocks the PR. The lines after this are only what
    // might, so they can't stand in for it.
    if out.is_empty() {
        out.push("A branch rule GitHub doesn't name".into());
    }
    if b.checks_incomplete {
        out.push("Required checks Yarvis couldn't read".into());
    }
    if b.requires_resolved_threads && b.threads_truncated {
        out.push("Review threads past the first 100, which Yarvis didn't read".into());
    }
    if b.requires_signatures && b.commits_truncated {
        out.push("Signatures on all but the last 100 commits, which Yarvis didn't read".into());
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
            merge_state: "BLOCKED".into(),
            merge_queue: Some(false),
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
            commits_truncated: false,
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
            requires_signatures: true,
            commits_truncated: true,
            unjudged_rules: vec![
                "CODE_SCANNING".into(),
                "UP_TO_DATE_BRANCH".into(),
                "LOCK_BRANCH".into(),
            ],
            ..bypass()
        });
        assert_eq!(
            rules,
            [
                "A branch rule GitHub doesn't name",
                "Required checks Yarvis couldn't read",
                "Signatures on all but the last 100 commits, which Yarvis didn't read",
                "Rules on main that Yarvis couldn't read",
                "May not be met (GitHub doesn't say): code scanning",
                "May not be met (GitHub doesn't say): the branch being up to date with main",
                "main is locked",
            ]
        );
    }

    #[test]
    fn accepts_a_rule_met_since_but_nothing_else_the_user_didnt_confirm() {
        let offer = BypassOffer {
            head_sha: "a".repeat(40),
            base_ref: "main".into(),
            merge_methods: vec![MergeMethod::Squash],
            rules: vec!["Missing required review".into()],
        };
        let confirmed = |rules: &[&str]| ConfirmedBypass {
            method: MergeMethod::Squash,
            head_sha: "a".repeat(40),
            base_ref: "main".into(),
            rules: rules.iter().map(|r| r.to_string()).collect(),
        };
        let seen = || confirmed(&["Missing required review", "Branch is behind main"]);
        assert!(offer.check_confirmed(&seen()).is_ok());
        let refused = offer
            .check_confirmed(&confirmed(&["Branch is behind main"]))
            .unwrap_err();
        assert!(refused.contains("Missing required review"), "{refused}");
        for changed in [
            ConfirmedBypass {
                head_sha: "b".repeat(40),
                ..seen()
            },
            ConfirmedBypass {
                base_ref: "staging".into(),
                ..seen()
            },
            ConfirmedBypass {
                method: MergeMethod::Merge,
                ..seen()
            },
        ] {
            assert!(offer.check_confirmed(&changed).is_err(), "{changed:?}");
        }
    }
}
