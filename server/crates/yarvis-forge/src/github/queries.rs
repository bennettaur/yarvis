//! The GraphQL operations the client sends. Every value a caller supplies goes
//! in as a variable; the batched queries name their variables and aliases by
//! index, so nothing from a ref ever reaches the query text.

// Fragments are macros so the queries built from them stay `&'static str`.

/// The fields `to_stack_entry` reads, but for the checks.
macro_rules! stack_link_fields {
    () => {
        "
  number title url state isDraft isInMergeQueue isCrossRepository
  baseRefName headRefName headRefOid mergeStateStatus reviewDecision
"
    };
}

/// A layer's checks, the heavy part of a node: up to 100 contexts each.
macro_rules! stack_check_fields {
    () => {
        "
  commits(last:1){ nodes{ commit{ statusCheckRollup{ contexts(first:100){ nodes{
    __typename
    ... on CheckRun { name status conclusion detailsUrl }
    ... on StatusContext { context state targetUrl }
  }}}}}}
"
    };
}

/// The fields the "Reviewing" list needs off a PullRequest node. `reviews` is
/// filtered to the viewer, so it answers "what have *I* said on this PR" in the
/// same round trip as the listing itself. Requires the enclosing operation to
/// declare `$viewer:String!`.
macro_rules! pr_involvement_fields {
    () => {
        "
  number title url isDraft state createdAt updatedAt
  author{login}
  repository{ name owner{login} }
  reviews(first:20, author:$viewer){ nodes{ state } }
"
    };
}

macro_rules! review_candidate_fields {
    () => {
        concat!(
            "\n  ",
            pr_involvement_fields!(),
            "\n  additions deletions changedFiles reviewDecision\n  latestOpinionatedReviews(first:50){ nodes{ state } }\n"
        )
    };
}

// Comments are not paginated: a thread with more than this many replies shows
// its first ones, which is where the context for the rest lives.
macro_rules! review_thread_fields {
    () => {
        "
  id isResolved isOutdated path line startLine originalLine originalStartLine diffSide startDiffSide
  viewerCanReply viewerCanResolve viewerCanUnresolve
  comments(first:100){ totalCount nodes{ id author{__typename login} authorAssociation body createdAt url } }"
    };
}

/// The fields `rest_like_pr` reads.
macro_rules! pr_summary_fields {
    () => {
        "
  number title url isDraft state createdAt updatedAt
  author{ login }
  repository{ name owner{ login } }
"
    };
}

/// Check runs and legacy commit statuses, matching the two REST reads.
macro_rules! pr_status_fields {
    () => {
        "
  state merged mergeable mergeStateStatus headRefOid
  commits(last:1){ nodes{ commit{ statusCheckRollup{ contexts(first:100){ nodes{
    __typename
    ... on CheckRun { status conclusion }
    ... on StatusContext { state }
  }}}}}}
"
    };
}

macro_rules! pr_review_fields {
    () => {
        "reviews(first:100){ nodes{ state authorAssociation author{ login } } }"
    };
}

/// What the workspace poller reads about each PR, in one query: summary, status and reviews.
macro_rules! pr_poll_fields {
    () => {
        concat!(
            "number url isDraft headRefName isCrossRepository headRepositoryOwner{ login } closedAt ",
            pr_status_fields!(),
            " ",
            pr_review_fields!()
        )
    };
}

/// The fields `rest_like_issue` reads.
macro_rules! issue_fields {
    () => {
        "
  number title url state createdAt updatedAt
  author{ login }
  assignees(first:20){ nodes{ login } }
  labels(first:50){ nodes{ name color } }
  comments{ totalCount }
"
    };
}

/// Review threads asked for per page, on the detail query and each follow-up.
#[cfg(test)]
pub(crate) const REVIEW_THREAD_PAGE_SIZE: usize = 50;

pub(crate) const STACK_CHECK_FIELDS: &str = stack_check_fields!();
pub(crate) const PR_INVOLVEMENT_FIELDS: &str = pr_involvement_fields!();
pub(crate) const REVIEW_CANDIDATE_FIELDS: &str = review_candidate_fields!();
pub(crate) const PR_POLL_FIELDS: &str = pr_poll_fields!();

