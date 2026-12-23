//! What a merge past a pull request's branch rules would skip.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RequiredCheckState {
    Passing,
    /// Required, but nothing has reported it on this commit.
    Missing,
    Pending,
    Failing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequiredCheck {
    pub name: String,
    pub state: RequiredCheckState,
}

/// One PR's standing against its base branch's rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeBypass {
    /// Branch rules block the PR and GitHub says the viewer may merge past them.
    pub allowed: bool,
    pub head_sha: String,
    pub base_ref: String,
    pub merge_methods: Vec<MergeMethod>,
    /// The branch must be brought up to date first.
    pub behind: bool,
    pub review_decision: Option<ReviewDecision>,
    pub requires_code_owner_review: bool,
    /// Every required check, by name.
    pub required_checks: Vec<RequiredCheck>,
    /// GitHub didn't list every check, so `required_checks` may leave some out.
    pub checks_incomplete: bool,
    pub requires_resolved_threads: bool,
    pub unresolved_threads: i64,
    pub threads_truncated: bool,
    pub requires_signatures: bool,
    pub unsigned_commits: i64,
    /// Rules in force whose outcome GitHub doesn't report, as its rule type
    /// names (`CODE_SCANNING`, `REQUIRED_DEPLOYMENTS`...).
    pub unjudged_rules: Vec<String>,
    /// The base branch's rules couldn't all be read.
    pub rules_incomplete: bool,
}

/// Rule types that are judged from the PR itself, or that say nothing about
/// merging a PR (creating, deleting or force-pushing the branch).
const HANDLED_RULES: &[&str] = &[
    "PULL_REQUEST",
    "REQUIRED_STATUS_CHECKS",
    "REQUIRED_SIGNATURES",
    "REQUIRED_REVIEW_THREAD_RESOLUTION",
    "CREATION",
    "DELETION",
    "NON_FAST_FORWARD",
    "COPILOT_CODE_REVIEW",
];

fn check_state(node: &Value) -> RequiredCheckState {
    let outcome = if node["__typename"].as_str() == Some("CheckRun") {
        if node["status"].as_str() != Some("COMPLETED") {
            return RequiredCheckState::Pending;
        }
        &node["conclusion"]
    } else {
        &node["state"]
    };
    match outcome.as_str() {
        Some("SUCCESS" | "NEUTRAL" | "SKIPPED") => RequiredCheckState::Passing,
        Some("PENDING" | "EXPECTED") => RequiredCheckState::Pending,
        _ => RequiredCheckState::Failing,
    }
}

