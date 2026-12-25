//! A GitHub REST and GraphQL client over reqwest, with no SDK.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared, join};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::endpoints::GithubConfig;
use super::errors::{
    ClientError, FailureReason, GithubError, GraphqlErrorEntry, github_error_from,
    github_error_from_graphql, should_fall_back_to_rest,
};
use super::json::{
    arr, encode_uri_component, i64_or, js_string, number_or_zero, opt_str, str_or, truthy,
};
use super::queries::*;
use super::rate_limit::SendError;
use super::shapes::{
    allowed_merge_methods, can_bypass_rules, encode_repo_path, fork_qualified, map_review_state,
    pr_status_from_node, rest_like_issue, rest_like_pr, rest_like_reviews, sum_check_summaries,
    summarize_checks, summarize_commit_statuses, summarize_review_decision, to_issue_detail,
    to_issue_labels, to_issue_summary, to_pr_detail, to_pr_involvement, to_pr_summary,
    to_review_decision, to_review_thread, to_stack_entry, variables,
};
use super::transport::{DOWNLOAD_TIMEOUT, HttpRequest, HttpResponse};
use crate::types::issues::{
    FeedCandidate, FeedPage, IssueDetail, IssueRepoMeta, IssueRepoMetaTruncated, IssueSummary,
    RecentIssue,
};
pub use crate::types::pr::AllPrFiles;
use crate::types::pr::{
    AnnotationLevel, CheckAnnotation, CheckRunOutput, CommitsSince, DiffSide, MergeMethod,
    NewComment, PrDetail, PrFile, PrHead, PrInvolvement, PrRef, PrStack, PrStatus, PrSummary,
    ReviewDecision, ReviewThread, ReviewerState, ScanAlert, StackEntry, Viewer, ViewerReview,
    is_commit_sha,
};

mod factory_calls;
mod merge_bypass;

pub use factory_calls::{
    ApprovalReview, ApprovalTarget, CheckOutcome, CommitOnBranch, CreatedPr, FactoryPrState,
    GitCommit, NewPullRequest, PrReviewState,
};
pub use merge_bypass::{MergeBypass, RequiredCheck, RequiredCheckState};

const API_VERSION: &str = "2022-11-28";
const JSON_MEDIA_TYPE: &str = "application/vnd.github+json";

/// Kept for as long as the PRs tab trusts its own probe of the token, so a
/// token revoked on GitHub shows up there as one.
const VIEWER_LOGIN_TTL_MS: i64 = 10 * 60_000;

/// How long the PR lists wait for branch names before rendering without them.
/// Nesting is a nicety, so it must not hold the list itself hostage.
const BRANCH_LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// A caller that acts on a PR's exact head (the factory's PR reviewer) waits
/// this long for it, so a stalled GitHub can't hold up its tick.
const PR_HEAD_TIMEOUT: Duration = Duration::from_secs(15);

/// `contributionsCollection` is an expensive query; a stalled one shouldn't hold up the memory jobs after it.
const CONTRIBUTIONS_TIMEOUT: Duration = Duration::from_secs(20);

/// Caps one read at 500 reviews (5 pages of 100). A read that hits it reports
/// `truncated`, so the caller can carry on from the last review it got.
const MAX_CONTRIBUTION_PAGES: usize = 5;

/// Follow-up pages of review threads a PR detail load will make. A PR busy
/// enough to pass this is shown with its first threads rather than costing a
/// request per page on every load.
const MAX_REVIEW_THREAD_PAGES: usize = 10;

/// How far `pr_stack` walks in each direction. Each layer costs a round trip,
/// so this bounds the price of the lookup; hitting it sets `truncated` rather
/// than presenting a partial chain as the whole thing.
const STACK_MAX_DEPTH: usize = 10;

/// The most refs one batched poll read takes. Every PR's checks and reviews
/// count toward GitHub's per-query cost and time limit, so a caller splits a
/// longer list rather than sending one query GitHub might refuse.
pub const POLL_BATCH_SIZE: usize = 25;

/// A fallback reason is logged at most this often.
const FALLBACK_NOTE_INTERVAL_MS: i64 = 60_000;

/// One cached login lookup, shared by every caller that asks while it runs.
pub(crate) struct ViewerEntry {
    login: Shared<BoxFuture<'static, Result<String, ClientError>>>,
    expires_at: i64,
    generation: u64,
}

/// Identifies one PR for the batched lookups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrNumberRef {
    pub owner: String,
    pub repo: String,
    pub number: i64,
}

/// A branch in a GitHub repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchRef {
    pub owner: String,
    pub repo: String,
    pub branch: String,
}

/// A PR someone might want the viewer to review, with what deciding that needs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewCandidate {
    #[serde(flatten)]
    pub involvement: PrInvolvement,
    pub approvals: i64,
    pub changes_requested: i64,
    pub review_decision: Option<ReviewDecision>,
    pub changed_lines: i64,
    pub changed_files: i64,
}

/// Where a PR's checks stand, from GitHub's rollup of its head commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChecksRollup {
    Passing,
    Pending,
    Failing,
    /// The token was refused the checks, so nothing is known about them.
    Unreadable,
}

/// Whether GitHub can merge a PR's head into its base without conflicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mergeability {
    Mergeable,
    Conflicting,
    /// GitHub hasn't worked it out yet; it does so lazily after a push.
    Unknown,
}

/// One open PR with what deciding whether it can merge needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeCandidate {
    /// With `base_ref` and `head_ref` filled in (`head_ref` unset for a fork).
    pub summary: PrSummary,
    pub head_sha: String,
    pub default_branch: Option<String>,
    /// The method a merge from the queue uses: the viewer's default on the repo
    /// when the repo still allows it, else the first it allows.
    pub merge_method: Option<MergeMethod>,
    pub mergeable: Mergeability,
    pub review_decision: Option<ReviewDecision>,
    /// `None` when the head commit has no checks at all.
    pub checks: Option<ChecksRollup>,
    pub unresolved_threads: i64,
    /// The PR has more threads than were read, so some may be unresolved unseen.
    pub threads_truncated: bool,
    /// Commits among the PR's last 100 without a verified signature.
    pub unsigned_commits: i64,
}

/// Open PRs as merge candidates, and whether the search had more than it returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeCandidateSearch {
    pub candidates: Vec<MergeCandidate>,
    pub truncated: bool,
}

/// What the merge queue needs to know about a PR's base branch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BaseBranchFacts {
    /// A ruleset or branch protection requires signed commits.
    pub requires_signatures: bool,
    /// A ruleset or branch protection requires a code owner's review.
    pub requires_code_owner_review: bool,
    /// The open PR in the repo whose head is this branch: the layer below in a stack.
    pub open_pr_on_branch: Option<i64>,
}

/// GitHub's merge verdict on one PR and the head it judged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeState {
    /// GitHub's `MergeStateStatus`, upper case: `CLEAN`, `BLOCKED`, `BEHIND`...
    pub status: String,
    pub head_sha: String,
    /// Whether the base has a merge queue; `None` when GitHub didn't say.
    pub merge_queue: Option<bool>,
}

/// How many PRs one merge-state query asks about. GitHub computes each one's
/// state as it answers, and a large batch runs past its time limit.
const MERGE_STATE_BATCH: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertPr {
    pub number: i64,
    pub title: String,
    pub body: String,
    pub url: String,
    pub merged_at: String,
}

/// A GitHub Actions job, as `actions_job` reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionsJob {
    pub id: i64,
    pub name: String,
    pub conclusion: Option<String>,
    pub html_url: Option<String>,
    pub steps: Vec<ActionsStep>,
}

/// One step of a job. Its times are RFC 3339 to the second, as GitHub sends them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionsStep {
    pub number: i64,
    pub name: String,
    pub conclusion: Option<String>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchCommit {
    pub sha: String,
    pub message: String,
    pub url: String,
}

/// One review the viewer submitted, as the contributions API reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewContribution {
    /// The review's GraphQL node id.
    pub review_id: String,
    pub state: ReviewerState,
    pub submitted_at: String,
    pub owner: String,
    pub repo: String,
    pub number: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewContributions {
    /// Oldest first.
    pub contributions: Vec<ReviewContribution>,
    /// True when the page cap stopped the read before the end of the window.
    pub truncated: bool,
    /// Contributions GitHub counted but left out because the token can't see
    /// them, such as an org that requires SSO the token isn't authorized for.
    pub restricted_count: i64,
}

/// One PR as the workspace poller reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolledPr {
    pub number: i64,
    pub url: String,
    pub draft: bool,
    /// The branch the PR merges from; `owner:branch` for a fork's.
    pub head_branch: String,
    /// When the PR was closed or merged; null while it is open.
    pub closed_at: Option<String>,
    pub status: PrStatus,
    /// Null when nothing waits on review: a draft, or a PR that is no longer open.
    pub review_decision: Option<ReviewDecision>,
}

/// Each ref's answer from a batched read, or why that one ref couldn't be read.
pub type BatchResult<T> = Result<T, GithubError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirEntry {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeHit {
    pub path: String,
    pub fragments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrFilesAtHead {
    /// The commit the files were read at; null when a push landed mid-read,
    /// or when the provider didn't name one.
    pub head_sha: Option<String>,
    pub files: Vec<PrFile>,
    /// The list is shorter than the PR's own file count.
    pub incomplete: bool,
}

/// GitHub's review verbs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewEvent {
    /// Accepts the PR.
    Approve,
    /// Blocks it. GitHub requires a body.
    RequestChanges,
    /// An unbinding comment.
    Comment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmittedReview {
    /// The review's GraphQL node id, the one `review_contributions` reports.
    pub node_id: Option<String>,
    pub commit_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewLineComment {
    pub path: String,
    pub line: i64,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentReview {
    pub commit_id: String,
    pub body: String,
    pub comments: Vec<ReviewLineComment>,
}

/// Where a posted review comment landed: on its lines, or on the whole file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommentPlacement {
    Line,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostedComment {
    pub commit_id: String,
    pub placement: CommentPlacement,
}

/// Narrows a repo's issue list. Unset fields don't filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoIssuesFilter {
    pub assignee: Option<String>,
    /// "open" (the default), "closed" or "all".
    pub state: Option<String>,
    /// Issues carrying every one of these.
    pub labels: Option<Vec<String>>,
}

/// An issue edit. GitHub leaves an unset field alone; `labels` and `assignees`
/// replace the whole set, so an empty list clears it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// "open" or "closed".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub labels: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignees: Option<Vec<String>>,
}

/// A conversation comment with its author's numeric id, which unlike a login
/// can't be re-registered after a rename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueCommentRef {
    pub id: i64,
    pub body: String,
    pub author_id: Option<i64>,
    pub author: String,
}

/// A client for the GitHub `config` points at: github.com unless overridden
/// with a local stand-in. The only way to build a [`GithubClient`].
pub fn create_github_client(config: &GithubConfig, token: &str) -> GithubClient {
    GithubClient {
        token_key: config.token_key(token).to_string(),
        viewer_key: config.token_key(token),
        token: token.into(),
        config: config.clone(),
    }
}

/// Talks to GitHub as one token. Cheap to clone.
#[derive(Clone)]
pub struct GithubClient {
    config: GithubConfig,
    token: Arc<str>,
    /// The token's stand-in in the rate-limit map.
    token_key: String,
    viewer_key: u64,
}

impl std::fmt::Debug for GithubClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GithubClient")
            .field("endpoints", self.config.endpoints())
            .finish_non_exhaustive()
    }
}

/// Options for a GraphQL call.
#[derive(Default, Clone, Copy)]
struct GraphqlOptions {
    /// Keep a response whose `data` is populated even though some fields
    /// errored. Only for multi-target operations, where one unresolvable repo
    /// would otherwise sink every other result; single-target queries stay
    /// strict so a failure surfaces as a failure.
    allow_partial: bool,
    timeout: Option<Duration>,
}

/// A GraphQL reply, errors included.
struct GraphqlPayload {
    data: Value,
    errors: Option<Vec<GraphqlErrorEntry>>,
}

impl GraphqlPayload {
    /// The errors, unless every one is a check the token may not read and the
    /// data is there: a fine-grained token can't be granted the Checks
    /// permission, which costs the checks, not the rest of the answer.
    fn refusal(&self) -> Option<GithubError> {
        let errors = self.errors.as_ref()?;
        if truthy(&self.data) && errors.iter().all(GraphqlErrorEntry::is_refused_check) {
            return None;
        }
        Some(github_error_from_graphql(errors))
    }
}

fn not_found(what: &str) -> ClientError {
    GithubError::new(
        404,
        FailureReason::NotFound,
        format!("{what} wasn't found. GitHub also answers this for a private repository the token can't see, so check the token has access to it."),
        "graphql",
    )
    .into()
}

fn pr_not_found(owner: &str, repo: &str, number: i64) -> ClientError {
    ClientError::Other(format!("pull request {owner}/{repo}#{number} not found"))
}