pub(crate) const STACK_SEED_QUERY: &str = concat!(
    "\nquery($owner:String!,$repo:String!,$number:Int!){\n  repository(owner:$owner,name:$repo){\n    defaultBranchRef{ name }\n    pullRequest(number:$number){ ",
    stack_link_fields!(),
    stack_check_fields!(),
    " }\n  }\n}"
);

/// The layer below: the pull request whose head branch this one targets. Merged
/// PRs count, because a stack whose bottom just landed is precisely when the
/// reviewer needs to see that it did — GitHub retargets the layer above only
/// once the merged branch is deleted.
pub(crate) const STACK_DOWN_QUERY: &str = concat!(
    "\nquery($owner:String!,$repo:String!,$branch:String!){\n  repository(owner:$owner,name:$repo){\n    pullRequests(headRefName:$branch, states:[OPEN,MERGED], first:10, orderBy:{field:CREATED_AT,direction:DESC}){\n      nodes{ ",
    stack_link_fields!(),
    " }\n    }\n  }\n}"
);

/// The layer above: the pull request based on this one's head branch.
pub(crate) const STACK_UP_QUERY: &str = concat!(
    "\nquery($owner:String!,$repo:String!,$branch:String!){\n  repository(owner:$owner,name:$repo){\n    pullRequests(baseRefName:$branch, states:[OPEN], first:10, orderBy:{field:CREATED_AT,direction:ASC}){\n      nodes{ ",
    stack_link_fields!(),
    " }\n    }\n  }\n}"
);

pub(crate) const PR_INVOLVEMENT_SEARCH_QUERY: &str = concat!(
    "\nquery($q:String!,$viewer:String!,$limit:Int!){\n  search(type:ISSUE, query:$q, first:$limit){\n    nodes{ ... on PullRequest { ",
    pr_involvement_fields!(),
    " } }\n  }\n}"
);

pub(crate) const REVIEW_CANDIDATE_SEARCH_QUERY: &str = concat!(
    "\nquery($q:String!,$viewer:String!,$limit:Int!){\n  search(type:ISSUE, query:$q, first:$limit){\n    nodes{ ... on PullRequest { ",
    review_candidate_fields!(),
    " } }\n  }\n}"
);

pub(crate) const REVIEW_CONTRIBUTIONS_QUERY: &str = "
query($from:DateTime!,$to:DateTime!,$after:String){
  viewer{
    contributionsCollection(from:$from, to:$to){
      restrictedContributionsCount
      pullRequestReviewContributions(first:100, after:$after, orderBy:{direction:ASC}){
        pageInfo{ hasNextPage endCursor }
        nodes{
          occurredAt
          pullRequestReview{ id state submittedAt }
          pullRequest{ number repository{ name owner{login} } }
        }
      }
    }
  }
}";

pub(crate) const PR_CLOSING_ISSUES_QUERY: &str = "
query($owner:String!,$repo:String!,$number:Int!){
  repository(owner:$owner,name:$repo){
    pullRequest(number:$number){
      closingIssuesReferences(first:10){ nodes{ number repository{ nameWithOwner } } }
    }
  }
}";

pub(crate) const REVIEW_THREADS_PAGE_QUERY: &str = concat!(
    "\nquery($owner:String!,$repo:String!,$number:Int!,$after:String!){\n  repository(owner:$owner,name:$repo){\n    pullRequest(number:$number){\n      reviewThreads(first:50, after:$after){\n        pageInfo{ hasNextPage endCursor }\n        nodes{ ",
    review_thread_fields!(),
    " }\n      }\n    }\n  }\n}"
);

