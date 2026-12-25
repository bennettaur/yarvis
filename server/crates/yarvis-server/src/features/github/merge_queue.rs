//! The ready-to-merge queue: the user's open GitHub PRs, which of them could
//! merge right now, and what holds up each of the rest.
//!
//! Most of the verdict comes from one search. GitHub's own `mergeStateStatus`
//! is too slow to ask of a whole page of PRs, so it is asked only of the PRs
//! that pass everything else, as the last word on whether they can merge: it
//! catches what the search can't see, such as a branch that must be up to date
//! or a rule the token can't read.

use std::collections::HashMap;

use serde::Serialize;
use yarvis_forge::github::{
    BaseBranchFacts, BranchRef, ChecksRollup, ClientError, GithubClient, MergeCandidate,
    MergeState, Mergeability, PrNumberRef,
};
use yarvis_forge::types::pr::{MergeMethod, PrSummary, ReviewDecision};

/// The same PRs the "My PRs" list shows.
/// Newest first, so a user with more open PRs than the limit gets their newest.
const QUEUE_QUERY: &str = "is:open is:pr author:@me sort:created-desc";
pub const QUEUE_LIMIT: i64 = 50;

/// Why a PR can't merge yet. The `label` that comes with it is the text every
/// client shows, so the web page and the Mac app say the same thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerKind {
    Draft,
    Conflicts,
    MergeabilityUnknown,
    ChecksFailing,
    ChecksPending,
    ChecksUnreadable,
    UnresolvedThreads,
    ChangesRequested,
    AwaitingReview,
    AwaitingCodeOwnerReview,
    /// Yarvis can't sign commits for the user, so this one is theirs to fix.
    UnsignedCommits,
    /// Based on another open PR's branch: that one merges first.
    Stacked,
    /// Based on a branch other than the default that no open PR heads, such as
    /// the branch of a layer below that merged without its branch being deleted.
    OtherBase,
    Behind,
    BlockedByRule,
    NoMergeMethod,
    /// GitHub couldn't be asked for its own verdict, or the PR moved meanwhile.
    Unconfirmed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Blocker {
    pub kind: BlockerKind,
    pub label: String,
}

