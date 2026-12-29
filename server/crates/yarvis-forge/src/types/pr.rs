//! Provider-neutral pull-request shapes shared by the GitHub and Azure DevOps
//! clients. Both providers map their native API responses onto these types so
//! the frontend renders a single PR review view regardless of source.

use serde::{Deserialize, Deserializer, Serialize};

/// Deserializer for `x?: T | null`: distinguishes absent (`None`) from an
/// explicit `null` (`Some(None)`). Pair with `#[serde(default)]`.
fn double_option<'de, T, D>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// Discriminated PR identity, deliberately identical to the frontend's `PrRef`
/// so both sides derive the same `ref_key` for the same pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider")]
pub enum PrRef {
    #[serde(rename = "github", rename_all = "camelCase")]
    Github {
        owner: String,
        repo: String,
        number: i64,
    },
    #[serde(rename = "azure", rename_all = "camelCase")]
    Azure {
        org: String,
        project: String,
        repo: String,
        pr_id: i64,
    },
}

impl PrRef {
    /// The PR number, or 0 for a repo with no PR yet.
    pub fn number(&self) -> i64 {
        match self {
            Self::Github { number, .. } => *number,
            Self::Azure { pr_id, .. } => *pr_id,
        }
    }

    /// The string the frontend derives for the same pull request, which keys
    /// stored rows.
    pub fn key(&self) -> String {
        match self {
            Self::Github {
                owner,
                repo,
                number,
            } => format!("gh:{owner}/{repo}/{number}"),
            Self::Azure {
                org,
                project,
                repo,
                pr_id,
            } => format!("az:{org}/{project}/{repo}/{pr_id}"),
        }
    }

    /// Rebuilds a ref from a stored [`PrRef::key`], for rows that carry the
    /// key rather than the parts. Splitting on `/` is safe because every
    /// component is validated to exclude it before a key is written. `None`
    /// on anything that doesn't parse, so a malformed row fails where it is
    /// read rather than downstream.
    pub fn parse_key(key: &str) -> Option<Self> {
        let (prefix, rest) = key.split_once(':').unwrap_or((key, ""));
        let parts: Vec<&str> = rest.split('/').collect();
        let filled = |n: usize| parts[..n].iter().all(|p| !p.is_empty());
        match (prefix, parts.len()) {
            ("gh", 3) if filled(2) => Some(Self::Github {
                owner: parts[0].into(),
                repo: parts[1].into(),
                number: parts[2].parse().ok()?,
            }),
            ("az", 4) if filled(3) => Some(Self::Azure {
                org: parts[0].into(),
                project: parts[1].into(),
                repo: parts[2].into(),
                pr_id: parts[3].parse().ok()?,
            }),
            _ => None,
        }
    }
}

/// A review the signed-in user made on the provider's side, and the commit it
/// was made against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewerReview {
    pub head_sha: String,
    /// The merge-base the provider computed for that push, when it reports one (Azure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_base_sha: Option<String>,
    /// ISO time the review was submitted.
    pub submitted_at: String,
}

/// True for a full commit id, sha-1 or sha-256: anything else is refused before it reaches git or a URL.
pub fn is_commit_sha(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// How a pull request's current head relates to an earlier commit of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitsSince {
    /// The provider still has the earlier commit.
    pub exists: bool,
    /// Commits on the head that the earlier commit doesn't have; null when unknown.
    pub commits: Option<i64>,
    /// The head no longer contains the earlier commit: a force-push or rebase.
    pub rewritten: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrSummary {
    pub number: i64,
    pub title: String,
    pub url: String,
    pub owner: String,
    pub repo: String,
    pub author: String,
    pub draft: bool,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
    /// The branch this PR targets. Only the PR lists fill it in, to nest stacks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
    /// The branch this PR merges from. Unset for a PR from a fork.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_ref: Option<String>,
    /// When the PR was closed or merged, null while open. Only branch lookups
    /// fill it in. TS: `closedAt?: string | null` (absent, null and a string
    /// are all distinct): `None` = absent, `Some(None)` = null.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "double_option"
    )]
    pub closed_at: Option<Option<String>>,
}