/// Conversation comments read with the detail: the latest ones, since a PR
/// with more than this is shown with its recent discussion and a link out.
pub(crate) const PR_DETAIL_QUERY: &str = concat!(
    "
query($owner:String!,$repo:String!,$number:Int!){
  viewer{ login }
  repository(owner:$owner,name:$repo){
    mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed
    pullRequest(number:$number){
      number title body state isDraft additions deletions mergeable mergeStateStatus
      autoMergeRequest{ enabledAt } isMergeQueueEnabled
      viewerCanEnableAutoMerge viewerCanDisableAutoMerge viewerCanMergeAsAdmin
      author{login}
      baseRefName headRefName headRefOid isCrossRepository
      reviewRequests(first:50){
        nodes{
          requestedReviewer{
            __typename
            ... on User { login }
            ... on Mannequin { login }
            ... on Bot { login }
            ... on Team { combinedSlug }
          }
        }
      }
      latestReviews(first:50){
        nodes{ author{login} state authorAssociation }
      }
      latestOpinionatedReviews(first:50){
        nodes{ author{login} state authorAssociation }
      }
      reviewThreads(first:50){
        pageInfo{ hasNextPage endCursor }
        nodes{ ",
    review_thread_fields!(),
    " }
      }
      comments(last:100){
        totalCount
        nodes{ id author{__typename login} body createdAt url }
      }
      commits(last:1){
        nodes{ commit{ statusCheckRollup{ contexts(first:100){ nodes{
          __typename
          ... on CheckRun { databaseId name status conclusion detailsUrl }
          ... on StatusContext { context state targetUrl }
        }}}}}
      }
    }
  }
}"
);

/// Open PRs with what deciding whether each can merge needs. Leaves out
/// `mergeStateStatus`: GitHub works it out per PR as it answers, and asking for
/// it on a whole page of PRs runs past GitHub's time limit. The PRs that pass
/// everything read here are confirmed with [`build_merge_state_query`].
/// Threads and commits are read to 100 each; past that the queue says so.
pub(crate) const MERGE_CANDIDATE_SEARCH_QUERY: &str = "
query($q:String!,$limit:Int!){
  search(type:ISSUE, query:$q, first:$limit){
    issueCount
    nodes{ ... on PullRequest {
      number title url isDraft state createdAt updatedAt
      author{ login }
      repository{
        name owner{ login } defaultBranchRef{ name }
        mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed viewerDefaultMergeMethod
      }
      baseRefName headRefName headRefOid isCrossRepository mergeable reviewDecision
      reviewThreads(first:100){ totalCount nodes{ isResolved } }
      head: commits(last:1){ nodes{ commit{ statusCheckRollup{ state } } } }
      signatures: commits(last:100){ nodes{ commit{ signature{ isValid } } } }
    } }
  }
}";

/// What a merge past the branch rules would skip: the state of the PR and its
/// required checks, and the rules on its base from both places GitHub keeps
/// them, classic branch protection and rulesets.
pub(crate) const MERGE_BYPASS_QUERY: &str = "
query($owner:String!,$repo:String!,$number:Int!){
  repository(owner:$owner,name:$repo){
    mergeCommitAllowed squashMergeAllowed rebaseMergeAllowed
    pullRequest(number:$number){
      state isDraft mergeable mergeStateStatus isMergeQueueEnabled viewerCanMergeAsAdmin
      headRefOid baseRefName reviewDecision
      reviewThreads(first:100){ totalCount nodes{ isResolved } }
      signatures: commits(last:100){ totalCount nodes{ commit{ signature{ isValid } } } }
      commits(last:1){
        nodes{ commit{ statusCheckRollup{ contexts(first:100){ pageInfo{ hasNextPage } nodes{
          __typename
          ... on CheckRun { name status conclusion isRequired(pullRequestNumber:$number) }
          ... on StatusContext { context state isRequired(pullRequestNumber:$number) }
        }}}}}
      }
      baseRef{
        branchProtectionRule{
          requiresCommitSignatures requiresCodeOwnerReviews requiresConversationResolution
          requiresLinearHistory requiresDeployments requireLastPushApproval lockBranch restrictsPushes
          requiresStatusChecks requiresStrictStatusChecks requiredStatusCheckContexts
        }
        rules(first:100){ pageInfo{ hasNextPage } nodes{ type parameters{
          ... on PullRequestParameters {
            requireCodeOwnerReview requiredReviewThreadResolution requireLastPushApproval
            allowedMergeMethods requiredReviewers{ __typename }
          }
          ... on RequiredStatusChecksParameters { strictRequiredStatusChecksPolicy requiredStatusChecks{ context } }
        } } }
      }
    }
  }
}";

pub(crate) const VIEWER_QUERY: &str = "query{ viewer{ login } }";

pub(crate) const VIEWER_REVIEWS_QUERY: &str =
    "query($owner:String!,$repo:String!,$number:Int!,$viewer:String!){
  repository(owner:$owner,name:$repo){
    pullRequest(number:$number){
      reviews(last:50, author:$viewer){ nodes{ state submittedAt commit{ oid } } }
    }
  }
}";