fn blocker(kind: BlockerKind, label: impl Into<String>) -> Blocker {
    Blocker {
        kind,
        label: label.into(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueEntry {
    #[serde(flatten)]
    pub summary: PrSummary,
    /// The commit the verdict is about. A merge from the queue is pinned to it.
    pub head_sha: String,
    pub merge_method: Option<MergeMethod>,
    pub ready: bool,
    pub blockers: Vec<Blocker>,
    /// The open PR this one is stacked on, when it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stacked_on: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeQueue {
    /// The ready PRs first, oldest first, which is the order "Merge all" takes
    /// them in; then the rest, newest first.
    pub entries: Vec<QueueEntry>,
    /// The user has more open PRs than the queue read.
    pub truncated: bool,
}

pub(super) fn plural(n: i64, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// The open PR `candidate` is stacked on, if any.
fn stacked_on(candidate: &MergeCandidate, base: Option<&BaseBranchFacts>) -> Option<i64> {
    let on_default = candidate.summary.base_ref.is_some()
        && candidate.summary.base_ref == candidate.default_branch;
    if on_default {
        return None;
    }
    base.and_then(|b| b.open_pr_on_branch)
        .filter(|n| *n != candidate.summary.number)
}

/// Everything the search and the base branch's rules say holds `candidate` up.
fn blockers_for(candidate: &MergeCandidate, base: Option<&BaseBranchFacts>) -> Vec<Blocker> {
    use BlockerKind::*;
    let c = candidate;
    let base_name = c.summary.base_ref.as_deref().unwrap_or("the base branch");
    let mut out = Vec::new();
    if c.summary.draft {
        out.push(blocker(Draft, "Draft"));
    }
    match c.mergeable {
        Mergeability::Conflicting => {
            out.push(blocker(Conflicts, format!("Conflicts with {base_name}")));
        }
        Mergeability::Unknown => out.push(blocker(
            MergeabilityUnknown,
            "GitHub is still checking for conflicts",
        )),
        Mergeability::Mergeable => {}
    }
    match c.checks {
        Some(ChecksRollup::Failing) => out.push(blocker(ChecksFailing, "Checks failing")),
        Some(ChecksRollup::Pending) => out.push(blocker(ChecksPending, "Checks still running")),
        Some(ChecksRollup::Unreadable) => out.push(blocker(
            ChecksUnreadable,
            "Couldn't read the checks with this GitHub token",
        )),
        Some(ChecksRollup::Passing) | None => {}
    }
    if c.unresolved_threads > 0 {
        out.push(blocker(
            UnresolvedThreads,
            plural(
                c.unresolved_threads,
                "unresolved review thread",
                "unresolved review threads",
            ),
        ));
    } else if c.threads_truncated {
        out.push(blocker(
            UnresolvedThreads,
            "Over 100 review threads; open the PR to check them",
        ));
    }
    match c.review_decision {
        Some(ReviewDecision::ChangesRequested) => {
            out.push(blocker(ChangesRequested, "Changes requested"));
        }
        Some(ReviewDecision::ReviewRequired) => {
            if base.is_some_and(|b| b.requires_code_owner_review) {
                out.push(blocker(
                    AwaitingCodeOwnerReview,
                    "Awaiting code-owner review",
                ));
            } else {
                out.push(blocker(AwaitingReview, "Awaiting review"));
            }
        }
        Some(ReviewDecision::Approved) | None => {}
    }
    if c.unsigned_commits > 0 && base.is_some_and(|b| b.requires_signatures) {
        out.push(blocker(
            UnsignedCommits,
            format!(
                "{} on a branch that requires signed commits",
                plural(c.unsigned_commits, "unsigned commit", "unsigned commits")
            ),
        ));
    }
    if let Some(below) = stacked_on(c, base) {
        out.push(blocker(
            Stacked,
            format!("Stacked on #{below}, which hasn't merged"),
        ));
    } else if let (Some(base_ref), Some(default)) = (&c.summary.base_ref, &c.default_branch)
        && base_ref != default
    {
        out.push(blocker(
            OtherBase,
            format!("Targets {base_ref}, not {default}"),
        ));
    }
    if c.merge_method.is_none() {
        out.push(blocker(
            NoMergeMethod,
            "The repo allows no merge method Yarvis can use",
        ));
    }
    out
}

/// What GitHub's own verdict adds for a PR, at `head_sha`, that passed everything else.
fn merge_state_blocker(
    head_sha: &str,
    base_ref: Option<&str>,
    state: Option<&MergeState>,
) -> Option<Blocker> {
    use BlockerKind::*;
    let Some(state) = state else {
        return Some(blocker(
            Unconfirmed,
            "Couldn't confirm with GitHub; refresh to retry",
        ));
    };
    if state.head_sha != head_sha {
        return Some(blocker(
            Unconfirmed,
            "Pushed to while the queue loaded; refresh",
        ));
    }
    let base_name = base_ref.unwrap_or("the base branch");
    if state.merge_queue == Some(true) {
        // Merging it directly would skip the queue for a user who may.
        return Some(blocker(
            BlockedByRule,
            format!("{base_name} has a merge queue; add it there on GitHub"),
        ));
    }
    match state.status.as_str() {
        // UNSTABLE is a failing check that isn't required, which GitHub merges past.
        "CLEAN" | "HAS_HOOKS" | "UNSTABLE" if state.merge_queue.is_some() => None,
        "BEHIND" => Some(blocker(
            Behind,
            format!("Behind {base_name}; update the branch"),
        )),
        "BLOCKED" => Some(blocker(BlockedByRule, "Blocked by a branch rule")),
        "DIRTY" => Some(blocker(Conflicts, format!("Conflicts with {base_name}"))),
        "DRAFT" => Some(blocker(Draft, "Draft")),
        _ => Some(blocker(
            MergeabilityUnknown,
            "GitHub hasn't decided whether it can merge yet",
        )),
    }
}

/// Asks GitHub again whether a queue entry can merge, for a run of merges
/// where an earlier one may have moved its base.
pub async fn recheck(gh: &GithubClient, entry: &QueueEntry) -> Option<Blocker> {
    let pr = PrNumberRef {
        owner: entry.summary.owner.clone(),
        repo: entry.summary.repo.clone(),
        number: entry.summary.number,
    };
    let state = match gh.merge_states(&[pr]).await {
        Ok(mut states) => states.pop().flatten(),
        Err(e) => {
            tracing::warn!("[github] merge queue couldn't recheck a merge state: {e}");
            None
        }
    };
    merge_state_blocker(
        &entry.head_sha,
        entry.summary.base_ref.as_deref(),
        state.as_ref(),
    )
}

fn branch_key(owner: &str, repo: &str, branch: &str) -> (String, String, String) {
    (owner.to_string(), repo.to_string(), branch.to_string())
}

/// Reads the user's open PRs and judges each one.
pub async fn load(gh: &GithubClient) -> Result<MergeQueue, ClientError> {
    let search = gh.search_merge_candidates(QUEUE_QUERY, QUEUE_LIMIT).await?;
    let candidates = search.candidates;

    let mut branches: Vec<BranchRef> = Vec::new();
    for c in &candidates {
        if let Some(base) = &c.summary.base_ref {
            let branch = BranchRef {
                owner: c.summary.owner.clone(),
                repo: c.summary.repo.clone(),
                branch: base.clone(),
            };
            if !branches.contains(&branch) {
                branches.push(branch);
            }
        }
    }
    // Without the rules the queue still stands: GitHub's verdict below catches
    // what they would have named, only less precisely.
    let facts: HashMap<_, BaseBranchFacts> = match gh.base_branch_facts(&branches).await {
        Ok(found) => branches
            .iter()
            .zip(found)
            .filter_map(|(b, f)| f.map(|f| (branch_key(&b.owner, &b.repo, &b.branch), f)))
            .collect(),
        Err(e) => {
            tracing::warn!("[github] merge queue couldn't read base branch rules: {e}");
            HashMap::new()
        }
    };
    let base_of = |c: &MergeCandidate| {
        c.summary
            .base_ref
            .as_deref()
            .and_then(|b| facts.get(&branch_key(&c.summary.owner, &c.summary.repo, b)))
    };

    let mut judged: Vec<(MergeCandidate, Vec<Blocker>, Option<i64>)> = candidates
        .into_iter()
        .map(|c| {
            let base = base_of(&c);
            let blockers = blockers_for(&c, base);
            let below = stacked_on(&c, base);
            (c, blockers, below)
        })
        .collect();

    let unblocked: Vec<usize> = (0..judged.len())
        .filter(|&i| judged[i].1.is_empty())
        .collect();
    if !unblocked.is_empty() {
        let refs: Vec<PrNumberRef> = unblocked
            .iter()
            .map(|&i| PrNumberRef {
                owner: judged[i].0.summary.owner.clone(),
                repo: judged[i].0.summary.repo.clone(),
                number: judged[i].0.summary.number,
            })
            .collect();
        let states = gh.merge_states(&refs).await.unwrap_or_else(|e| {
            tracing::warn!("[github] merge queue couldn't read merge states: {e}");
            vec![None; refs.len()]
        });
        for (&i, state) in unblocked.iter().zip(states) {
            let c = &judged[i].0;
            let base = c.summary.base_ref.as_deref();
            if let Some(b) = merge_state_blocker(&c.head_sha, base, state.as_ref()) {
                judged[i].1.push(b);
            }
        }
    }

    let (mut ready, rest): (Vec<_>, Vec<_>) = judged
        .into_iter()
        .map(|(c, blockers, below)| QueueEntry {
            ready: blockers.is_empty(),
            summary: c.summary,
            head_sha: c.head_sha,
            merge_method: c.merge_method,
            blockers,
            stacked_on: below,
        })
        .partition(|e| e.ready);
    ready.sort_by(|a, b| a.summary.created_at.cmp(&b.summary.created_at));
    ready.extend(rest);
    Ok(MergeQueue {
        entries: ready,
        truncated: search.truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate() -> MergeCandidate {
        MergeCandidate {
            summary: PrSummary {
                number: 7,
                title: "t".into(),
                url: "u".into(),
                owner: "o".into(),
                repo: "r".into(),
                author: "me".into(),
                draft: false,
                state: "open".into(),
                created_at: "2026-01-01T00:00:00Z".into(),
                updated_at: "2026-01-01T00:00:00Z".into(),
                base_ref: Some("main".into()),
                head_ref: Some("feature".into()),
                closed_at: None,
            },
            head_sha: "a".repeat(40),
            default_branch: Some("main".into()),
            merge_method: Some(MergeMethod::Squash),
            mergeable: Mergeability::Mergeable,
            review_decision: None,
            checks: Some(ChecksRollup::Passing),
            unresolved_threads: 0,
            threads_truncated: false,
            unsigned_commits: 0,
        }
    }

    fn kinds(blockers: &[Blocker]) -> Vec<BlockerKind> {
        blockers.iter().map(|b| b.kind).collect()
    }

    #[test]
    fn finds_nothing_holding_up_a_clean_pr_with_no_checks_or_with_green_ones() {
        assert!(blockers_for(&candidate(), None).is_empty());
        let no_checks = MergeCandidate {
            checks: None,
            ..candidate()
        };
        assert!(blockers_for(&no_checks, None).is_empty());
    }

    #[test]
    fn names_each_thing_the_search_saw_holding_a_pr_up() {
        let mut c = candidate();
        c.summary.draft = true;
        c.mergeable = Mergeability::Conflicting;
        c.checks = Some(ChecksRollup::Failing);
        c.unresolved_threads = 2;
        c.review_decision = Some(ReviewDecision::ChangesRequested);
        let blockers = blockers_for(&c, None);
        assert_eq!(
            kinds(&blockers),
            vec![
                BlockerKind::Draft,
                BlockerKind::Conflicts,
                BlockerKind::ChecksFailing,
                BlockerKind::UnresolvedThreads,
                BlockerKind::ChangesRequested,
            ]
        );
        assert_eq!(blockers[3].label, "2 unresolved review threads");
    }

    #[test]
    fn counts_unsigned_commits_only_where_the_base_requires_signatures() {
        let c = MergeCandidate {
            unsigned_commits: 1,
            ..candidate()
        };
        assert!(blockers_for(&c, Some(&BaseBranchFacts::default())).is_empty());
        let signed_only = BaseBranchFacts {
            requires_signatures: true,
            ..Default::default()
        };
        let blockers = blockers_for(&c, Some(&signed_only));
        assert_eq!(kinds(&blockers), vec![BlockerKind::UnsignedCommits]);
        assert_eq!(
            blockers[0].label,
            "1 unsigned commit on a branch that requires signed commits"
        );
    }

    #[test]
    fn says_whose_review_is_awaited_when_the_base_requires_code_owners() {
        let c = MergeCandidate {
            review_decision: Some(ReviewDecision::ReviewRequired),
            ..candidate()
        };
        assert_eq!(
            kinds(&blockers_for(&c, None)),
            vec![BlockerKind::AwaitingReview]
        );
        let owners = BaseBranchFacts {
            requires_code_owner_review: true,
            ..Default::default()
        };
        assert_eq!(
            kinds(&blockers_for(&c, Some(&owners))),
            vec![BlockerKind::AwaitingCodeOwnerReview]
        );
    }

    #[test]
    fn holds_a_stacked_pr_until_the_one_below_merges_and_flags_any_other_base() {
        let mut c = candidate();
        c.summary.base_ref = Some("lower".into());
        let below = BaseBranchFacts {
            open_pr_on_branch: Some(6),
            ..Default::default()
        };
        let blockers = blockers_for(&c, Some(&below));
        assert_eq!(kinds(&blockers), vec![BlockerKind::Stacked]);
        assert_eq!(blockers[0].label, "Stacked on #6, which hasn't merged");
        assert_eq!(stacked_on(&c, Some(&below)), Some(6));

        // The layer below merged but its branch is still there: merging now
        // would land this PR on that branch, not on main.
        let blockers = blockers_for(&c, Some(&BaseBranchFacts::default()));
        assert_eq!(kinds(&blockers), vec![BlockerKind::OtherBase]);
        assert_eq!(blockers[0].label, "Targets lower, not main");
    }

    #[test]
    fn refuses_a_pr_whose_repo_allows_no_merge_method() {
        let c = MergeCandidate {
            merge_method: None,
            ..candidate()
        };
        assert_eq!(
            kinds(&blockers_for(&c, None)),
            vec![BlockerKind::NoMergeMethod]
        );
    }

    #[test]
    fn takes_githubs_verdict_as_the_last_word() {
        let c = candidate();
        let state = |status: &str| MergeState {
            status: status.into(),
            head_sha: c.head_sha.clone(),
            merge_queue: Some(false),
        };
        let verdict = |s: Option<&MergeState>| merge_state_blocker(&c.head_sha, Some("main"), s);
        assert_eq!(verdict(Some(&state("CLEAN"))), None);
        assert_eq!(verdict(Some(&state("UNSTABLE"))), None);
        let kind = |s: &MergeState| verdict(Some(s)).map(|b| b.kind);
        assert_eq!(kind(&state("BEHIND")), Some(BlockerKind::Behind));
        assert_eq!(kind(&state("BLOCKED")), Some(BlockerKind::BlockedByRule));
        assert_eq!(
            kind(&state("UNKNOWN")),
            Some(BlockerKind::MergeabilityUnknown)
        );
        let moved = MergeState {
            status: "CLEAN".into(),
            head_sha: "b".repeat(40),
            merge_queue: Some(false),
        };
        assert_eq!(kind(&moved), Some(BlockerKind::Unconfirmed));
        for (merge_queue, expected) in [
            (Some(true), BlockerKind::BlockedByRule),
            (None, BlockerKind::MergeabilityUnknown),
        ] {
            let queued = MergeState {
                merge_queue,
                ..state("CLEAN")
            };
            assert_eq!(kind(&queued), Some(expected));
        }
        assert_eq!(
            verdict(None).map(|b| b.kind),
            Some(BlockerKind::Unconfirmed)
        );
    }
}