/// A PR plus the viewer's own footprint on it, used to build the "Reviewing" list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrInvolvement {
    pub summary: PrSummary,
    pub merged: bool,
    pub my_review_states: Vec<ReviewerState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChecksSummary {
    pub total: i64,
    pub success: i64,
    pub failure: i64,
    pub pending: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrStatus {
    /// "open" | "closed".
    pub state: String,
    pub merged: bool,
    pub mergeable: Option<bool>,
    pub mergeable_state: String,
    /// The PR's head commit, so a poll can tell a new push without reading the whole PR; null when unknown.
    pub head_sha: Option<String>,
    pub checks: ChecksSummary,
}

/// Where a pull request's branches point, read fresh from the forge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrHead {
    /// The head commit, a full SHA.
    pub head_sha: String,
    /// The ref the head can be fetched by from the repo's remote.
    pub head_ref: String,
    /// The commit the base branch is at, a full SHA.
    pub base_sha: String,
    /// GitHub's GraphQL node ID for the PR, which other API calls can name it by.
    /// Empty on Azure DevOps.
    pub node_id: String,
    /// The branch the PR targets.
    pub base_ref: String,
    /// "open" | "closed".
    pub state: String,
    pub merged: bool,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: String,
}

/// A merge strategy the repo allows, in GitHub's GraphQL vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MergeMethod {
    Merge,
    Squash,
    Rebase,
}

/// Which file of a diff a line belongs to: the base ("LEFT") or the head ("RIGHT").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiffSide {
    Left,
    Right,
}

/// A single review comment within a thread. `id` is the provider's own: a
/// GraphQL node id on GitHub, the comment's number within its thread on Azure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewComment {
    pub id: String,
    pub author: String,
    /// The author's provider identity id, where `author` is only a display name (Azure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    /// Whether the author is an owner, member or collaborator of the repo.
    /// Absent means unknown, which counts as untrusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted: Option<bool>,
    /// True when a GitHub App or other bot account wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_bot: Option<bool>,
    pub body: String,
    pub created_at: String,
    /// Link to the comment on the provider's site, when it reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A review thread anchored to a file/line, with its comments. `line` is the
/// last line of the range on `side`; a thread the provider can no longer place
/// on the current diff (GitHub's "outdated") has a null `line`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewThread {
    /// Addresses the thread for replies and resolving: a GraphQL node id on GitHub, the numeric thread id on Azure.
    pub id: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_side: Option<DiffSide>,
    /// Where the range was on the commit it was written on, on `side`. GitHub only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_line: Option<i64>,
    /// `None` for one line, or a range that starts on the other side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_start_line: Option<i64>,
    pub side: DiffSide,
    pub is_resolved: bool,
    pub is_outdated: bool,
    pub can_reply: bool,
    /// Whether the viewer may mark the thread resolved.
    pub can_resolve: bool,
    /// Whether the viewer may reopen the thread once it is resolved.
    pub can_unresolve: bool,
    pub comments: Vec<ReviewComment>,
    /// True when the thread has more comments than were loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comments_truncated: Option<bool>,
}

/// A reviewer's current verdict. A requested reviewer with no review yet is
/// `pending`, as is an approver whose approval a new commit invalidated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerState {
    Approved,
    ChangesRequested,
    Commented,
    Pending,
    Dismissed,
}

/// The reviewers' collective verdict on a PR. A blocking review outranks an approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved,
    ChangesRequested,
    ReviewRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reviewer {
    pub login: String,
    pub state: ReviewerState,
    /// True when the reviewer's review is still outstanding (a fresh request).
    pub is_requested: bool,
    /// True when the reviewer is a team or group rather than a person.
    pub is_team: bool,
    /// Whether the reviewer is an owner, member or collaborator of the repo; as on `ReviewComment`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted: Option<bool>,
    /// The reviewer's last verdict, when a fresh review request replaced it as `state`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_state: Option<ReviewerState>,
}