pub(crate) const PR_SUMMARY_QUERY: &str = concat!(
    "\nquery($owner:String!,$repo:String!,$number:Int!){\n  repository(owner:$owner,name:$repo){\n    pullRequest(number:$number){ ",
    pr_summary_fields!(),
    " }\n  }\n}"
);

/// A PR by head branch. GraphQL can't filter on the head's owner the way REST's
/// `head=owner:branch` does, so a few are read and a fork's same-named branch
/// is dropped by hand.
pub(crate) const PR_BY_BRANCH_QUERY: &str = concat!(
    "\nquery($owner:String!,$repo:String!,$branch:String!){\n  repository(owner:$owner,name:$repo){\n    pullRequests(headRefName:$branch, first:20, orderBy:{field:CREATED_AT,direction:DESC}){\n      nodes{ ",
    pr_summary_fields!(),
    " closedAt headRepositoryOwner{ login } }\n    }\n  }\n}"
);

pub(crate) const PR_STATUS_QUERY: &str = concat!(
    "\nquery($owner:String!,$repo:String!,$number:Int!){\n  repository(owner:$owner,name:$repo){\n    pullRequest(number:$number){ ",
    pr_status_fields!(),
    " }\n  }\n}"
);

pub(crate) const PR_REVIEWS_QUERY: &str = concat!(
    "\nquery($owner:String!,$repo:String!,$number:Int!){\n  repository(owner:$owner,name:$repo){\n    pullRequest(number:$number){ ",
    pr_review_fields!(),
    " }\n  }\n}"
);

/// GraphQL's label filter matches any listed label; REST's matches all of them.
/// The caller narrows to all, so a page of OR matches can hold fewer than 50.
pub(crate) const REPO_ISSUES_QUERY: &str = concat!(
    "\nquery($owner:String!,$repo:String!,$states:[IssueState!],$filterBy:IssueFilters){\n  repository(owner:$owner,name:$repo){\n    issues(first:50, states:$states, filterBy:$filterBy,\n           orderBy:{field:CREATED_AT,direction:DESC}){\n      nodes{ ",
    issue_fields!(),
    " }\n    }\n  }\n}"
);

/// `issueOrPullRequest`, so a PR number can be refused rather than read as missing.
pub(crate) const ISSUE_DETAIL_QUERY: &str = concat!(
    "\nquery($owner:String!,$repo:String!,$number:Int!){\n  repository(owner:$owner,name:$repo){\n    issueOrPullRequest(number:$number){\n      __typename\n      ... on Issue { ",
    issue_fields!(),
    " body thread: comments(first:100){ nodes{ body createdAt author{ login } } } }\n    }\n  }\n}"
);

pub(crate) const REPO_ISSUE_META_QUERY: &str = "
query($owner:String!,$repo:String!){
  repository(owner:$owner,name:$repo){
    labels(first:100){ nodes{ name color } pageInfo{ hasNextPage } }
    assignableUsers(first:100){ nodes{ login } pageInfo{ hasNextPage } }
  }
}";

pub(crate) const RESOLVE_PR_NODE_ID_QUERY: &str =
    "query($owner:String!,$repo:String!,$number:Int!){
        repository(owner:$owner,name:$repo){ pullRequest(number:$number){ id } }
      }";

pub(crate) const VIEWED_FILES_QUERY: &str =
    "query($owner:String!,$repo:String!,$number:Int!,$cursor:String){
          repository(owner:$owner,name:$repo){
            pullRequest(number:$number){
              files(first:100, after:$cursor){
                nodes{ path viewerViewedState }
                pageInfo{ hasNextPage endCursor }
              }
            }
          }
        }";