fn iso(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// The path of a repo in REST URLs. Owner and repo are encoded, and `.` or
/// `..` refused, so neither can move the request to another endpoint.
fn repo_path(owner: &str, repo: &str) -> Result<String, ClientError> {
    for part in [owner, repo] {
        if part.is_empty() || part == "." || part == ".." {
            return Err(ClientError::InvalidInput(format!(
                "{part:?} is not a GitHub owner or repository name"
            )));
        }
    }
    Ok(format!(
        "/repos/{}/{}",
        encode_uri_component(owner),
        encode_uri_component(repo)
    ))
}

/// The hosts GitHub sends a job log download to: Actions' results service
/// and the Azure blob storage behind it. A redirect anywhere else isn't
/// followed, since the link is GitHub's to choose and nothing else's.
const LOG_HOST_SUFFIXES: [&str; 2] = [".actions.githubusercontent.com", ".blob.core.windows.net"];

/// The redirect's target, when it is https on one of [`LOG_HOST_SUFFIXES`].
fn log_download_url(location: &str) -> Result<String, ClientError> {
    let refused = || {
        ClientError::Other(
            "GitHub sent the job's log somewhere other than its log storage, so it wasn't fetched"
                .into(),
        )
    };
    let url = url::Url::parse(location).map_err(|_| refused())?;
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let on_log_storage = LOG_HOST_SUFFIXES
        .iter()
        .any(|suffix| host.ends_with(suffix));
    if url.scheme() != "https" || !on_log_storage {
        return Err(refused());
    }
    Ok(url.into())
}

/// A refused review comment whose line isn't part of the diff: an unchanged
/// line outside every hunk, or a line number from the other side of the diff.
/// GitHub has worded this more than one way, so each known wording is matched,
/// but only about a line: a path that "could not be resolved" is not in the
/// PR, and a file comment would fail the same way.
fn is_line_outside_diff(error: &GithubError) -> bool {
    error.status == 422
        && error.details.iter().any(|d| {
            let d = d.to_ascii_lowercase();
            d.contains("diff_hunk")
                || (mentions_line(&d)
                    && (d.contains("must be part of the diff")
                        || d.contains("could not be resolved")))
        })
}

/// `/line\b/`: "line" not followed by a letter, digit or underscore.
fn mentions_line(lowercase: &str) -> bool {
    lowercase.match_indices("line").any(|(i, _)| {
        lowercase[i + 4..]
            .chars()
            .next()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'))
    })
}

/// GitHub refused the `commit_id` of a review or a review comment, which happens when the
/// commit the reviewer viewed was force-pushed out of the PR.
fn is_unknown_commit(error: &GithubError) -> bool {
    error.status == 422
        && error.details.iter().any(|d| {
            let d = d.to_ascii_lowercase();
            d.contains("commit_id") || d.contains("commit_sha")
        })
}

/// The lines a review comment was meant for, as the heading of its file-level fallback.
fn describe_comment_lines(input: &NewComment) -> String {
    let side = input.side.unwrap_or(DiffSide::Right);
    let start_side = input.start_side.unwrap_or(side);
    let suffix = |s: DiffSide| {
        if s == DiffSide::Left {
            " of the old file"
        } else {
            ""
        }
    };
    match input.start_line {
        None => format!("**Line {}{}**", input.line, suffix(side)),
        Some(start) if start_side != side => format!(
            "**Line {start}{} to line {}{}**",
            suffix(start_side),
            input.line,
            suffix(side)
        ),
        Some(start) => format!("**Lines {start}-{}{}**", input.line, suffix(side)),
    }
}

fn to_review_candidate(node: &Value) -> ReviewCandidate {
    let states: Vec<String> = arr(&node["latestOpinionatedReviews"]["nodes"])
        .iter()
        .map(|r| js_string(&r["state"]).unwrap_or_default().to_uppercase())
        .collect();
    ReviewCandidate {
        involvement: to_pr_involvement(node),
        approvals: states.iter().filter(|s| *s == "APPROVED").count() as i64,
        changes_requested: states.iter().filter(|s| *s == "CHANGES_REQUESTED").count() as i64,
        review_decision: to_review_decision(&node["reviewDecision"]),
        changed_lines: number_or_zero(&node["additions"]) + number_or_zero(&node["deletions"]),
        changed_files: number_or_zero(&node["changedFiles"]),
    }
}

fn to_merge_candidate(node: &Value, checks_refused: bool) -> MergeCandidate {
    let non_empty = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    let mut summary = to_pr_involvement(node).summary;
    summary.base_ref = non_empty(&node["baseRefName"]);
    // A fork's branch lives outside the repo, so no PR there can be stacked on it.
    summary.head_ref = if truthy(&node["isCrossRepository"]) {
        None
    } else {
        non_empty(&node["headRefName"])
    };
    let repo = &node["repository"];
    let allowed = allowed_merge_methods(repo);
    let preferred =
        serde_json::from_value::<MergeMethod>(repo["viewerDefaultMergeMethod"].clone()).ok();
    let merge_method = preferred
        .filter(|m| allowed.contains(m))
        .or_else(|| allowed.first().copied());
    let mergeable = match js_string(&node["mergeable"]).unwrap_or_default().as_str() {
        "MERGEABLE" => Mergeability::Mergeable,
        "CONFLICTING" => Mergeability::Conflicting,
        _ => Mergeability::Unknown,
    };
    let rollup = &node["head"]["nodes"][0]["commit"]["statusCheckRollup"];
    let checks = if checks_refused {
        Some(ChecksRollup::Unreadable)
    } else if truthy(rollup) {
        Some(
            match js_string(&rollup["state"]).unwrap_or_default().as_str() {
                "SUCCESS" => ChecksRollup::Passing,
                "PENDING" | "EXPECTED" => ChecksRollup::Pending,
                _ => ChecksRollup::Failing,
            },
        )
    } else {
        None
    };
    let threads = arr(&node["reviewThreads"]["nodes"]);
    let unresolved_threads = threads.iter().filter(|t| !truthy(&t["isResolved"])).count() as i64;
    let threads_truncated = i64_or(&node["reviewThreads"]["totalCount"], 0) > threads.len() as i64;
    let unsigned_commits = arr(&node["signatures"]["nodes"])
        .iter()
        .filter(|c| !truthy(&c["commit"]["signature"]["isValid"]))
        .count() as i64;
    MergeCandidate {
        summary,
        head_sha: str_or(&node["headRefOid"], ""),
        default_branch: non_empty(&repo["defaultBranchRef"]["name"]),
        merge_method,
        mergeable,
        review_decision: to_review_decision(&node["reviewDecision"]),
        checks,
        unresolved_threads,
        threads_truncated,
        unsigned_commits,
    }
}

/// Reads a base branch's rules from both places GitHub keeps them: classic
/// branch protection and rulesets (`Ref.rules` lists the rules that apply).
fn to_base_branch_facts(node: &Value, branch: &str) -> BaseBranchFacts {
    let protection = &node["branchProtectionRule"];
    let rules = arr(&node["rules"]["nodes"]);
    let rule = |kind: &'static str| {
        rules
            .iter()
            .filter(move |r| r["type"].as_str() == Some(kind))
    };
    BaseBranchFacts {
        requires_signatures: truthy(&protection["requiresCommitSignatures"])
            || rule("REQUIRED_SIGNATURES").next().is_some(),
        requires_code_owner_review: truthy(&protection["requiresCodeOwnerReviews"])
            || rule("PULL_REQUEST").any(|r| truthy(&r["parameters"]["requireCodeOwnerReview"])),
        // `associatedPullRequests` can hold PRs from forks with a same-named branch.
        open_pr_on_branch: arr(&node["associatedPullRequests"]["nodes"])
            .iter()
            .find(|p| p["headRefName"].as_str() == Some(branch) && !truthy(&p["isCrossRepository"]))
            .map(|p| i64_or(&p["number"], 0)),
    }
}