/// A normalized CI check (CheckRun, commit status, or policy evaluation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckItem {
    pub name: String,
    /// "COMPLETED" | "IN_PROGRESS" | "QUEUED" | "PENDING" ... (open string on the wire)
    pub status: String,
    /// "SUCCESS" | "FAILURE" | "NEUTRAL" | null while pending.
    pub conclusion: Option<String>,
    pub url: Option<String>,
    /// GitHub's id for a check run, which tells two runs of the same name apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_run_id: Option<i64>,
}

/// A ticket a PR is for, on one of the trackers Yarvis reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum TicketRef {
    #[serde(rename = "github")]
    Github {
        owner: String,
        repo: String,
        number: i64,
    },
    #[serde(rename = "jira")]
    Jira { key: String },
    #[serde(rename = "azure")]
    Azure { id: i64 },
}

/// A check run's output on GitHub: its headline, summary and how many line annotations it posted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckRunOutput {
    pub id: i64,
    pub name: String,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub annotations_count: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AnnotationLevel {
    Failure,
    Warning,
    Notice,
}

/// A line a check run pointed at, such as a failing test or a lint warning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckAnnotation {
    pub path: String,
    pub line: Option<i64>,
    pub level: AnnotationLevel,
    pub title: Option<String>,
    pub message: String,
}

/// An open code-scanning alert on a PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanAlert {
    pub tool: String,
    pub rule: String,
    /// "critical" | "high" | "medium" | "low" for security rules, else "error" | "warning" | "note".
    pub severity: String,
    pub description: String,
    pub path: Option<String>,
    pub line: Option<i64>,
    pub message: String,
    pub url: Option<String>,
}

/// A provider that has a kind of evidence but won't show it, such as a token
/// without the permission. Its message says why, for the reviewer to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceUnavailable(pub String);

impl std::fmt::Display for EvidenceUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EvidenceUnavailable {}

/// Rich detail for the in-app PR review view (description, checks, threads).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrDetail {
    pub number: i64,
    pub title: String,
    pub body: String,
    pub state: String,
    pub draft: bool,
    pub author: String,
    /// The author's provider identity id, as on `ReviewComment::author_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_id: Option<String>,
    pub base_ref: String,
    pub head_ref: String,
    /// True when `head_ref` lives in a fork rather than the repo the PR targets.
    pub from_fork: bool,
    /// Commit the PR currently points at. Empty when the provider hasn't reported one yet.
    pub head_sha: String,
    pub additions: i64,
    pub deletions: i64,
    /// GraphQL/Azure mergeable enum: "MERGEABLE" | "CONFLICTING" | "UNKNOWN".
    pub mergeable: String,
    /// True when the head branch conflicts with the base, in each provider's own terms.
    pub has_conflicts: bool,
    /// Merge methods the repo permits. Empty when the provider doesn't expose them (Azure).
    pub merge_methods: Vec<MergeMethod>,
    /// True when auto-merge is already armed on the PR.
    pub auto_merge_enabled: bool,
    /// Viewer may arm auto-merge (repo allows it, viewer has permission).
    pub can_enable_auto_merge: bool,
    /// Viewer may cancel an already-armed auto-merge.
    pub can_disable_auto_merge: bool,
    /// Branch rules block the merge and the provider says the viewer may merge past them. GitHub only.
    #[serde(default)]
    pub can_bypass_rules: bool,
    pub checks: Vec<CheckItem>,
    /// True when the provider refused to show some of this PR's checks to the configured token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks_unavailable: Option<bool>,
    pub review_threads: Vec<ReviewThread>,
    /// True when the PR has more review threads than `review_threads` holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_threads_truncated: Option<bool>,
    /// Comments on the PR itself rather than on a line, oldest first. GitHub only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation: Option<Vec<ReviewComment>>,
    /// True when the PR has more conversation comments than `conversation` holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_truncated: Option<bool>,
    /// Requested reviewers plus anyone who has already submitted a review.
    pub reviewers: Vec<Reviewer>,
    /// The viewer's own standing review. Absent when the provider could not say who the viewer is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer_review: Option<ReviewerState>,
}