fn to_merge_bypass(repo: &Value, checks_refused: bool, rules_refused: bool) -> MergeBypass {
    let pr = &repo["pullRequest"];
    let base = &pr["baseRef"];
    let protection = &base["branchProtectionRule"];
    let rules = arr(&base["rules"]["nodes"]);
    let rule = |kind: &'static str| {
        rules
            .iter()
            .filter(move |r| r["type"].as_str() == Some(kind))
    };
    let pr_rule = |field: &str| rule("PULL_REQUEST").any(|r| truthy(&r["parameters"][field]));

    let rollup = &pr["commits"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"];
    let nodes = arr(&rollup["nodes"]);
    let mut checks: BTreeMap<String, RequiredCheckState> = BTreeMap::new();
    for node in nodes.iter().filter(|n| truthy(&n["isRequired"])) {
        let name = opt_str(&node["name"])
            .or_else(|| opt_str(&node["context"]))
            .unwrap_or_else(|| "check".into());
        let state = check_state(node);
        // Two apps can report the same name; the worse result is the one to show.
        checks
            .entry(name)
            .and_modify(|s| *s = state.max(*s))
            .or_insert(state);
    }
    let checks_incomplete = checks_refused
        || nodes.iter().any(Value::is_null)
        || truthy(&rollup["pageInfo"]["hasNextPage"]);
    if !checks_incomplete {
        let from_rulesets = rule("REQUIRED_STATUS_CHECKS")
            .flat_map(|r| arr(&r["parameters"]["requiredStatusChecks"]))
            .map(|c| &c["context"]);
        let from_protection = arr(&protection["requiredStatusCheckContexts"])
            .iter()
            .filter(|_| truthy(&protection["requiresStatusChecks"]));
        for name in from_rulesets
            .chain(from_protection)
            .filter_map(Value::as_str)
        {
            checks
                .entry(name.to_string())
                .or_insert(RequiredCheckState::Missing);
        }
    }

    let behind = pr["mergeStateStatus"].as_str() == Some("BEHIND");
    let mut unjudged: Vec<String> = Vec::new();
    let mut add = |kind: &str| {
        if !unjudged.iter().any(|k| k == kind) {
            unjudged.push(kind.to_string());
        }
    };
    // GitHub reports BLOCKED over BEHIND, so a blocked PR may be behind too.
    let strict = rule("REQUIRED_STATUS_CHECKS")
        .any(|r| truthy(&r["parameters"]["strictRequiredStatusChecksPolicy"]))
        || (truthy(&protection["requiresStatusChecks"])
            && truthy(&protection["requiresStrictStatusChecks"]));
    if strict && !behind {
        add("UP_TO_DATE_BRANCH");
    }
    if truthy(&protection["requireLastPushApproval"]) || pr_rule("requireLastPushApproval") {
        add("LAST_PUSH_APPROVAL");
    }
    for (field, kind) in [
        ("requiresLinearHistory", "REQUIRED_LINEAR_HISTORY"),
        ("requiresDeployments", "REQUIRED_DEPLOYMENTS"),
        ("lockBranch", "LOCK_BRANCH"),
        ("restrictsPushes", "UPDATE"),
    ] {
        if truthy(&protection[field]) {
            add(kind);
        }
    }
    for kind in rules.iter().filter_map(|r| r["type"].as_str()) {
        if !HANDLED_RULES.contains(&kind) {
            add(kind);
        }
    }

    let threads = arr(&pr["reviewThreads"]["nodes"]);
    MergeBypass {
        allowed: can_bypass_rules(pr, repo),
        head_sha: str_or(&pr["headRefOid"], ""),
        base_ref: str_or(&pr["baseRefName"], ""),
        merge_methods: allowed_merge_methods(repo),
        behind,
        review_decision: to_review_decision(&pr["reviewDecision"]),
        requires_code_owner_review: truthy(&protection["requiresCodeOwnerReviews"])
            || pr_rule("requireCodeOwnerReview"),
        required_checks: checks
            .into_iter()
            .map(|(name, state)| RequiredCheck { name, state })
            .collect(),
        checks_incomplete,
        requires_resolved_threads: truthy(&protection["requiresConversationResolution"])
            || pr_rule("requiredReviewThreadResolution")
            || rule("REQUIRED_REVIEW_THREAD_RESOLUTION").next().is_some(),
        unresolved_threads: threads.iter().filter(|t| !truthy(&t["isResolved"])).count() as i64,
        threads_truncated: i64_or(&pr["reviewThreads"]["totalCount"], 0) > threads.len() as i64,
        requires_signatures: truthy(&protection["requiresCommitSignatures"])
            || rule("REQUIRED_SIGNATURES").next().is_some(),
        unsigned_commits: arr(&pr["signatures"]["nodes"])
            .iter()
            .filter(|c| !truthy(&c["commit"]["signature"]["isValid"]))
            .count() as i64,
        unjudged_rules: unjudged,
        rules_incomplete: rules_refused
            || !base["rules"]["nodes"].is_array()
            || rules.iter().any(Value::is_null)
            || truthy(&base["rules"]["pageInfo"]["hasNextPage"]),
    }
}

impl GithubClient {
    /// Whether the viewer may merge the PR past its base branch's rules, and
    /// how it stands against each of them. Parts the token can't read are
    /// marked incomplete rather than failing the whole answer.
    pub async fn merge_bypass(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<MergeBypass, ClientError> {
        let payload = self
            .graphql_payload(
                MERGE_BYPASS_QUERY,
                json!({ "owner": owner, "repo": repo, "number": number }),
                None,
            )
            .await?;
        let errors = payload.errors.as_deref().unwrap_or_default();
        let repository = &payload.data["repository"];
        if !truthy(&repository["pullRequest"]) {
            return Err(if errors.is_empty() {
                pr_not_found(owner, repo, number)
            } else {
                github_error_from_graphql(errors).into()
            });
        }
        let checks_refused = errors.iter().any(GraphqlErrorEntry::is_refused_check);
        let rules_refused = errors.iter().any(|e| !e.is_refused_check());
        Ok(to_merge_bypass(repository, checks_refused, rules_refused))
    }
}