pub(crate) const MARK_READY_MUTATION: &str = "mutation($id:ID!){
        markPullRequestReadyForReview(input:{pullRequestId:$id}){ clientMutationId }
      }";

pub(crate) const MERGE_MUTATION: &str = "mutation($id:ID!,$method:PullRequestMergeMethod!,$head:GitObjectID!){
        mergePullRequest(input:{pullRequestId:$id, mergeMethod:$method, expectedHeadOid:$head}){ clientMutationId }
      }";

pub(crate) const ENABLE_AUTO_MERGE_MUTATION: &str = "mutation($id:ID!,$method:PullRequestMergeMethod!,$head:GitObjectID!){
        enablePullRequestAutoMerge(input:{pullRequestId:$id, mergeMethod:$method, expectedHeadOid:$head}){ clientMutationId }
      }";

pub(crate) const DISABLE_AUTO_MERGE_MUTATION: &str = "mutation($id:ID!){
        disablePullRequestAutoMerge(input:{pullRequestId:$id}){ clientMutationId }
      }";

pub(crate) const ADD_COMMENT_MUTATION: &str = "mutation($id:ID!,$body:String!){
        addComment(input:{subjectId:$id, body:$body}){ clientMutationId }
      }";

pub(crate) const CLOSE_PR_MUTATION: &str = "mutation($id:ID!){
        closePullRequest(input:{pullRequestId:$id}){ clientMutationId }
      }";

pub(crate) const MARK_FILE_VIEWED_MUTATION: &str = "mutation($id:ID!,$path:String!){
          markFileAsViewed(input:{pullRequestId:$id, path:$path}){ clientMutationId }
        }";

pub(crate) const UNMARK_FILE_VIEWED_MUTATION: &str = "mutation($id:ID!,$path:String!){
          unmarkFileAsViewed(input:{pullRequestId:$id, path:$path}){ clientMutationId }
        }";

pub(crate) const REPLY_TO_THREAD_MUTATION: &str = "mutation($id:ID!,$body:String!){
        addPullRequestReviewThreadReply(input:{pullRequestReviewThreadId:$id, body:$body}){
          comment{ id }
        }
      }";

pub(crate) const RESOLVE_THREAD_MUTATION: &str =
    "mutation($id:ID!){ resolveReviewThread(input:{threadId:$id}){ thread{ id } } }";

pub(crate) const UNRESOLVE_THREAD_MUTATION: &str =
    "mutation($id:ID!){ unresolveReviewThread(input:{threadId:$id}){ thread{ id } } }";

/// Same-named branches a batched branch read looks through for the one in the
/// repo itself. Each one costs its checks and reviews, so this stays far below
/// the single lookup's 20: a fork's branch has to be among a repo's five newest
/// PRs on that name to crowd out the real one.
const BRANCH_POLL_CANDIDATES: usize = 5;

/// The alias each ref's answer comes back under in a batched poll query.
pub(crate) fn poll_alias(i: usize) -> String {
    format!("p{i}")
}

fn number_ref_decls(count: usize) -> String {
    (0..count)
        .map(|i| format!("$o{i}:String!,$r{i}:String!,$n{i}:Int!"))
        .collect::<Vec<_>>()
        .join(",")
}