/// GitHub's own charset for owner and repo names. Checked because these become
/// a `refKey`, which is split on `/` when it's read back.
fn is_github_name(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn parses_as_date(s: &str) -> bool {
    DateTime::parse_from_rfc3339(s).is_ok()
        || chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

/// Drops a node missing the fields that identify the review, its PR, or when it happened.
fn to_review_contribution(node: &Value) -> Option<ReviewContribution> {
    let review = &node["pullRequestReview"];
    let pr = &node["pullRequest"];
    let owner = pr["repository"]["owner"]["login"].as_str()?;
    let repo = pr["repository"]["name"].as_str()?;
    let submitted_at = if review["submittedAt"].is_null() {
        &node["occurredAt"]
    } else {
        &review["submittedAt"]
    };
    let submitted_at = submitted_at.as_str()?;
    if !pr["number"].is_number()
        || !is_github_name(owner)
        || !is_github_name(repo)
        || !parses_as_date(submitted_at)
    {
        return None;
    }
    Some(ReviewContribution {
        review_id: review["id"].as_str()?.to_string(),
        state: map_review_state(&review["state"]),
        submitted_at: submitted_at.to_string(),
        owner: owner.to_string(),
        repo: repo.to_string(),
        number: i64_or(&pr["number"], 0),
    })
}

fn lookup_variables(refs: &[PrNumberRef], viewer_login: &str) -> Value {
    let mut pairs = vec![("viewer".to_string(), json!(viewer_login))];
    pairs.extend(number_ref_variables(refs));
    variables(pairs)
}

fn number_ref_variables(refs: &[PrNumberRef]) -> Vec<(String, Value)> {
    refs.iter()
        .enumerate()
        .flat_map(|(i, r)| {
            [
                (format!("o{i}"), json!(r.owner)),
                (format!("r{i}"), json!(r.repo)),
                (format!("n{i}"), json!(r.number)),
            ]
        })
        .collect()
}

/// A PR read with the poll fields as a [`PolledPr`].
fn to_polled_pr(pr: &Value) -> PolledPr {
    let status = pr_status_from_node(pr);
    let awaiting_review = !status.merged && status.state == "open" && !truthy(&pr["isDraft"]);
    PolledPr {
        number: i64_or(&pr["number"], 0),
        url: str_or(&pr["url"], ""),
        draft: truthy(&pr["isDraft"]),
        head_branch: fork_qualified(
            &str_or(&pr["headRefName"], ""),
            truthy(&pr["isCrossRepository"]),
            pr["headRepositoryOwner"]["login"].as_str(),
        ),
        closed_at: opt_str(&pr["closedAt"]),
        review_decision: awaiting_review.then(|| summarize_review_decision(&rest_like_reviews(pr))),
        status,
    }
}

fn same_owner(node: &Value, owner: &str) -> bool {
    node["headRepositoryOwner"]["login"]
        .as_str()
        .is_some_and(|login| login.to_lowercase() == owner.to_lowercase())
}

fn to_pr_file(f: &Value, with_previous: bool) -> PrFile {
    PrFile {
        filename: str_or(&f["filename"], ""),
        previous_filename: if with_previous {
            opt_str(&f["previous_filename"])
        } else {
            None
        },
        status: str_or(&f["status"], ""),
        additions: i64_or(&f["additions"], 0),
        deletions: i64_or(&f["deletions"], 0),
        patch: opt_str(&f["patch"]),
    }
}

impl GithubClient {
    fn now(&self) -> i64 {
        (self.config.0.clock)()
    }

    fn api_base(&self) -> &str {
        self.config.0.endpoints.api()
    }

    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, SendError> {
        let inner = &self.config.0;
        inner
            .rate_limits
            .send(
                inner.transport.as_ref(),
                &self.token_key,
                request,
                inner.clock.as_ref(),
            )
            .await
    }

    /// A REST failure before any answer: a rate-limit backoff, or GitHub unreachable.
    fn unanswered(e: SendError) -> ClientError {
        match e {
            SendError::Backoff(e) => e.into(),
            SendError::Transport(e) => {
                ClientError::Other(format!("Couldn't reach GitHub: {}", e.message))
            }
        }
    }

    fn rest_request(&self, method: Method, url: String, accept: &str) -> HttpRequest {
        HttpRequest::new(method, url)
            .header("authorization", format!("Bearer {}", self.token))
            .header("accept", accept)
            .header("x-github-api-version", API_VERSION)
    }

    async fn rest_send(&self, request: HttpRequest) -> Result<HttpResponse, ClientError> {
        self.send(request).await.map_err(Self::unanswered)
    }

    fn error_from(&self, response: &HttpResponse, request: &str) -> ClientError {
        github_error_from(
            response.status,
            &response.headers,
            &response.body,
            request,
            self.now(),
        )
        .into()
    }

    fn parse_json(response: &HttpResponse, request: &str) -> Result<Value, ClientError> {
        serde_json::from_slice(&response.body).map_err(|e| {
            ClientError::Other(format!("GitHub's reply to {request} wasn't JSON: {e}"))
        })
    }

    /// A REST GET of `path` (under the API base), as JSON.
    async fn api(&self, path: &str) -> Result<Value, ClientError> {
        let request = self.rest_request(
            Method::GET,
            format!("{}{path}", self.api_base()),
            JSON_MEDIA_TYPE,
        );
        let response = self.rest_send(request).await?;
        if !response.ok() {
            return Err(self.error_from(&response, path));
        }
        Self::parse_json(&response, path)
    }

    /// A REST write with a JSON body. Fails on a non-ok answer, naming the method and path.
    async fn send_rest(
        &self,
        path: &str,
        method: Method,
        body: &impl Serialize,
    ) -> Result<HttpResponse, ClientError> {
        let request = self
            .rest_request(
                method.clone(),
                format!("{}{path}", self.api_base()),
                JSON_MEDIA_TYPE,
            )
            .header("content-type", "application/json")
            .body(serde_json::to_vec(body).expect("a JSON body serializes"));
        let response = self.rest_send(request).await?;
        if !response.ok() {
            return Err(self.error_from(&response, &format!("{method} {path}")));
        }
        Ok(response)
    }

    async fn mutate(
        &self,
        path: &str,
        method: Method,
        body: &impl Serialize,
    ) -> Result<(), ClientError> {
        self.send_rest(path, method, body).await.map(|_| ())
    }

    async fn graphql(
        &self,
        query: &str,
        variables: Value,
        options: GraphqlOptions,
    ) -> Result<Value, ClientError> {
        let payload = self
            .graphql_payload(query, variables, options.timeout)
            .await?;
        if let Some(errors) = &payload.errors
            && !(options.allow_partial && truthy(&payload.data))
        {
            return Err(github_error_from_graphql(errors).into());
        }
        Ok(payload.data)
    }

    async fn graphql_strict(&self, query: &str, variables: Value) -> Result<Value, ClientError> {
        self.graphql(query, variables, GraphqlOptions::default())
            .await
    }

    /// The raw reply, errors included, for a caller that decides which it can live with.
    async fn graphql_payload(
        &self,
        query: &str,
        variables: Value,
        timeout: Option<Duration>,
    ) -> Result<GraphqlPayload, ClientError> {
        let upstream = |explanation: String| -> ClientError {
            GithubError::new(502, FailureReason::UpstreamError, explanation, "graphql").into()
        };
        let mut request =
            HttpRequest::new(Method::POST, self.config.0.endpoints.graphql().to_string())
                .header("authorization", format!("Bearer {}", self.token))
                .header("content-type", "application/json")
                .body(
                    serde_json::to_vec(&json!({ "query": query, "variables": variables }))
                        .expect("serializes"),
                );
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        let response = match self.send(request).await {
            Ok(response) => response,
            // A rate-limit backoff and a caller's own deadline pass through as they are.
            Err(SendError::Backoff(e)) => return Err(e.into()),
            Err(SendError::Transport(e)) if e.timed_out && timeout.is_some() => {
                return Err(ClientError::Other(format!(
                    "GitHub took too long to answer: {}",
                    e.message
                )));
            }
            Err(SendError::Transport(e)) => {
                return Err(upstream(format!("Couldn't reach GitHub: {}", e.message)));
            }
        };
        // 404 on the endpoint itself (a missing resource is a NOT_FOUND error in a
        // 200 reply) means there's no GraphQL API to ask.
        if response.status == 404 {
            return Err(upstream("GitHub's GraphQL API isn't available.".into()));
        }
        if !response.ok() {
            return Err(self.error_from(&response, "graphql"));
        }
        // A proxy or outage page can come back as HTML with a 200.
        let Ok(payload) = serde_json::from_slice::<Value>(&response.body) else {
            return Err(upstream("GitHub's GraphQL reply wasn't JSON.".into()));
        };
        let errors = match &payload["errors"] {
            Value::Null => None,
            Value::Array(entries) => Some(
                entries
                    .iter()
                    .cloned()
                    .map(GraphqlErrorEntry)
                    .collect::<Vec<_>>(),
            ),
            _ => Some(Vec::new()),
        };
        let data = payload["data"].clone();
        if data.is_null() && errors.as_ref().is_none_or(Vec::is_empty) {
            return Err(upstream("GitHub's GraphQL reply was empty.".into()));
        }
        Ok(GraphqlPayload { data, errors })
    }

    /// Reads through GraphQL, which has a rate-limit budget of its own, and
    /// through REST only when GraphQL can't answer (`should_fall_back_to_rest`).
    /// The hot reads go this way so polling stops draining the REST budget.
    async fn graphql_first<T, Rest>(
        &self,
        via_graphql: impl Future<Output = Result<T, ClientError>>,
        via_rest: impl FnOnce() -> Rest,
    ) -> Result<T, ClientError>
    where
        Rest: Future<Output = Result<T, ClientError>>,
    {
        match via_graphql.await {
            Err(e) if should_fall_back_to_rest(&e) => {
                self.note_rest_fallback(&e);
                via_rest().await
            }
            other => other,
        }
    }

    /// Logs a switch to REST once a minute per reason: while GraphQL is limited
    /// every read switches, but a broken query is its own line rather than lost
    /// among those.
    fn note_rest_fallback(&self, e: &ClientError) {
        let reason = e.to_string();
        let now = self.now();
        let mut notes = self.config.0.fallback_notes.lock().expect("fallback notes");
        if notes
            .get(&reason)
            .is_some_and(|last| now - last < FALLBACK_NOTE_INTERVAL_MS)
        {
            return;
        }
        tracing::warn!("[github] GraphQL couldn't answer, reading through REST: {reason}");
        notes.insert(reason, now);
    }

    /// The signed-in account. Asked once per token while the answer is fresh,
    /// and concurrent callers share one request. A failure isn't kept.
    pub async fn viewer(&self) -> Result<Viewer, ClientError> {
        let inner = &self.config.0;
        let now = self.now();
        let (login, generation) = {
            let mut logins = inner.viewer_logins.lock().expect("viewer logins");
            match logins.get(&self.viewer_key) {
                Some(entry) if entry.expires_at > now => (entry.login.clone(), entry.generation),
                _ => {
                    let this = self.clone();
                    let lookup: BoxFuture<'static, Result<String, ClientError>> =
                        Box::pin(async move { this.fetch_viewer_login().await });
                    let login = lookup.shared();
                    let generation = inner.viewer_generation.fetch_add(1, Ordering::Relaxed);
                    logins.insert(
                        self.viewer_key,
                        ViewerEntry {
                            login: login.clone(),
                            expires_at: now + VIEWER_LOGIN_TTL_MS,
                            generation,
                        },
                    );
                    (login, generation)
                }
            }
        };
        let result = login.await;
        if result.is_err() {
            let mut logins = inner.viewer_logins.lock().expect("viewer logins");
            if logins
                .get(&self.viewer_key)
                .is_some_and(|e| e.generation == generation)
            {
                logins.remove(&self.viewer_key);
            }
        }
        result.map(|login| Viewer { login, id: None })
    }

    async fn fetch_viewer_login(&self) -> Result<String, ClientError> {
        self.graphql_first(
            async {
                let data = self.graphql_strict(VIEWER_QUERY, json!({})).await?;
                Ok(str_or(&data["viewer"]["login"], ""))
            },
            || async { Ok(str_or(&self.api("/user").await?["login"], "")) },
        )
        .await
    }

    async fn search_items(&self, query: &str) -> Result<Vec<Value>, ClientError> {
        let data = self
            .api(&format!(
                "/search/issues?q={}&per_page=50&sort=created&order=desc",
                encode_uri_component(query)
            ))
            .await?;
        Ok(arr(&data["items"]).to_vec())
    }

    /// PRs matching a search, newest first. Issues the search also returns are dropped.
    pub async fn search(&self, query: &str) -> Result<Vec<PrSummary>, ClientError> {
        Ok(self
            .search_items(query)
            .await?
            .iter()
            .filter(|i| truthy(&i["pull_request"]))
            .map(to_pr_summary)
            .collect())
    }

    /// Fills in each PR's base and head branch, which the REST search omits, so a
    /// list can tell which PRs are stacked on one another. One batched request for
    /// the whole list. A failed or slow lookup returns the PRs unchanged: the list
    /// still renders, just without its stacks nested.
    pub async fn lookup_branches(&self, prs: Vec<PrSummary>) -> Vec<PrSummary> {
        if prs.is_empty() {
            return prs;
        }
        let refs: Vec<PrNumberRef> = prs
            .iter()
            .map(|pr| PrNumberRef {
                owner: pr.owner.clone(),
                repo: pr.repo.clone(),
                number: pr.number,
            })
            .collect();
        let options = GraphqlOptions {
            allow_partial: true,
            timeout: Some(BRANCH_LOOKUP_TIMEOUT),
        };
        let data = match self
            .graphql(
                &build_branch_lookup_query(prs.len()),
                variables(number_ref_variables(&refs)),
                options,
            )
            .await
        {
            Ok(data) => data,
            Err(e) => {
                tracing::error!("[github] could not look up PR branches: {e}");
                return prs;
            }
        };
        prs.into_iter()
            .enumerate()
            .map(|(i, pr)| {
                let node = &data[format!("pr{i}")]["pullRequest"];
                if !truthy(node) {
                    return pr;
                }
                let non_empty =
                    |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
                // A fork's branch lives outside this repo, so no PR here can sit on it,
                // and a fork's `main` would otherwise claim every PR targeting this `main`.
                let head_ref = if truthy(&node["isCrossRepository"]) {
                    None
                } else {
                    non_empty(&node["headRefName"])
                };
                PrSummary {
                    base_ref: non_empty(&node["baseRefName"]),
                    head_ref,
                    ..pr
                }
            })
            .collect()
    }

    /// Search that also reports the viewer's own reviews on each hit. Runs on
    /// GraphQL because the REST search can't return per-PR review state without
    /// a follow-up call per row.
    pub async fn search_involvement(
        &self,
        query: &str,
        viewer_login: &str,
        limit: i64,
    ) -> Result<Vec<PrInvolvement>, ClientError> {
        let data = self
            .graphql_strict(
                PR_INVOLVEMENT_SEARCH_QUERY,
                json!({ "q": query, "viewer": viewer_login, "limit": limit }),
            )
            .await?;
        // The ISSUE search type returns issues too; those match no inline fragment
        // and come back as empty objects.
        Ok(arr(&data["search"]["nodes"])
            .iter()
            .filter(|n| truthy(&n["number"]))
            .map(to_pr_involvement)
            .collect())
    }

    /// PRs to review, with each one's size and the reviews standing on it.
    pub async fn search_review_candidates(
        &self,
        query: &str,
        viewer_login: &str,
        limit: i64,
    ) -> Result<Vec<ReviewCandidate>, ClientError> {
        let data = self
            .graphql_strict(
                REVIEW_CANDIDATE_SEARCH_QUERY,
                json!({ "q": query, "viewer": viewer_login, "limit": limit }),
            )
            .await?;
        Ok(arr(&data["search"]["nodes"])
            .iter()
            .filter(|n| truthy(&n["number"]))
            .map(to_review_candidate)
            .collect())
    }

    /// The named PRs as review candidates, in one request, in the order asked:
    /// `None` for a ref that no longer resolves (repo gone, PR deleted, access
    /// lost), so callers can match answers to what they asked about.
    pub async fn lookup_review_candidates(
        &self,
        refs: &[PrNumberRef],
        viewer_login: &str,
    ) -> Result<Vec<Option<ReviewCandidate>>, ClientError> {
        if refs.is_empty() {
            return Ok(Vec::new());
        }
        let data = self
            .graphql(
                &build_pr_lookup_query(refs.len(), REVIEW_CANDIDATE_FIELDS),
                lookup_variables(refs, viewer_login),
                GraphqlOptions {
                    allow_partial: true,
                    timeout: None,
                },
            )
            .await?;
        Ok((0..refs.len())
            .map(|i| {
                let node = &data[format!("pr{i}")]["pullRequest"];
                truthy(&node["number"]).then(|| to_review_candidate(node))
            })
            .collect())
    }

    /// The named PRs with the viewer's reviews, in one request. Refs that no
    /// longer resolve are dropped rather than failing the batch.
    pub async fn lookup_involvement(
        &self,
        refs: &[PrNumberRef],
        viewer_login: &str,
    ) -> Result<Vec<PrInvolvement>, ClientError> {
        if refs.is_empty() {
            return Ok(Vec::new());
        }
        let data = self
            .graphql(
                &build_pr_lookup_query(refs.len(), PR_INVOLVEMENT_FIELDS),
                lookup_variables(refs, viewer_login),
                GraphqlOptions {
                    allow_partial: true,
                    timeout: None,
                },
            )
            .await?;
        Ok((0..refs.len())
            .filter_map(|i| {
                let node = &data[format!("pr{i}")]["pullRequest"];
                truthy(&node["number"]).then(|| to_pr_involvement(node))
            })
            .collect())
    }

    /// Open PRs matching `query` with what the merge queue judges them on, in
    /// one request. A token refused the checks still gets the rest, with each
    /// PR's checks marked unreadable rather than missing.
    pub async fn search_merge_candidates(
        &self,
        query: &str,
        limit: i64,
    ) -> Result<MergeCandidateSearch, ClientError> {
        let payload = self
            .graphql_payload(
                MERGE_CANDIDATE_SEARCH_QUERY,
                json!({ "q": query, "limit": limit }),
                None,
            )
            .await?;
        if let Some(refusal) = payload.refusal() {
            return Err(refusal.into());
        }
        let checks_refused = payload.errors.is_some();
        let search = &payload.data["search"];
        let candidates: Vec<MergeCandidate> = arr(&search["nodes"])
            .iter()
            .filter(|n| truthy(&n["number"]))
            .map(|n| to_merge_candidate(n, checks_refused))
            .collect();
        let truncated = i64_or(&search["issueCount"], 0) > candidates.len() as i64;
        Ok(MergeCandidateSearch {
            candidates,
            truncated,
        })
    }

    /// The merge rules on each branch and the open PR whose head it is, in one
    /// request, in the order asked. `None` for a branch that couldn't be read,
    /// which a token without access to a repo's rules gets.
    pub async fn base_branch_facts(
        &self,
        branches: &[BranchRef],
    ) -> Result<Vec<Option<BaseBranchFacts>>, ClientError> {
        if branches.is_empty() {
            return Ok(Vec::new());
        }
        let pairs = branches
            .iter()
            .enumerate()
            .flat_map(|(i, b)| {
                [
                    (format!("o{i}"), json!(b.owner)),
                    (format!("r{i}"), json!(b.repo)),
                    (format!("b{i}"), json!(format!("refs/heads/{}", b.branch))),
                ]
            })
            .collect::<Vec<_>>();
        let data = self
            .graphql(
                &build_base_branch_query(branches.len()),
                variables(pairs),
                GraphqlOptions {
                    allow_partial: true,
                    timeout: None,
                },
            )
            .await?;
        Ok(branches
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let node = &data[format!("b{i}")]["ref"];
                truthy(node).then(|| to_base_branch_facts(node, &b.branch))
            })
            .collect())
    }

    /// GitHub's merge verdict on each PR, in the order asked; `None` for one
    /// that didn't resolve. Asked in small batches, since GitHub works each
    /// verdict out as it answers.
    pub async fn merge_states(
        &self,
        refs: &[PrNumberRef],
    ) -> Result<Vec<Option<MergeState>>, ClientError> {
        let mut states = Vec::with_capacity(refs.len());
        for batch in refs.chunks(MERGE_STATE_BATCH) {
            let data = self
                .graphql(
                    &build_merge_state_query(batch.len()),
                    variables(number_ref_variables(batch)),
                    GraphqlOptions {
                        allow_partial: true,
                        timeout: None,
                    },
                )
                .await?;
            states.extend((0..batch.len()).map(|i| {
                let node = &data[format!("m{i}")]["pullRequest"];
                truthy(node).then(|| MergeState {
                    status: str_or(&node["mergeStateStatus"], "UNKNOWN").to_uppercase(),
                    head_sha: str_or(&node["headRefOid"], ""),
                    merge_queue: node["isMergeQueueEnabled"].as_bool(),
                })
            }));
        }
        Ok(states)
    }

    /// One PR's list-row summary, for a PR the user named directly rather than
    /// picked out of a search result.
    pub async fn pr_summary(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<PrSummary, ClientError> {
        let path = repo_path(owner, repo)?;
        self.graphql_first(
            async {
                let data = self
                    .graphql_strict(
                        PR_SUMMARY_QUERY,
                        json!({ "owner": owner, "repo": repo, "number": number }),
                    )
                    .await?;
                let pr = &data["repository"]["pullRequest"];
                if !truthy(pr) {
                    return Err(not_found(&format!("{owner}/{repo}#{number}")));
                }
                Ok(to_pr_summary(&rest_like_pr(pr)))
            },
            || async {
                Ok(to_pr_summary(
                    &self.api(&format!("{path}/pulls/{number}")).await?,
                ))
            },
        )
        .await
    }

    pub async fn pr_status(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<PrStatus, ClientError> {
        let path = repo_path(owner, repo)?;
        self.graphql_first(
            async {
                // A fine-grained token gets its check runs refused in place; the rest
                // of the status still stands, as in `pr_detail`.
                let payload = self
                    .graphql_payload(
                        PR_STATUS_QUERY,
                        json!({ "owner": owner, "repo": repo, "number": number }),
                        None,
                    )
                    .await?;
                if let Some(refusal) = payload.refusal() {
                    return Err(refusal.into());
                }
                let pr = &payload.data["repository"]["pullRequest"];
                if !truthy(pr) {
                    return Err(not_found(&format!("{owner}/{repo}#{number}")));
                }
                Ok(pr_status_from_node(pr))
            },
            || self.pr_status_via_rest(&path, number),
        )
        .await
    }

    /// A PR's head commit, base branch and state, from one REST read. For a
    /// caller that has to act on exactly the commit the PR holds now. A head
    /// that isn't a full commit SHA is an error rather than a guess.
    pub async fn pr_head(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<PrHead, ClientError> {
        let path = repo_path(owner, repo)?;
        let request_path = format!("{path}/pulls/{number}");
        let request = self
            .rest_request(
                Method::GET,
                format!("{}{request_path}", self.api_base()),
                JSON_MEDIA_TYPE,
            )
            .timeout(PR_HEAD_TIMEOUT);
        let response = self.rest_send(request).await?;
        if !response.ok() {
            return Err(self.error_from(&response, &request_path));
        }
        let pr = Self::parse_json(&response, &request_path)?;
        let head_sha = str_or(&pr["head"]["sha"], "");
        if !is_commit_sha(&head_sha) {
            return Err(not_found(&format!("{owner}/{repo}#{number}'s head commit")));
        }
        let base_sha = str_or(&pr["base"]["sha"], "");
        if !is_commit_sha(&base_sha) {
            return Err(not_found(&format!("{owner}/{repo}#{number}'s base commit")));
        }
        Ok(PrHead {
            head_sha,
            head_ref: format!("refs/pull/{number}/head"),
            base_sha,
            node_id: str_or(&pr["node_id"], ""),
            base_ref: str_or(&pr["base"]["ref"], ""),
            state: str_or(&pr["state"], "open"),
            merged: truthy(&pr["merged"]),
            title: str_or(&pr["title"], ""),
            body: str_or(&pr["body"], ""),
        })
    }

    async fn pr_status_via_rest(&self, path: &str, number: i64) -> Result<PrStatus, ClientError> {
        let pr = self.api(&format!("{path}/pulls/{number}")).await?;
        let commit = format!("{path}/commits/{}", str_or(&pr["head"]["sha"], ""));
        // CI reports through check runs (Actions and most apps) or the older
        // commit statuses (many external CI services), so both are read. The
        // statuses are the extra read: failing to get them (most often a
        // fine-grained token without "Commit statuses") keeps the check runs
        // rather than failing the whole status, which the poller would read as
        // a rate limit.
        let (checks, combined) = join(
            self.api(&format!("{commit}/check-runs")),
            self.api(&format!("{commit}/status?per_page=100")),
        )
        .await;
        let checks = checks?;
        let statuses = combined
            .map(|c| arr(&c["statuses"]).to_vec())
            .unwrap_or_default();
        Ok(PrStatus {
            state: str_or(&pr["state"], "open"),
            merged: truthy(&pr["merged"]),
            mergeable: pr["mergeable"].as_bool(),
            mergeable_state: str_or(&pr["mergeable_state"], "unknown"),
            head_sha: opt_str(&pr["head"]["sha"]),
            checks: sum_check_summaries(
                summarize_checks(arr(&checks["check_runs"])),
                summarize_commit_statuses(&statuses),
            ),
        })
    }

    /// The reviewers' collective verdict on a PR. Kept off `pr_status`, the
    /// cheap per-row call, so only the callers that need it pay for it.
    pub async fn pr_review_decision(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<ReviewDecision, ClientError> {
        let path = repo_path(owner, repo)?;
        self.graphql_first(
            async {
                let data = self
                    .graphql_strict(
                        PR_REVIEWS_QUERY,
                        json!({ "owner": owner, "repo": repo, "number": number }),
                    )
                    .await?;
                let pr = &data["repository"]["pullRequest"];
                if !truthy(pr) {
                    return Err(not_found(&format!("{owner}/{repo}#{number}")));
                }
                Ok(summarize_review_decision(&rest_like_reviews(pr)))
            },
            || async {
                let reviews = self
                    .api(&format!("{path}/pulls/{number}/reviews?per_page=100"))
                    .await?;
                Ok(summarize_review_decision(arr(&reviews)))
            },
        )
        .await
    }

    /// The most recent PR whose head branch is `branch` in the repo itself.
    pub async fn find_pr_by_branch(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<Option<PrSummary>, ClientError> {
        Ok(self
            .find_prs_by_branch(owner, repo, branch)
            .await?
            .into_iter()
            .next())
    }

    /// Every PR whose head branch is `branch` in the repo itself (not a fork's
    /// same-named branch), newest first, up to 20.
    pub async fn find_prs_by_branch(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<Vec<PrSummary>, ClientError> {
        let path = repo_path(owner, repo)?;
        self.graphql_first(
            async {
                let data = self
                    .graphql_strict(
                        PR_BY_BRANCH_QUERY,
                        json!({ "owner": owner, "repo": repo, "branch": branch }),
                    )
                    .await?;
                Ok(arr(&data["repository"]["pullRequests"]["nodes"])
                    .iter()
                    .filter(|node| same_owner(node, owner))
                    .map(|node| to_pr_summary(&rest_like_pr(node)))
                    .collect())
            },
            || async {
                let head = encode_uri_component(&format!("{owner}:{branch}"));
                let items = self
                    .api(&format!(
                        "{path}/pulls?head={head}&state=all&sort=created&direction=desc&per_page=20"
                    ))
                    .await?;
                Ok(arr(&items).iter().map(to_pr_summary).collect())
            },
        )
        .await
    }

    /// The PRs on each branch with their status and review verdict, newest
    /// first, for the workspace poller: one request for up to
    /// [`POLL_BATCH_SIZE`] branches. Empty where a branch has no PR. GraphQL
    /// only, with no REST fallback: a background read that runs out of GraphQL
    /// budget waits for it rather than spending the REST budget the PR pages need.
    pub async fn branch_pr_statuses(
        &self,
        refs: &[BranchRef],
    ) -> Result<Vec<BatchResult<Vec<PolledPr>>>, ClientError> {
        self.poll_batch(
            refs,
            build_branch_poll_query,
            |r, i| {
                vec![
                    (format!("o{i}"), json!(r.owner)),
                    (format!("r{i}"), json!(r.repo)),
                    (format!("b{i}"), json!(r.branch)),
                ]
            },
            |r, repo| {
                Ok(arr(&repo["pullRequests"]["nodes"])
                    .iter()
                    .filter(|node| same_owner(node, &r.owner))
                    .map(to_polled_pr)
                    .collect())
            },
        )
        .await
    }

    /// Known PRs' status and review verdicts, read by number in one request.
    /// Cheaper per PR than a branch read, but it can't find a PR it isn't given.
    pub async fn pr_statuses_by_number(
        &self,
        refs: &[PrNumberRef],
    ) -> Result<Vec<BatchResult<PolledPr>>, ClientError> {
        self.poll_batch(
            refs,
            build_number_poll_query,
            |r, i| {
                vec![
                    (format!("o{i}"), json!(r.owner)),
                    (format!("r{i}"), json!(r.repo)),
                    (format!("n{i}"), json!(r.number)),
                ]
            },
            |r, repo| {
                let pr = &repo["pullRequest"];
                if !truthy(pr) {
                    return match not_found(&format!("{}/{}#{}", r.owner, r.repo, r.number)) {
                        ClientError::Github(e) => Err(e),
                        _ => unreachable!("not_found is a GitHub error"),
                    };
                }
                Ok(to_polled_pr(pr))
            },
        )
        .await
    }

    /// Sends `refs` as one aliased query. An error naming one alias fails only
    /// that ref, so a deleted repo doesn't cost the rest of the batch. An error
    /// naming none (a spent rate limit, a bad token) fails them all.
    async fn poll_batch<R, T>(
        &self,
        refs: &[R],
        build: fn(usize) -> String,
        variables_for: impl Fn(&R, usize) -> Vec<(String, Value)>,
        read: impl Fn(&R, &Value) -> BatchResult<T>,
    ) -> Result<Vec<BatchResult<T>>, ClientError> {
        if refs.is_empty() {
            return Ok(Vec::new());
        }
        if refs.len() > POLL_BATCH_SIZE {
            return Err(ClientError::InvalidInput(format!(
                "a poll batch takes at most {POLL_BATCH_SIZE} refs, not {}",
                refs.len()
            )));
        }
        let vars = variables(
            refs.iter()
                .enumerate()
                .flat_map(|(i, r)| variables_for(r, i)),
        );
        let payload = self.graphql_payload(&build(refs.len()), vars, None).await?;
        let all_errors = payload.errors.clone().unwrap_or_default();
        let mut by_alias: HashMap<String, Vec<GraphqlErrorEntry>> = HashMap::new();
        let mut unattributed = Vec::new();
        for error in &all_errors {
            // A fine-grained token is refused the check runs in place; the rest of the PR stands.
            if error.is_refused_check() {
                continue;
            }
            match error.path().first().and_then(Value::as_str) {
                Some(alias) => by_alias
                    .entry(alias.to_string())
                    .or_default()
                    .push(error.clone()),
                None => unattributed.push(error.clone()),
            }
        }
        if !unattributed.is_empty() || !truthy(&payload.data) {
            let errors = if unattributed.is_empty() {
                &all_errors
            } else {
                &unattributed
            };
            return Err(github_error_from_graphql(errors).into());
        }
        Ok(refs
            .iter()
            .enumerate()
            .map(|(i, r)| match by_alias.get(&poll_alias(i)) {
                Some(failed) => Err(github_error_from_graphql(failed)),
                None => read(r, &payload.data[poll_alias(i)]),
            })
            .collect())
    }

    pub async fn pr_detail(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<PrDetail, ClientError> {
        let payload = self
            .graphql_payload(
                PR_DETAIL_QUERY,
                json!({ "owner": owner, "repo": repo, "number": number }),
                None,
            )
            .await?;
        // A fine-grained token can't be granted the Checks permission, so GitHub
        // refuses every CheckRun in the rollup. That costs the checks, not the PR.
        if let Some(refusal) = payload.refusal() {
            return Err(refusal.into());
        }
        let repository = &payload.data["repository"];
        let pr = &repository["pullRequest"];
        if !truthy(pr) {
            return Err(pr_not_found(owner, repo, number));
        }
        let mut detail = to_pr_detail(
            pr,
            Some(repository),
            payload.data["viewer"]["login"].as_str(),
        );
        let (more, truncated) = self
            .remaining_review_threads(owner, repo, number, &pr["reviewThreads"]["pageInfo"])
            .await;
        detail.review_threads.extend(more);
        if truncated {
            detail.review_threads_truncated = Some(true);
        }
        if payload.errors.is_some() {
            detail.checks_unavailable = Some(true);
        }
        Ok(detail)
    }

    /// The review threads past the detail query's first page. A page that fails
    /// to load ends the walk rather than the PR detail: the threads already read
    /// are worth showing, and the `true` says some are missing.
    async fn remaining_review_threads(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        page_info: &Value,
    ) -> (Vec<ReviewThread>, bool) {
        let mut threads = Vec::new();
        let mut page = page_info.clone();
        for _ in 0..MAX_REVIEW_THREAD_PAGES {
            if !truthy(&page["hasNextPage"]) || !truthy(&page["endCursor"]) {
                break;
            }
            let vars = json!({ "owner": owner, "repo": repo, "number": number, "after": page["endCursor"] });
            let data = match self.graphql_strict(REVIEW_THREADS_PAGE_QUERY, vars).await {
                Ok(data) => data,
                Err(e) => {
                    tracing::warn!(
                        "[github] review threads page for {owner}/{repo}#{number} failed: {e}"
                    );
                    return (threads, true);
                }
            };
            let connection = &data["repository"]["pullRequest"]["reviewThreads"];
            threads.extend(
                arr(&connection["nodes"])
                    .iter()
                    .filter(|n| !n.is_null())
                    .map(to_review_thread),
            );
            page = connection["pageInfo"].clone();
        }
        // Still more to read: the cap was reached, or GitHub gave no cursor to go on.
        (threads, truthy(&page["hasNextPage"]))
    }

    /// A file's full text at a commit, for showing the unchanged code around a
    /// hunk. Asked for as raw rather than JSON: the JSON form base64-encodes the
    /// body and refuses outright above 1 MB, while raw goes up to 100 MB.
    ///
    /// A missing path reads as empty: a file the PR adds has no content on the
    /// base side, which is an ordinary state, not an error.
    pub async fn file_content(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        git_ref: &str,
    ) -> Result<String, ClientError> {
        let encoded = encode_repo_path(path)?;
        let url = format!(
            "{}{}/contents/{encoded}?ref={}",
            self.api_base(),
            repo_path(owner, repo)?,
            encode_uri_component(git_ref)
        );
        let response = self
            .rest_send(self.rest_request(Method::GET, url, "application/vnd.github.raw"))
            .await?;
        if response.status == 404 {
            return Ok(String::new());
        }
        if !response.ok() {
            return Err(self.error_from(&response, &format!("contents {path}")));
        }
        Ok(response.text())
    }

    /// Entries directly under a directory at a commit. A path that is a file,
    /// or absent, has no entries.
    pub async fn list_dir(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        git_ref: &str,
    ) -> Result<Vec<DirEntry>, ClientError> {
        // The repository root is the empty path, and takes no trailing slash.
        let encoded = encode_repo_path(path)?;
        let suffix = if encoded.is_empty() {
            String::new()
        } else {
            format!("/{encoded}")
        };
        let url = format!(
            "{}{}/contents{suffix}?ref={}",
            self.api_base(),
            repo_path(owner, repo)?,
            encode_uri_component(git_ref)
        );
        let response = self
            .rest_send(self.rest_request(Method::GET, url, JSON_MEDIA_TYPE))
            .await?;
        if response.status == 404 {
            return Ok(Vec::new());
        }
        if !response.ok() {
            return Err(self.error_from(&response, &format!("contents {path}")));
        }
        // The contents endpoint returns an object for a file and an array for a
        // directory; only the latter is a listing.
        let body = Self::parse_json(&response, "contents")?;
        Ok(arr(&body)
            .iter()
            .map(|entry| DirEntry {
                path: str_or(&entry["path"], ""),
                kind: str_or(&entry["type"], ""),
            })
            .collect())
    }

    /// Repo-scoped code search, with the matching fragments so a caller can
    /// judge a hit without fetching the whole file.
    ///
    /// GitHub only indexes a repository's default branch, so results describe
    /// the base of a pull request rather than its head: a symbol the PR itself
    /// introduces won't be found.
    pub async fn search_code(
        &self,
        owner: &str,
        repo: &str,
        query: &str,
        limit: i64,
    ) -> Result<Vec<CodeHit>, ClientError> {
        let q = encode_uri_component(&format!("{query} repo:{owner}/{repo}"));
        let url = format!("{}/search/code?q={q}&per_page={limit}", self.api_base());
        let response = self
            .rest_send(self.rest_request(
                Method::GET,
                url,
                "application/vnd.github.text-match+json",
            ))
            .await?;
        if !response.ok() {
            return Err(self.error_from(&response, "code search"));
        }
        let body = Self::parse_json(&response, "code search")?;
        Ok(arr(&body["items"])
            .iter()
            .map(|item| CodeHit {
                path: str_or(&item["path"], ""),
                fragments: arr(&item["text_matches"])
                    .iter()
                    .filter_map(|m| {
                        m["fragment"]
                            .as_str()
                            .filter(|f| !f.is_empty())
                            .map(str::to_string)
                    })
                    .collect(),
            })
            .collect())
    }

    /// The stack a pull request sits in, bottom first.
    ///
    /// GitHub's stacked pull requests are a `gh stack` CLI feature with no API
    /// of their own, so the stack is rebuilt from what the API does expose: a
    /// stacked PR is one whose base branch is another PR's head branch. Walking
    /// that both ways needs no local clone, and finds hand-built stacks too.
    ///
    /// The walk is linear: where several open PRs target the same branch, the
    /// oldest is followed. A fork in the chain is two pieces of unrelated work
    /// sharing a base, not a layer of this stack.
    pub async fn pr_stack(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<PrStack, ClientError> {
        let seed = self
            .graphql_strict(
                STACK_SEED_QUERY,
                json!({ "owner": owner, "repo": repo, "number": number }),
            )
            .await?;
        let pr = seed["repository"]["pullRequest"].clone();
        if !truthy(&pr) {
            return Err(pr_not_found(owner, repo, number));
        }
        let trunk = seed["repository"]["defaultBranchRef"]["name"]
            .as_str()
            .or_else(|| pr["baseRefName"].as_str())
            .unwrap_or("")
            .to_string();

        // A PR reached twice is a cycle (GitHub permits two PRs to target each
        // other's head branch); dropping the repeat ends the walk on that side.
        let mut seen: HashSet<i64> = HashSet::from([i64_or(&pr["number"], 0)]);

        let mut below: Vec<Value> = Vec::new();
        let mut cursor = pr.clone();
        while below.len() < STACK_MAX_DEPTH {
            let Some(base) = cursor["baseRefName"]
                .as_str()
                .filter(|b| !b.is_empty() && *b != trunk)
            else {
                break;
            };
            let Some(next) = self
                .stack_step(owner, repo, STACK_DOWN_QUERY, base, &mut seen)
                .await?
            else {
                break;
            };
            below.insert(0, next.clone());
            cursor = next;
        }

        // A fork PR's head branch lives in the fork, so this repo's PRs based on a
        // branch of that name (often main) aren't layers above it.
        let mut above: Vec<Value> = Vec::new();
        let mut cursor = pr.clone();
        while !truthy(&pr["isCrossRepository"]) && above.len() < STACK_MAX_DEPTH {
            let head = cursor["headRefName"].as_str().unwrap_or("").to_string();
            let Some(next) = self
                .stack_step(owner, repo, STACK_UP_QUERY, &head, &mut seen)
                .await?
            else {
                break;
            };
            above.push(next.clone());
            cursor = next;
        }

        let truncated = below.len() >= STACK_MAX_DEPTH || above.len() >= STACK_MAX_DEPTH;
        let current = below.len();
        let mut nodes: Vec<Value> = below;
        nodes.push(pr);
        nodes.extend(above);
        self.attach_layer_checks(owner, repo, &mut nodes, current)
            .await?;
        let mut entries: Vec<StackEntry> = nodes
            .iter()
            .map(|node| {
                let layer = i64_or(&node["number"], 0);
                let pr_ref = PrRef::Github {
                    owner: owner.to_string(),
                    repo: repo.to_string(),
                    number: layer,
                };
                to_stack_entry(node, pr_ref, layer == number)
            })
            .collect();
        self.mark_behind_layers(owner, repo, &trunk, &mut entries)
            .await;

        Ok(PrStack {
            trunk,
            entries,
            stack_number: None,
            truncated,
        })
    }

    /// One step of the stack walk: the layer on `branch`, unless it was seen.
    async fn stack_step(
        &self,
        owner: &str,
        repo: &str,
        query: &str,
        branch: &str,
        seen: &mut HashSet<i64>,
    ) -> Result<Option<Value>, ClientError> {
        let data = self
            .graphql_strict(
                query,
                json!({ "owner": owner, "repo": repo, "branch": branch }),
            )
            .await?;
        // A branch name matches fork PRs too, so anyone could otherwise slot a
        // PR of theirs into the stack. A real layer's branch is in this repo.
        let Some(node) = arr(&data["repository"]["pullRequests"]["nodes"])
            .iter()
            .find(|n| truthy(n) && !truthy(&n["isCrossRepository"]))
        else {
            return Ok(None);
        };
        if !truthy(&node["number"]) || !seen.insert(i64_or(&node["number"], 0)) {
            return Ok(None);
        }
        Ok(Some(node.clone()))
    }

    /// Fills in the checks the walk's steps left out, on every layer but the
    /// seed (which the seed query read with its checks), in one request.
    async fn attach_layer_checks(
        &self,
        owner: &str,
        repo: &str,
        nodes: &mut [Value],
        seed: usize,
    ) -> Result<(), ClientError> {
        let layers: Vec<usize> = (0..nodes.len()).filter(|i| *i != seed).collect();
        if layers.is_empty() {
            return Ok(());
        }
        let mut pairs = vec![
            ("owner".to_string(), json!(owner)),
            ("repo".to_string(), json!(repo)),
        ];
        pairs.extend(
            layers
                .iter()
                .enumerate()
                .map(|(k, &i)| (format!("n{k}"), nodes[i]["number"].clone())),
        );
        let data = self
            .graphql_strict(&build_layer_checks_query(layers.len()), variables(pairs))
            .await?;
        for (k, &i) in layers.iter().enumerate() {
            nodes[i]["commits"] = data["repository"][format!("k{k}")]["commits"].clone();
        }
        Ok(())
    }

    /// Sets `needs_update` on every layer that no longer contains the tip of the
    /// branch beneath it, in one batched request.
    ///
    /// A merged layer is skipped: its branch is usually deleted, and restacking
    /// something already landed means nothing. A failure leaves whatever
    /// `mergeStateStatus` said standing, since a stack that can't answer this is
    /// still worth showing.
    async fn mark_behind_layers(
        &self,
        owner: &str,
        repo: &str,
        trunk: &str,
        entries: &mut [StackEntry],
    ) {
        let pairs: Vec<(usize, String)> = (0..entries.len())
            .filter_map(|i| {
                let below = if i == 0 {
                    trunk
                } else {
                    entries[i - 1].head_ref.as_str()
                };
                let entry = &entries[i];
                (!entry.merged && !below.is_empty() && !entry.head_ref.is_empty())
                    .then(|| (i, below.to_string()))
            })
            .collect();
        if pairs.is_empty() {
            return;
        }
        let mut vars = vec![
            ("owner".to_string(), json!(owner)),
            ("repo".to_string(), json!(repo)),
        ];
        for (k, (i, below)) in pairs.iter().enumerate() {
            vars.push((format!("b{k}"), json!(format!("refs/heads/{below}"))));
            vars.push((format!("h{k}"), json!(entries[*i].head_ref)));
        }
        // One deleted or renamed branch nulls its own field; the rest of the
        // stack still gets a real answer.
        let options = GraphqlOptions {
            allow_partial: true,
            timeout: None,
        };
        match self
            .graphql(&build_behind_query(pairs.len()), variables(vars), options)
            .await
        {
            Ok(data) => {
                for (k, (i, _)) in pairs.iter().enumerate() {
                    let behind_by = &data["repository"][format!("c{k}")]["compare"]["behindBy"];
                    if behind_by.as_f64().is_some_and(|n| n > 0.0) {
                        entries[*i].needs_update = true;
                    }
                }
            }
            Err(e) => tracing::error!("[github] could not compare stack layers: {e}"),
        }
    }

    /// The issues a PR says it closes ("Fixes #12"), as GitHub links them.
    pub async fn pr_closing_issues(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<Vec<PrNumberRef>, ClientError> {
        let data = self
            .graphql_strict(
                PR_CLOSING_ISSUES_QUERY,
                json!({ "owner": owner, "repo": repo, "number": number }),
            )
            .await?;
        Ok(
            arr(&data["repository"]["pullRequest"]["closingIssuesReferences"]["nodes"])
                .iter()
                .filter_map(|node| {
                    let name = node["repository"]["nameWithOwner"].as_str().unwrap_or("");
                    let mut parts = name.split('/');
                    let (issue_owner, issue_repo) =
                        (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                    (!issue_owner.is_empty()
                        && !issue_repo.is_empty()
                        && node["number"].is_number())
                    .then(|| PrNumberRef {
                        owner: issue_owner.to_string(),
                        repo: issue_repo.to_string(),
                        number: i64_or(&node["number"], 0),
                    })
                })
                .collect(),
        )
    }

    /// The check runs on a commit, with the output each posted.
    pub async fn commit_check_runs(
        &self,
        owner: &str,
        repo: &str,
        sha: &str,
    ) -> Result<Vec<CheckRunOutput>, ClientError> {
        let data = self
            .api(&format!(
                "{}/commits/{}/check-runs?per_page=100",
                repo_path(owner, repo)?,
                encode_uri_component(sha)
            ))
            .await?;
        Ok(arr(&data["check_runs"])
            .iter()
            .map(|run| CheckRunOutput {
                id: number_or_zero(&run["id"]),
                name: str_or(&run["name"], "check"),
                title: opt_str(&run["output"]["title"]),
                summary: opt_str(&run["output"]["summary"]),
                annotations_count: number_or_zero(&run["output"]["annotations_count"]),
            })
            .collect())
    }

    /// A check run's line annotations: one page of 50, enough to point at what
    /// broke. The rest of a run with more is counted as not shown.
    pub async fn check_run_annotations(
        &self,
        owner: &str,
        repo: &str,
        check_run_id: i64,
    ) -> Result<Vec<CheckAnnotation>, ClientError> {
        let data = self
            .api(&format!(
                "{}/check-runs/{check_run_id}/annotations?per_page=50",
                repo_path(owner, repo)?
            ))
            .await?;
        Ok(arr(&data)
            .iter()
            .map(|a| CheckAnnotation {
                path: str_or(&a["path"], ""),
                line: a["start_line"].as_i64(),
                level: match a["annotation_level"].as_str() {
                    Some("failure") => AnnotationLevel::Failure,
                    Some("warning") => AnnotationLevel::Warning,
                    _ => AnnotationLevel::Notice,
                },
                title: opt_str(&a["title"]),
                message: str_or(&a["message"], ""),
            })
            .collect())
    }

    /// A GitHub Actions job with its steps. A check run made by Actions has
    /// the same id as its job; any other app's check run answers 404 here.
    pub async fn actions_job(
        &self,
        owner: &str,
        repo: &str,
        job_id: i64,
    ) -> Result<ActionsJob, ClientError> {
        let data = self
            .api(&format!(
                "{}/actions/jobs/{job_id}",
                repo_path(owner, repo)?
            ))
            .await?;
        Ok(ActionsJob {
            id: number_or_zero(&data["id"]),
            name: str_or(&data["name"], "job"),
            conclusion: opt_str(&data["conclusion"]),
            html_url: opt_str(&data["html_url"]),
            steps: arr(&data["steps"])
                .iter()
                .map(|step| ActionsStep {
                    number: number_or_zero(&step["number"]),
                    name: str_or(&step["name"], "step"),
                    conclusion: opt_str(&step["conclusion"]),
                    started_at: opt_str(&step["started_at"]),
                    completed_at: opt_str(&step["completed_at"]),
                })
                .collect(),
        })
    }

    /// A GitHub Actions job's whole log, as plain text. GitHub answers with a
    /// redirect to a signed link on its log storage, which is fetched without
    /// the token, and only on a host GitHub keeps its logs on.
    pub async fn actions_job_log(
        &self,
        owner: &str,
        repo: &str,
        job_id: i64,
    ) -> Result<String, ClientError> {
        let path = format!("{}/actions/jobs/{job_id}/logs", repo_path(owner, repo)?);
        let request = self.rest_request(
            Method::GET,
            format!("{}{path}", self.api_base()),
            JSON_MEDIA_TYPE,
        );
        let response = self.rest_send(request).await?;
        // A local stand-in for GitHub (a test's or the demo's) may answer with
        // the log itself rather than a redirect.
        if response.ok() {
            return Ok(response.text());
        }
        if !(300..400).contains(&response.status) {
            return Err(self.error_from(&response, &path));
        }
        let location = response
            .headers
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                ClientError::Other(format!("GitHub redirected {path} without saying where"))
            })?;
        let url = log_download_url(location)?;
        let download = HttpRequest::new(Method::GET, url).timeout(DOWNLOAD_TIMEOUT);
        let response = self.config.0.download.send(download).await.map_err(|e| {
            ClientError::Other(format!("Couldn't download the job's log: {}", e.message))
        })?;
        if !response.ok() {
            return Err(ClientError::Other(format!(
                "GitHub's log storage answered {} for the job's log",
                response.status
            )));
        }
        Ok(response.text())
    }

    /// Open code-scanning alerts found on the PR. Scanners analyse a PR at its
    /// merge ref, so that is the ref asked about.
    pub async fn pr_code_scanning_alerts(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<Vec<ScanAlert>, ClientError> {
        let data = self
            .api(&format!(
                "{}/code-scanning/alerts?ref={}&state=open&per_page=100",
                repo_path(owner, repo)?,
                encode_uri_component(&format!("refs/pull/{number}/merge"))
            ))
            .await?;
        Ok(arr(&data)
            .iter()
            .map(|a| {
                let instance = &a["most_recent_instance"];
                let location = &instance["location"];
                ScanAlert {
                    tool: str_or(&a["tool"]["name"], "code scanning"),
                    rule: str_or(&a["rule"]["id"], ""),
                    severity: a["rule"]["security_severity_level"]
                        .as_str()
                        .or_else(|| a["rule"]["severity"].as_str())
                        .unwrap_or("")
                        .to_string(),
                    description: str_or(&a["rule"]["description"], ""),
                    path: opt_str(&location["path"]),
                    line: location["start_line"].as_i64(),
                    message: str_or(&instance["message"]["text"], ""),
                    url: opt_str(&a["html_url"]),
                }
            })
            .collect())
    }

    /// The changed files together with the commit they were read at, so a merge
    /// can be pinned to the diff the reviewer saw. The file list doesn't name its
    /// commit, so the head is read before it and again after, one request at a
    /// time: a head read that overlapped the list could see a push the list
    /// missed. When the two reads differ a push landed mid-read, and `head_sha`
    /// is `None`.
    pub async fn pr_files_at_head(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<PrFilesAtHead, ClientError> {
        let path = format!("{}/pulls/{number}", repo_path(owner, repo)?);
        let read_head = || async {
            let pr = self.api(&path).await?;
            Ok::<_, ClientError>((opt_str(&pr["head"]["sha"]), pr["changed_files"].as_i64()))
        };
        let (before_sha, changed_files) = read_head().await?;
        let listed = self.all_pr_files(owner, repo, number).await?;
        let (after_sha, _) = read_head().await?;
        // A full last page alone can't tell a PR of exactly 3,000 files from a cut-off list.
        let incomplete = match changed_files {
            Some(count) => (listed.files.len() as i64) < count,
            None => listed.incomplete,
        };
        Ok(PrFilesAtHead {
            head_sha: before_sha.filter(|sha| !sha.is_empty() && Some(sha) == after_sha.as_ref()),
            files: listed.files,
            incomplete,
        })
    }

    /// Marks a draft pull request ready for review.
    pub async fn mark_ready(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<(), ClientError> {
        let id = self.resolve_pr_node_id(owner, repo, number).await?;
        self.graphql_strict(MARK_READY_MUTATION, json!({ "id": id }))
            .await
            .map(|_| ())
    }

    /// Merges the pull request now with the chosen strategy. GitHub refuses a
    /// method the repo disallows, a PR that isn't mergeable, and a branch that
    /// has moved past `expected_head_sha`, so a push landing after the review
    /// can't merge unreviewed.
    pub async fn merge_pull_request(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        method: MergeMethod,
        expected_head_sha: &str,
    ) -> Result<(), ClientError> {
        let id = self.resolve_pr_node_id(owner, repo, number).await?;
        self.graphql_strict(
            MERGE_MUTATION,
            json!({ "id": id, "method": method, "head": expected_head_sha }),
        )
        .await
        .map(|_| ())
    }

    /// Arms auto-merge: GitHub merges the PR once its branch protections pass.
    /// `expected_head_sha` pins the commit as it does for `merge_pull_request`.
    pub async fn enable_auto_merge(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        method: MergeMethod,
        expected_head_sha: &str,
    ) -> Result<(), ClientError> {
        let id = self.resolve_pr_node_id(owner, repo, number).await?;
        self.graphql_strict(
            ENABLE_AUTO_MERGE_MUTATION,
            json!({ "id": id, "method": method, "head": expected_head_sha }),
        )
        .await
        .map(|_| ())
    }

    /// Cancels a pending auto-merge so the PR won't merge on its own.
    pub async fn disable_auto_merge(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<(), ClientError> {
        let id = self.resolve_pr_node_id(owner, repo, number).await?;
        self.graphql_strict(DISABLE_AUTO_MERGE_MUTATION, json!({ "id": id }))
            .await
            .map(|_| ())
    }

    /// Closes the pull request without merging. A non-blank `comment` is
    /// posted first, so a comment GitHub refuses leaves the PR open. A close
    /// that fails after the comment posted leaves the comment in place.
    /// (`close_pull_request` is the factory's variant, which always comments.)
    pub async fn close_pull_request_with_optional_comment(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        comment: Option<&str>,
    ) -> Result<(), ClientError> {
        let id = self.resolve_pr_node_id(owner, repo, number).await?;
        if let Some(body) = comment.filter(|body| !body.trim().is_empty()) {
            self.graphql_strict(ADD_COMMENT_MUTATION, json!({ "id": id, "body": body }))
                .await?;
        }
        self.graphql_strict(CLOSE_PR_MUTATION, json!({ "id": id }))
            .await
            .map(|_| ())
    }

    /// GitHub keys PR mutations by node id, not number.
    async fn resolve_pr_node_id(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<String, ClientError> {
        let data = self
            .graphql_strict(
                RESOLVE_PR_NODE_ID_QUERY,
                json!({ "owner": owner, "repo": repo, "number": number }),
            )
            .await?;
        data["repository"]["pullRequest"]["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .ok_or_else(|| pr_not_found(owner, repo, number))
    }

    /// Paths of changed files the viewer has marked viewed. The REST files
    /// endpoint doesn't carry `viewerViewedState`, so this pages through GraphQL.
    pub async fn list_viewed_files(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<Vec<String>, ClientError> {
        let mut viewed = Vec::new();
        let mut cursor = Value::Null;
        loop {
            let data = self
                .graphql_strict(
                    VIEWED_FILES_QUERY,
                    json!({ "owner": owner, "repo": repo, "number": number, "cursor": cursor }),
                )
                .await?;
            let page = &data["repository"]["pullRequest"]["files"];
            for node in arr(&page["nodes"]) {
                if node["viewerViewedState"].as_str() == Some("VIEWED") {
                    viewed.push(str_or(&node["path"], ""));
                }
            }
            cursor = if truthy(&page["pageInfo"]["hasNextPage"]) {
                page["pageInfo"]["endCursor"].clone()
            } else {
                Value::Null
            };
            if !truthy(&cursor) {
                return Ok(viewed);
            }
        }
    }

    /// Sets or clears the viewer's "viewed" flag on one PR file.
    pub async fn set_file_viewed(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        path: &str,
        viewed: bool,
    ) -> Result<(), ClientError> {
        let id = self.resolve_pr_node_id(owner, repo, number).await?;
        let mutation = if viewed {
            MARK_FILE_VIEWED_MUTATION
        } else {
            UNMARK_FILE_VIEWED_MUTATION
        };
        self.graphql_strict(mutation, json!({ "id": id, "path": path }))
            .await
            .map(|_| ())
    }

    async fn post_review(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        body: &Value,
    ) -> Result<Value, ClientError> {
        let url = format!(
            "{}{}/pulls/{number}/reviews",
            self.api_base(),
            repo_path(owner, repo)?
        );
        let request = self
            .rest_request(Method::POST, url, JSON_MEDIA_TYPE)
            .header("content-type", "application/json")
            .body(serde_json::to_vec(body).expect("serializes"));
        let response = self.rest_send(request).await?;
        if !response.ok() {
            return Err(self.error_from(&response, "submit review"));
        }
        // The review is already posted, so an unreadable reply must not turn this into a failure.
        Ok(serde_json::from_slice(&response.body).unwrap_or(Value::Null))
    }

    /// Submits a PR review. The body is optional: GitHub allows a bodyless
    /// approval but requires text on a request for changes, which the caller
    /// enforces. `viewed_head` is the commit the reviewer was looking at;
    /// without it GitHub puts the review on the newest one. A refused commit is
    /// an error, never a review of another one.
    pub async fn submit_review(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        event: ReviewEvent,
        body: Option<&str>,
        viewed_head: Option<&str>,
    ) -> Result<SubmittedReview, ClientError> {
        let mut fields = json!({ "event": event, "body": body.unwrap_or("") });
        if let Some(head) = viewed_head {
            fields["commit_id"] = json!(head);
        }
        let review = match self.post_review(owner, repo, number, &fields).await {
            Err(ClientError::Github(error))
                if viewed_head.is_some() && is_unknown_commit(&error) =>
            {
                return Err(GithubError::new(
                    error.status,
                    error.reason,
                    "The commit you were viewing is no longer part of the pull request, likely after a force-push. Reload to review its current head.",
                    "submit review",
                )
                .with_details(error.details)
                .into());
            }
            result => result?,
        };
        let node_id = opt_str(&review["node_id"]);
        if node_id.is_none() {
            tracing::warn!("[github] submitted review reply had no node_id");
        }
        Ok(SubmittedReview {
            node_id,
            commit_id: opt_str(&review["commit_id"]),
        })
    }

    /// Posts one non-blocking review (COMMENT) holding several line comments, so
    /// the author gets one notification and the comments post together or not at
    /// all. Every line has to be inside the diff at `commit_id`: GitHub refuses
    /// the whole review otherwise. Returns the review's node id when GitHub says.
    pub async fn submit_comment_review(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        input: &CommentReview,
    ) -> Result<Option<String>, ClientError> {
        let comments: Vec<Value> = input
            .comments
            .iter()
            .map(|c| json!({ "path": c.path, "line": c.line, "side": "RIGHT", "body": c.body }))
            .collect();
        let review = self
            .post_review(
                owner,
                repo,
                number,
                &json!({ "event": "COMMENT", "commit_id": input.commit_id, "body": input.body, "comments": comments }),
            )
            .await?;
        Ok(opt_str(&review["node_id"]))
    }

    /// The viewer's submitted reviews on one PR and the commit each was made on,
    /// newest last. Drafts (`PENDING`) are left out: nobody has seen them.
    pub async fn viewer_reviews(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<Vec<ViewerReview>, ClientError> {
        let login = self.viewer().await?.login;
        let data = self
            .graphql_strict(
                VIEWER_REVIEWS_QUERY,
                json!({ "owner": owner, "repo": repo, "number": number, "viewer": login }),
            )
            .await?;
        Ok(arr(&data["repository"]["pullRequest"]["reviews"]["nodes"])
            .iter()
            .filter_map(|node| {
                let head_sha = node["commit"]["oid"].as_str().filter(|s| !s.is_empty())?;
                let submitted_at = node["submittedAt"].as_str().filter(|s| !s.is_empty())?;
                (node["state"].as_str() != Some("PENDING")).then(|| ViewerReview {
                    head_sha: head_sha.to_string(),
                    merge_base_sha: None,
                    submitted_at: submitted_at.to_string(),
                })
            })
            .collect())
    }

    /// How far `head` has moved on from `sha`, by GitHub's compare. A 404 means
    /// GitHub no longer has `sha` (or never did); "diverged" means `head` doesn't
    /// contain it, which is what a force-push leaves behind.
    pub async fn commits_since(
        &self,
        owner: &str,
        repo: &str,
        sha: &str,
        head: &str,
    ) -> Result<CommitsSince, ClientError> {
        let url = format!(
            "{}{}/compare/{sha}...{head}?per_page=1",
            self.api_base(),
            repo_path(owner, repo)?
        );
        let response = self
            .rest_send(self.rest_request(Method::GET, url, JSON_MEDIA_TYPE))
            .await?;
        if response.status == 404 {
            return Ok(CommitsSince {
                exists: false,
                commits: None,
                rewritten: true,
            });
        }
        if !response.ok() {
            return Err(self.error_from(&response, "compare commits"));
        }
        let body = Self::parse_json(&response, "compare commits")?;
        Ok(CommitsSince {
            exists: true,
            commits: body["ahead_by"].as_i64(),
            rewritten: matches!(body["status"].as_str(), Some("diverged" | "behind")),
        })
    }

    /// Merged PRs titled "Revert ..." since `since`, with their body for the
    /// reference to the original.
    pub async fn merged_revert_prs(
        &self,
        owner: &str,
        repo: &str,
        since: DateTime<Utc>,
    ) -> Result<Vec<RevertPr>, ClientError> {
        let day = since.format("%Y-%m-%d");
        let query = format!("repo:{owner}/{repo} is:pr is:merged in:title Revert merged:>={day}");
        Ok(self
            .search_items(&query)
            .await?
            .iter()
            .filter_map(|item| {
                let merged_at = item["pull_request"]["merged_at"]
                    .as_str()
                    .filter(|s| !s.is_empty())?;
                let merged = DateTime::parse_from_rfc3339(merged_at).ok()?;
                (merged >= since).then(|| RevertPr {
                    number: i64_or(&item["number"], 0),
                    title: js_string(&item["title"]).unwrap_or_default(),
                    body: js_string(&item["body"]).unwrap_or_default(),
                    url: js_string(&item["html_url"]).unwrap_or_default(),
                    merged_at: merged_at.to_string(),
                })
            })
            .collect())
    }

    /// Commits on `branch` since `since`, for the ones whose message says they revert another.
    pub async fn recent_commits(
        &self,
        owner: &str,
        repo: &str,
        branch: &str,
        since: DateTime<Utc>,
    ) -> Result<Vec<BranchCommit>, ClientError> {
        let items = self
            .api(&format!(
                "{}/commits?sha={}&since={}&per_page=100",
                repo_path(owner, repo)?,
                encode_uri_component(branch),
                encode_uri_component(&iso(&since))
            ))
            .await?;
        Ok(arr(&items)
            .iter()
            .map(|item| BranchCommit {
                sha: js_string(&item["sha"]).unwrap_or_default(),
                message: js_string(&item["commit"]["message"]).unwrap_or_default(),
                url: js_string(&item["html_url"]).unwrap_or_default(),
            })
            .collect())
    }

    /// Numbers of the PRs that contain `sha`.
    pub async fn pr_numbers_for_commit(
        &self,
        owner: &str,
        repo: &str,
        sha: &str,
    ) -> Result<Vec<i64>, ClientError> {
        let items = self
            .api(&format!("{}/commits/{sha}/pulls", repo_path(owner, repo)?))
            .await?;
        Ok(arr(&items)
            .iter()
            .filter_map(|item| item["number"].as_i64())
            .collect())
    }

    pub async fn commit_message(
        &self,
        owner: &str,
        repo: &str,
        sha: &str,
    ) -> Result<String, ClientError> {
        let data = self
            .api(&format!("{}/commits/{sha}", repo_path(owner, repo)?))
            .await?;
        Ok(str_or(&data["commit"]["message"], ""))
    }

    pub async fn default_branch(&self, owner: &str, repo: &str) -> Result<String, ClientError> {
        let data = self.api(&repo_path(owner, repo)?).await?;
        Ok(str_or(&data["default_branch"], "main"))
    }

    /// Whether the repo is private, or `None` when GitHub's answer doesn't say.
    pub async fn repo_is_private(
        &self,
        owner: &str,
        repo: &str,
    ) -> Result<Option<bool>, ClientError> {
        let data = self.api(&repo_path(owner, repo)?).await?;
        Ok(data["private"].as_bool())
    }

    /// One page of open issues, oldest first, with who opened and changed
    /// each, for a factory feeder. Only issues carrying every label in
    /// `labels` come back. GraphQL only: REST has no record of body edits,
    /// and a feeder that can't read one must not guess.
    pub async fn feed_candidates(
        &self,
        owner: &str,
        repo: &str,
        labels: &[String],
        cursor: Option<&str>,
    ) -> Result<FeedPage, ClientError> {
        repo_path(owner, repo)?;
        let wanted = (!labels.is_empty()).then_some(labels);
        let data = self
            .graphql_strict(
                FEED_CANDIDATES_QUERY,
                json!({ "owner": owner, "repo": repo, "labels": wanted, "cursor": cursor }),
            )
            .await?;
        let issues = &data["repository"]["issues"];
        if !truthy(&data["repository"]) {
            return Err(not_found(&format!("{owner}/{repo}")));
        }
        let candidates = arr(&issues["nodes"])
            .iter()
            .map(feed_candidate)
            // GraphQL matches any listed label; the feeder wants every one. An
            // issue with more labels than were read is kept for the feeder to
            // refuse, rather than dropped unseen.
            .filter(|c| !c.labels_complete || has_every_label(&c.labels, labels))
            .collect();
        let next = issues["pageInfo"]["hasNextPage"]
            .as_bool()
            .unwrap_or(false)
            .then(|| opt_str(&issues["pageInfo"]["endCursor"]))
            .flatten();
        Ok(FeedPage {
            candidates,
            next,
            repo_database_id: data["repository"]["databaseId"].as_i64(),
        })
    }

    /// GitHub's id for a repo, which a rename doesn't change.
    pub async fn repo_database_id(
        &self,
        owner: &str,
        repo: &str,
    ) -> Result<Option<i64>, ClientError> {
        let data = self.api(&repo_path(owner, repo)?).await?;
        Ok(data["id"].as_i64())
    }

    /// The newest issues `creator` opened on the repo, newest first, open or
    /// closed. Pull requests are left out.
    pub async fn recent_issues_by(
        &self,
        owner: &str,
        repo: &str,
        creator: &str,
    ) -> Result<Vec<RecentIssue>, ClientError> {
        let path = format!(
            "{}/issues?state=all&sort=created&direction=desc&per_page=30&creator={}",
            repo_path(owner, repo)?,
            encode_uri_component(creator)
        );
        let data = self.api(&path).await?;
        Ok(arr(&data)
            .iter()
            .filter(|i| i["pull_request"].is_null())
            .map(|i| RecentIssue {
                number: i64_or(&i["number"], 0),
                title: str_or(&i["title"], ""),
                created_at: str_or(&i["created_at"], ""),
            })
            .collect())
    }

    /// A GitHub login's numeric user id.
    pub async fn user_id(&self, login: &str) -> Result<u64, ClientError> {
        let valid = !login.is_empty()
            && login.len() <= 39
            && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !valid {
            return Err(ClientError::Other(format!(
                "\"{login}\" isn't a GitHub login"
            )));
        }
        let user = self.api(&format!("/users/{login}")).await?;
        user["id"]
            .as_u64()
            .filter(|id| *id > 0)
            .ok_or_else(|| not_found(login))
    }

    /// The reviews the viewer submitted between `from` and `to`, wherever they
    /// submitted them. GitHub caps one contributions window at a year.
    pub async fn review_contributions(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<ReviewContributions, ClientError> {
        let mut contributions = Vec::new();
        let mut restricted_count = 0;
        let mut after = Value::Null;
        let options = GraphqlOptions {
            allow_partial: false,
            timeout: Some(CONTRIBUTIONS_TIMEOUT),
        };
        for _ in 0..MAX_CONTRIBUTION_PAGES {
            let data = self
                .graphql(
                    REVIEW_CONTRIBUTIONS_QUERY,
                    json!({ "from": iso(&from), "to": iso(&to), "after": after }),
                    options,
                )
                .await?;
            let collection = &data["viewer"]["contributionsCollection"];
            restricted_count = i64_or(&collection["restrictedContributionsCount"], 0);
            let connection = &collection["pullRequestReviewContributions"];
            contributions.extend(
                arr(&connection["nodes"])
                    .iter()
                    .filter_map(to_review_contribution),
            );
            let page_info = &connection["pageInfo"];
            if !truthy(&page_info["hasNextPage"]) || !truthy(&page_info["endCursor"]) {
                return Ok(ReviewContributions {
                    contributions,
                    truncated: false,
                    restricted_count,
                });
            }
            after = page_info["endCursor"].clone();
        }
        Ok(ReviewContributions {
            contributions,
            truncated: true,
            restricted_count,
        })
    }

    /// Posts a review comment on one line or a range. GitHub anchors review
    /// comments to a commit: `viewed_head`, the head the reviewer was looking
    /// at, so the line numbers mean what they saw, or else the PR's current
    /// head, read first.
    ///
    /// GitHub only takes a line comment on a line inside the diff's hunks. When
    /// it refuses the line for that reason, the comment goes on the file
    /// instead, opening with the lines it was meant for, and `placement` says so.
    pub async fn post_comment(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        input: &NewComment,
        viewed_head: Option<&str>,
    ) -> Result<PostedComment, ClientError> {
        let path = repo_path(owner, repo)?;
        let commit_id = match viewed_head {
            Some(head) => head.to_string(),
            None => str_or(
                &self.api(&format!("{path}/pulls/{number}")).await?["head"]["sha"],
                "",
            ),
        };
        let side = input.side.unwrap_or(DiffSide::Right);
        let url = format!("{}{path}/pulls/{number}/comments", self.api_base());
        let post = |mut fields: serde_json::Map<String, Value>| {
            fields.insert("commit_id".into(), json!(commit_id));
            fields.insert("path".into(), json!(input.path));
            let request = self
                .rest_request(Method::POST, url.clone(), JSON_MEDIA_TYPE)
                .header("content-type", "application/json")
                .body(serde_json::to_vec(&Value::Object(fields)).expect("serializes"));
            self.rest_send(request)
        };

        let mut fields = serde_json::Map::new();
        fields.insert("body".into(), json!(input.body));
        fields.insert("line".into(), json!(input.line));
        fields.insert("side".into(), json!(side));
        if let Some(start_line) = input.start_line {
            fields.insert("start_line".into(), json!(start_line));
            fields.insert("start_side".into(), json!(input.start_side.unwrap_or(side)));
        }
        let response = post(fields).await?;
        if response.ok() {
            return Ok(PostedComment {
                commit_id,
                placement: CommentPlacement::Line,
            });
        }
        let ClientError::Github(error) = self.error_from(&response, "post comment") else {
            unreachable!("error_from builds a GitHub error")
        };
        if viewed_head.is_some() && is_unknown_commit(&error) {
            return Err(GithubError::new(
                error.status,
                error.reason,
                "The commit you were viewing is no longer part of the pull request, likely after a force-push. Reload to comment on its current head.",
                "post comment",
            )
            .with_details(error.details)
            .into());
        }
        if !is_line_outside_diff(&error) {
            return Err(error.into());
        }

        let mut fields = serde_json::Map::new();
        fields.insert(
            "body".into(),
            json!(format!(
                "{}\n\n{}",
                describe_comment_lines(input),
                input.body
            )),
        );
        fields.insert("subject_type".into(), json!("file"));
        let file_response = post(fields).await?;
        if !file_response.ok() {
            let ClientError::Github(file_error) = self.error_from(&file_response, "post comment")
            else {
                unreachable!("error_from builds a GitHub error")
            };
            // A token, rate-limit or SSO failure says what to do on its own.
            if !matches!(
                file_error.reason,
                FailureReason::UpstreamError | FailureReason::Forbidden
            ) {
                return Err(file_error.into());
            }
            // Keep the first refusal too, or the user never learns why a file comment was tried.
            return Err(GithubError::new(
                file_error.status,
                file_error.reason,
                format!(
                    "The line isn't part of the diff, and GitHub refused it as a file comment too. {}",
                    file_error.explanation
                ),
                "post comment",
            )
            .with_details(file_error.details)
            .into());
        }
        Ok(PostedComment {
            commit_id,
            placement: CommentPlacement::File,
        })
    }

    /// Replies to a review thread, addressed by its GraphQL node id.
    pub async fn reply_to_thread(&self, thread_id: &str, body: &str) -> Result<(), ClientError> {
        self.graphql_strict(
            REPLY_TO_THREAD_MUTATION,
            json!({ "id": thread_id, "body": body }),
        )
        .await
        .map(|_| ())
    }

    /// Marks a review thread resolved, or open again.
    pub async fn set_thread_resolved(
        &self,
        thread_id: &str,
        resolved: bool,
    ) -> Result<(), ClientError> {
        let mutation = if resolved {
            RESOLVE_THREAD_MUTATION
        } else {
            UNRESOLVE_THREAD_MUTATION
        };
        self.graphql_strict(mutation, json!({ "id": thread_id }))
            .await
            .map(|_| ())
    }

    /// Runs a GitHub issue search and drops pull requests: to GitHub a PR is an
    /// issue, told apart by its `pull_request` field.
    pub async fn search_issues(&self, query: &str) -> Result<Vec<IssueSummary>, ClientError> {
        Ok(self
            .search_items(query)
            .await?
            .iter()
            .filter(|i| !truthy(&i["pull_request"]))
            .map(|i| to_issue_summary(i, None))
            .collect())
    }

    /// A repo's issues, newest first. Not through the Search API, whose 30
    /// requests a minute the dashboard would hit fanning across repos.
    pub async fn list_repo_issues(
        &self,
        owner: &str,
        repo: &str,
        filter: &RepoIssuesFilter,
    ) -> Result<Vec<IssueSummary>, ClientError> {
        let path = repo_path(owner, repo)?;
        self.graphql_first(
            async {
                let state = filter.state.as_deref().unwrap_or("open");
                let mut filter_by = serde_json::Map::new();
                // Only the filters asked for: an assignee of null means
                // "unassigned" to GitHub, not "anyone".
                if let Some(assignee) = filter.assignee.as_deref().filter(|a| !a.is_empty()) {
                    filter_by.insert("assignee".into(), json!(assignee));
                }
                let wanted = filter.labels.clone().unwrap_or_default();
                if !wanted.is_empty() {
                    filter_by.insert("labels".into(), json!(wanted));
                }
                let states = if state == "all" { Value::Null } else { json!([state.to_uppercase()]) };
                let data = self
                    .graphql_strict(
                        REPO_ISSUES_QUERY,
                        json!({ "owner": owner, "repo": repo, "states": states, "filterBy": filter_by }),
                    )
                    .await?;
                if !truthy(&data["repository"]) {
                    return Err(not_found(&format!("{owner}/{repo}")));
                }
                Ok(arr(&data["repository"]["issues"]["nodes"])
                    .iter()
                    .map(rest_like_issue)
                    .filter(|issue| {
                        wanted
                            .iter()
                            .all(|label| arr(&issue["labels"]).iter().any(|l| l["name"].as_str() == Some(label)))
                    })
                    .map(|issue| to_issue_summary(&issue, Some((owner, repo))))
                    .collect())
            },
            || self.list_repo_issues_via_rest(&path, owner, repo, filter),
        )
        .await
    }

    /// The REST issues endpoint returns PRs too (they carry `pull_request`), so those are dropped.
    async fn list_repo_issues_via_rest(
        &self,
        path: &str,
        owner: &str,
        repo: &str,
        filter: &RepoIssuesFilter,
    ) -> Result<Vec<IssueSummary>, ClientError> {
        // The serializer isn't Send, so it has to be gone before the await.
        let query = {
            let mut params = url::form_urlencoded::Serializer::new(String::new());
            params
                .append_pair("state", filter.state.as_deref().unwrap_or("open"))
                .append_pair("per_page", "50")
                .append_pair("sort", "created")
                .append_pair("direction", "desc");
            if let Some(assignee) = filter.assignee.as_deref().filter(|a| !a.is_empty()) {
                params.append_pair("assignee", assignee);
            }
            // A comma-separated label list, which GitHub matches as "carries every one".
            if let Some(labels) = filter.labels.as_ref().filter(|l| !l.is_empty()) {
                params.append_pair("labels", &labels.join(","));
            }
            params.finish()
        };
        let items = self.api(&format!("{path}/issues?{query}")).await?;
        Ok(arr(&items)
            .iter()
            .filter(|i| !truthy(&i["pull_request"]))
            .map(|i| to_issue_summary(i, Some((owner, repo))))
            .collect())
    }

    pub async fn issue_detail(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<IssueDetail, ClientError> {
        let path = repo_path(owner, repo)?;
        self.graphql_first(
            async {
                let data = self
                    .graphql_strict(ISSUE_DETAIL_QUERY, json!({ "owner": owner, "repo": repo, "number": number }))
                    .await?;
                let node = &data["repository"]["issueOrPullRequest"];
                if !truthy(node) {
                    return Err(not_found(&format!("{owner}/{repo}#{number}")));
                }
                // Refused so the issue views never render a pull request.
                if node["__typename"].as_str() != Some("Issue") {
                    return Err(ClientError::Other(format!("{owner}/{repo}#{number} is a pull request")));
                }
                let comments: Vec<Value> = arr(&node["thread"]["nodes"])
                    .iter()
                    .map(|c| json!({ "user": { "login": c["author"]["login"] }, "body": c["body"], "created_at": c["createdAt"] }))
                    .collect();
                Ok(to_issue_detail(&rest_like_issue(node), &comments, Some((owner, repo))))
            },
            || async {
                let issue = self.api(&format!("{path}/issues/{number}")).await?;
                // A PR is reachable through the issues endpoint too.
                if truthy(&issue["pull_request"]) {
                    return Err(ClientError::Other(format!("{owner}/{repo}#{number} is a pull request")));
                }
                let comments = self.api(&format!("{path}/issues/{number}/comments?per_page=100")).await?;
                Ok(to_issue_detail(&issue, arr(&comments), Some((owner, repo))))
            },
        )
        .await
    }

    /// Opens a new issue.
    pub async fn create_issue(
        &self,
        owner: &str,
        repo: &str,
        title: &str,
        body: Option<&str>,
    ) -> Result<IssueSummary, ClientError> {
        let path = format!("{}/issues", repo_path(owner, repo)?);
        let response = self
            .send_rest(
                &path,
                Method::POST,
                &json!({ "title": title, "body": body.unwrap_or("") }),
            )
            .await?;
        let created = Self::parse_json(&response, &path)?;
        Ok(to_issue_summary(&created, Some((owner, repo))))
    }

    /// Edits an issue. A field left unset stays as it is.
    pub async fn update_issue(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        input: &IssueUpdate,
    ) -> Result<(), ClientError> {
        self.mutate(
            &format!("{}/issues/{number}", repo_path(owner, repo)?),
            Method::PATCH,
            input,
        )
        .await
    }

    /// Every file a PR changes, up to GitHub's limit of 3,000.
    pub async fn all_pr_files(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<AllPrFiles, ClientError> {
        let path = repo_path(owner, repo)?;
        let mut files = Vec::new();
        for page in 1..=30 {
            let batch = self
                .api(&format!(
                    "{path}/pulls/{number}/files?per_page=100&page={page}"
                ))
                .await?;
            let batch = arr(&batch);
            files.extend(batch.iter().map(|f| to_pr_file(f, true)));
            if batch.len() < 100 {
                return Ok(AllPrFiles {
                    files,
                    incomplete: false,
                });
            }
        }
        Ok(AllPrFiles {
            files,
            incomplete: true,
        })
    }

    /// A PR's or issue's conversation comments, oldest first. Stops after
    /// 1,000, far past any real conversation.
    pub async fn issue_comments(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
    ) -> Result<Vec<IssueCommentRef>, ClientError> {
        let path = repo_path(owner, repo)?;
        let mut comments = Vec::new();
        for page in 1..=10 {
            let batch = self
                .api(&format!(
                    "{path}/issues/{number}/comments?per_page=100&page={page}"
                ))
                .await?;
            let batch = arr(&batch);
            comments.extend(batch.iter().map(|c| IssueCommentRef {
                id: i64_or(&c["id"], 0),
                body: str_or(&c["body"], ""),
                author_id: c["user"]["id"].as_i64(),
                author: str_or(&c["user"]["login"], ""),
            }));
            if batch.len() < 100 {
                break;
            }
        }
        Ok(comments)
    }

    /// The numeric id of the account this client's token belongs to.
    pub async fn authenticated_user_id(&self) -> Result<i64, ClientError> {
        Ok(i64_or(&self.api("/user").await?["id"], 0))
    }

    pub async fn add_issue_comment(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        body: &str,
    ) -> Result<(), ClientError> {
        self.mutate(
            &format!("{}/issues/{number}/comments", repo_path(owner, repo)?),
            Method::POST,
            &json!({ "body": body }),
        )
        .await
    }

    /// The label and assignee sets a repo offers, for the issue editors'
    /// pickers. Each is one page; a full page marks that set truncated, so the
    /// picker can say a teammate may be missing rather than silently offering
    /// a short list.
    pub async fn repo_issue_meta(
        &self,
        owner: &str,
        repo: &str,
    ) -> Result<IssueRepoMeta, ClientError> {
        let path = repo_path(owner, repo)?;
        self.graphql_first(
            async {
                let data = self
                    .graphql_strict(
                        REPO_ISSUE_META_QUERY,
                        json!({ "owner": owner, "repo": repo }),
                    )
                    .await?;
                let repository = &data["repository"];
                if !truthy(repository) {
                    return Err(not_found(&format!("{owner}/{repo}")));
                }
                Ok(IssueRepoMeta {
                    labels: to_issue_labels(&repository["labels"]["nodes"]),
                    assignees: logins(&repository["assignableUsers"]["nodes"]),
                    truncated: IssueRepoMetaTruncated {
                        labels: truthy(&repository["labels"]["pageInfo"]["hasNextPage"]),
                        assignees: truthy(
                            &repository["assignableUsers"]["pageInfo"]["hasNextPage"],
                        ),
                    },
                })
            },
            || async {
                const PER_PAGE: usize = 100;
                let (labels, assignees) = join(
                    self.api(&format!("{path}/labels?per_page={PER_PAGE}")),
                    self.api(&format!("{path}/assignees?per_page={PER_PAGE}")),
                )
                .await;
                let (labels, assignees) = (labels?, assignees?);
                Ok(IssueRepoMeta {
                    labels: to_issue_labels(&labels),
                    assignees: logins(&assignees),
                    truncated: IssueRepoMetaTruncated {
                        labels: arr(&labels).len() >= PER_PAGE,
                        assignees: arr(&assignees).len() >= PER_PAGE,
                    },
                })
            },
        )
        .await
    }

    /// Adds assignees to an issue. GitHub merges them with the ones already there.
    pub async fn assign_issue(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        assignees: &[String],
    ) -> Result<(), ClientError> {
        self.mutate(
            &format!("{}/issues/{number}/assignees", repo_path(owner, repo)?),
            Method::POST,
            &json!({ "assignees": assignees }),
        )
        .await
    }

    /// Makes sure a label exists in the repo, creating it if absent. GitHub
    /// answers 404 for a missing label, and 422 when a concurrent create already
    /// made it; both mean it exists now.
    pub async fn ensure_label(
        &self,
        owner: &str,
        repo: &str,
        name: &str,
        color: Option<&str>,
    ) -> Result<(), ClientError> {
        let path = repo_path(owner, repo)?;
        let probe = self
            .rest_request(
                Method::GET,
                format!(
                    "{}{path}/labels/{}",
                    self.api_base(),
                    encode_uri_component(name)
                ),
                JSON_MEDIA_TYPE,
            )
            .header("content-type", "application/json");
        let response = self.rest_send(probe).await?;
        if response.ok() {
            return Ok(());
        }
        if response.status != 404 {
            return Err(self.error_from(&response, "get label"));
        }
        let create = self
            .rest_request(
                Method::POST,
                format!("{}{path}/labels", self.api_base()),
                JSON_MEDIA_TYPE,
            )
            .header("content-type", "application/json")
            .body(
                serde_json::to_vec(&json!({ "name": name, "color": color.unwrap_or("ededed") }))
                    .expect("serializes"),
            );
        let created = self.rest_send(create).await?;
        if !created.ok() && created.status != 422 {
            return Err(self.error_from(&created, "create label"));
        }
        Ok(())
    }

    /// Adds labels to an issue. GitHub merges them with any already present.
    pub async fn add_labels(
        &self,
        owner: &str,
        repo: &str,
        number: i64,
        labels: &[String],
    ) -> Result<(), ClientError> {
        self.mutate(
            &format!("{}/issues/{number}/labels", repo_path(owner, repo)?),
            Method::POST,
            &json!({ "labels": labels }),
        )
        .await
    }
}

fn logins(users: &Value) -> Vec<String> {
    arr(users)
        .iter()
        .filter_map(|u| {
            u["login"]
                .as_str()
                .filter(|l| !l.is_empty())
                .map(str::to_string)
        })
        .collect()
}

/// A GraphQL actor's numeric id; `None` for one GitHub no longer names.
fn actor_id(actor: &Value) -> Option<u64> {
    actor["databaseId"].as_u64()
}

fn feed_candidate(node: &Value) -> FeedCandidate {
    let edits = &node["userContentEdits"];
    let timeline = &node["timelineItems"];
    let labels = &node["labels"];
    let editor_ids: Vec<Option<u64>> = arr(&edits["nodes"])
        .iter()
        .map(|e| actor_id(&e["editor"]))
        .collect();
    let events = arr(&timeline["nodes"]);
    let of_type = |name: &'static str| {
        events
            .iter()
            .filter(move |e| e["__typename"].as_str() == Some(name))
    };
    let label_names: Vec<String> = arr(&labels["nodes"])
        .iter()
        .filter_map(|l| opt_str(&l["name"]))
        .collect();
    FeedCandidate {
        number: i64_or(&node["number"], 0),
        title: str_or(&node["title"], ""),
        body: str_or(&node["body"], ""),
        url: str_or(&node["url"], ""),
        created_at: str_or(&node["createdAt"], ""),
        last_edited_at: opt_str(&node["lastEditedAt"]),
        labels_complete: i64_or(&labels["totalCount"], i64::MAX) <= label_names.len() as i64,
        labels: label_names,
        author_id: actor_id(&node["author"]),
        author_login: str_or(&node["author"]["login"], ""),
        edits_complete: i64_or(&edits["totalCount"], i64::MAX) <= editor_ids.len() as i64,
        editor_ids,
        renamer_ids: of_type("RenamedTitleEvent")
            .map(|e| actor_id(&e["actor"]))
            .collect(),
        label_events: of_type("LabeledEvent")
            .map(|e| (str_or(&e["label"]["name"], ""), actor_id(&e["actor"])))
            .collect(),
        transferred: of_type("TransferredEvent").next().is_some(),
        converted: of_type("ConvertedFromDraftEvent")
            .chain(of_type("ConvertedNoteToIssueEvent"))
            .next()
            .is_some(),
        timeline_complete: i64_or(&timeline["totalCount"], i64::MAX) <= events.len() as i64,
    }
}

/// Whether `have` carries every label in `want`. GitHub's label names are
/// case-insensitive.
pub fn has_every_label(have: &[String], want: &[String]) -> bool {
    want.iter()
        .all(|w| have.iter().any(|h| h.eq_ignore_ascii_case(w)))
}