/// A changed file with its unified-diff patch (`patch` is null until loaded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrFile {
    pub filename: String,
    /// The path before a rename, when the provider says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_filename: Option<String>,
    pub status: String,
    pub additions: i64,
    pub deletions: i64,
    pub patch: Option<String>,
}

/// A line comment the user wants to post to a PR. `line` is always the last
/// line of a multi-line comment, whose first line is `start_line`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewComment {
    pub path: String,
    pub line: i64,
    pub body: String,
    /// Side of the diff the line belongs to; defaults to the new ("RIGHT") file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<DiffSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<i64>,
    /// Side of `start_line`; defaults to `side`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_side: Option<DiffSide>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Viewer {
    pub login: String,
    /// Provider user id, when the provider needs one for search (Azure).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// One pull request's place in a stack: a chain of PRs where each targets the one below it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackEntry {
    #[serde(rename = "ref")]
    pub pr_ref: PrRef,
    /// `NO_PULL_REQUEST` for a branch `gh stack` tracks that has no PR yet.
    pub number: i64,
    pub title: String,
    pub url: String,
    /// Branch this layer targets: the head of the layer below, or the trunk.
    pub base_ref: String,
    pub head_ref: String,
    /// The layer's head commit, as GitHub reported it. Empty when unknown.
    #[serde(default)]
    pub head_sha: String,
    /// "open" | "closed" | "merged", or "none" for a branch with no pull request.
    pub state: String,
    pub merged: bool,
    pub draft: bool,
    pub queued: bool,
    pub checks: ChecksSummary,
    pub review_decision: Option<ReviewDecision>,
    /// True for the pull request the stack was looked up from.
    pub is_current: bool,
    /// The layer below has moved since this branch was last rebased onto it.
    pub needs_update: bool,
    /// False when nothing is known about this layer beyond its existence.
    pub status_known: bool,
}

/// The number a layer carries when it has no pull request.
pub const NO_PULL_REQUEST: i64 = 0;

/// A pull request's stack, bottom (closest to the trunk) first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrStack {
    /// The branch the bottom of the stack targets.
    pub trunk: String,
    pub entries: Vec<StackEntry>,
    /// GitHub's repository-scoped stack number; null unless `gh stack` reported one.
    pub stack_number: Option<i64>,
    /// True when the walk hit its depth cap, so layers below or above are missing.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllPrFiles {
    pub files: Vec<PrFile>,
    /// The provider stopped listing before the end. GitHub does at 3,000 files.
    pub incomplete: bool,
}

#[cfg(test)]
mod pr_ref_key_tests {
    use super::PrRef;

    fn gh() -> PrRef {
        PrRef::Github {
            owner: "o".into(),
            repo: "r".into(),
            number: 7,
        }
    }

    fn az() -> PrRef {
        PrRef::Azure {
            org: "acme".into(),
            project: "Shop".into(),
            repo: "web".into(),
            pr_id: 7,
        }
    }

    // These strings key rows the frontend writes and the server reads, so they
    // have to match the frontend's `refKey` exactly.
    #[test]
    fn matches_the_frontends_identity_strings() {
        assert_eq!(gh().key(), "gh:o/r/7");
        assert_eq!(az().key(), "az:acme/Shop/web/7");
    }

    // A stored insight carries only the key, so posting it back to the
    // provider depends on this being the exact inverse of `key`.
    #[test]
    fn round_trips_a_github_ref() {
        assert_eq!(PrRef::parse_key(&gh().key()), Some(gh()));
    }

    #[test]
    fn round_trips_an_azure_ref() {
        assert_eq!(PrRef::parse_key(&az().key()), Some(az()));
    }

    #[test]
    fn rejects_anything_that_does_not_parse() {
        for key in [
            "gh:o/r",
            "gh:o/r/notanumber",
            "az:acme/Shop/web",
            "something-else",
            "",
        ] {
            assert_eq!(PrRef::parse_key(key), None, "{key}");
        }
    }

    // A half-built ref would fail somewhere downstream instead of here.
    #[test]
    fn rejects_a_key_with_an_empty_component() {
        assert_eq!(PrRef::parse_key("gh://r/1"), None);
        assert_eq!(PrRef::parse_key("az:acme//web/3"), None);
    }
}