/// One operation that fetches every ref by alias, so N PRs cost one request rather than N.
pub(crate) fn build_pr_lookup_query(count: usize, fields: &str) -> String {
    let lookups = (0..count)
        .map(|i| format!("pr{i}: repository(owner:$o{i},name:$r{i}){{ pullRequest(number:$n{i}){{ {fields} }} }}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "query($viewer:String!,{}){{\n{lookups}\n}}",
        number_ref_decls(count)
    )
}

/// One aliased query for each PR's base and head branch.
pub(crate) fn build_branch_lookup_query(count: usize) -> String {
    let fields = (0..count)
        .map(|i| {
            format!(
                "pr{i}: repository(owner:$o{i},name:$r{i}){{ pullRequest(number:$n{i}){{ baseRefName headRefName isCrossRepository }} }}"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("query({}){{\n{fields}\n}}", number_ref_decls(count))
}

/// The checks of each numbered layer, in one request. The walk's steps select
/// up to ten candidates each, to skip fork PRs, so they leave the checks to this.
pub(crate) fn build_layer_checks_query(count: usize) -> String {
    let decls = (0..count)
        .map(|i| format!("$n{i}:Int!"))
        .collect::<Vec<_>>()
        .join(",");
    let fields = (0..count)
        .map(|i| format!("  k{i}: pullRequest(number:$n{i}){{ {STACK_CHECK_FIELDS} }}"))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "query($owner:String!,$repo:String!,{decls}){{\n repository(owner:$owner,name:$repo){{\n{fields}\n }}\n}}"
    )
}

/// Asks, for each adjacent pair of branches in the stack, how many commits the
/// upper one is missing from the lower: the whole of "does this layer need
/// restacking", for the entire stack in one round trip.
pub(crate) fn build_behind_query(count: usize) -> String {
    let decls = (0..count)
        .map(|i| format!("$b{i}:String!,$h{i}:String!"))
        .collect::<Vec<_>>()
        .join(",");
    let fields = (0..count)
        .map(|i| {
            format!("  c{i}: ref(qualifiedName:$b{i}){{ compare(headRef:$h{i}){{ behindBy }} }}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "query($owner:String!,$repo:String!,{decls}){{\n repository(owner:$owner,name:$repo){{\n{fields}\n }}\n}}"
    )
}

/// The rules on each branch that the merge queue reports on — classic branch
/// protection and rulesets both — and the open PRs whose head it is, which
/// makes a PR based on it a layer of a stack. `ref` takes a qualified name
/// (`refs/heads/...`) so a tag of the same name can't answer instead.
pub(crate) fn build_base_branch_query(count: usize) -> String {
    let decls = (0..count)
        .map(|i| format!("$o{i}:String!,$r{i}:String!,$b{i}:String!"))
        .collect::<Vec<_>>()
        .join(",");
    let fields = (0..count)
        .map(|i| {
            format!(
                "b{i}: repository(owner:$o{i},name:$r{i}){{ ref(qualifiedName:$b{i}){{ \
                 branchProtectionRule{{ requiresCommitSignatures requiresCodeOwnerReviews }} \
                 rules(first:100){{ nodes{{ type parameters{{ ... on PullRequestParameters {{ requireCodeOwnerReview }} }} }} }} \
                 associatedPullRequests(states:[OPEN], first:10){{ nodes{{ number headRefName isCrossRepository }} }} }} }}"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("query({decls}){{\n{fields}\n}}")
}

/// GitHub's own verdict on whether each PR can merge, and the head it judged.
pub(crate) fn build_merge_state_query(count: usize) -> String {
    let fields = (0..count)
        .map(|i| {
            format!(
                "m{i}: repository(owner:$o{i},name:$r{i}){{ pullRequest(number:$n{i}){{ mergeStateStatus headRefOid isMergeQueueEnabled }} }}"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("query({}){{\n{fields}\n}}", number_ref_decls(count))
}

/// One aliased query reading the PRs on each branch.
pub(crate) fn build_branch_poll_query(count: usize) -> String {
    let decls = (0..count)
        .map(|i| format!("$o{i}:String!,$r{i}:String!,$b{i}:String!"))
        .collect::<Vec<_>>()
        .join(",");
    let fields = (0..count)
        .map(|i| {
            format!(
                "{}: repository(owner:$o{i},name:$r{i}){{ pullRequests(headRefName:$b{i}, first:{BRANCH_POLL_CANDIDATES}, orderBy:{{field:CREATED_AT,direction:DESC}}){{ nodes{{ headRepositoryOwner{{ login }} {PR_POLL_FIELDS} }} }} }}",
                poll_alias(i)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("query({decls}){{\n{fields}\n}}")
}

/// One aliased query reading each known PR by number.
pub(crate) fn build_number_poll_query(count: usize) -> String {
    let fields = (0..count)
        .map(|i| {
            format!(
                "{}: repository(owner:$o{i},name:$r{i}){{ pullRequest(number:$n{i}){{ {PR_POLL_FIELDS} }} }}",
                poll_alias(i)
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("query({}){{\n{fields}\n}}", number_ref_decls(count))
}

/// Open issues oldest first, with what a factory feeder checks before it
/// trusts one: who opened it, who edited its body, and the timeline events
/// that change its text, labels or origin (renames, labels, transfers and
/// conversions from a draft or project note). Each list carries its total, so
/// a caller can tell a complete history from the first page of a long one.
pub(crate) const FEED_CANDIDATES_QUERY: &str = "
query($owner:String!,$repo:String!,$labels:[String!],$cursor:String){
  repository(owner:$owner,name:$repo){
    databaseId
    issues(first:50, after:$cursor, states:[OPEN], filterBy:{labels:$labels},
           orderBy:{field:CREATED_AT,direction:ASC}){
      pageInfo{ hasNextPage endCursor }
      nodes{
        number title body url createdAt lastEditedAt
        labels(first:100){ totalCount nodes{ name } }
        author{ __typename login ... on User{ databaseId } ... on Bot{ databaseId } }
        userContentEdits(first:50){
          totalCount
          nodes{ editor{ __typename ... on User{ databaseId } ... on Bot{ databaseId } } }
        }
        timelineItems(first:100, itemTypes:[RENAMED_TITLE_EVENT, LABELED_EVENT,
            TRANSFERRED_EVENT, CONVERTED_FROM_DRAFT_EVENT, CONVERTED_NOTE_TO_ISSUE_EVENT]){
          totalCount
          nodes{
            __typename
            ... on RenamedTitleEvent{ actor{ __typename ... on User{ databaseId } ... on Bot{ databaseId } } }
            ... on LabeledEvent{ label{ name } actor{ __typename ... on User{ databaseId } ... on Bot{ databaseId } } }
          }
        }
      }
    }
  }
}";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spells_the_page_size_into_the_thread_queries() {
        let page = format!("reviewThreads(first:{REVIEW_THREAD_PAGE_SIZE}");
        assert!(PR_DETAIL_QUERY.contains(&page));
        assert!(REVIEW_THREADS_PAGE_QUERY.contains(&page));
    }

    // The parser reads a field nobody asked for as "no such rule".
    #[test]
    fn asks_for_what_judging_a_bypass_reads() {
        assert!(PR_DETAIL_QUERY.contains("viewerCanMergeAsAdmin"));
        assert!(PR_DETAIL_QUERY.contains("isMergeQueueEnabled"));
        for field in [
            "viewerCanMergeAsAdmin",
            "isMergeQueueEnabled",
            "mergeStateStatus",
            "reviewDecision",
            "requiresCommitSignatures",
            "requiresCodeOwnerReviews",
            "requiresConversationResolution",
            "requiresLinearHistory",
            "requiresDeployments",
            "requireLastPushApproval",
            "lockBranch",
            "restrictsPushes",
            "requiresStatusChecks",
            "requiresStrictStatusChecks",
            "requiredStatusCheckContexts",
            "requireCodeOwnerReview ",
            "requiredReviewThreadResolution",
            "allowedMergeMethods",
            "requiredReviewers",
            "strictRequiredStatusChecksPolicy",
            "requiredStatusChecks{",
        ] {
            assert!(MERGE_BYPASS_QUERY.contains(field), "{field}");
        }
    }

    #[test]
    fn builds_the_batched_queries_from_indexes_only() {
        assert_eq!(
            build_branch_lookup_query(1),
            "query($o0:String!,$r0:String!,$n0:Int!){\npr0: repository(owner:$o0,name:$r0){ pullRequest(number:$n0){ baseRefName headRefName isCrossRepository } }\n}"
        );
        assert!(
            build_behind_query(2)
                .contains("c1: ref(qualifiedName:$b1){ compare(headRef:$h1){ behindBy } }")
        );
        assert!(build_branch_poll_query(1).contains("first:5,"));
    }
}
