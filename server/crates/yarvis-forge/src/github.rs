//! The GitHub client: REST and GraphQL, rate limits, errors and the device
//! sign-in flow.

pub mod app;
mod client;
pub mod config;
pub mod device_flow;
mod endpoints;
pub mod errors;
mod json;
mod queries;
mod rate_limit;
mod shapes;
mod transport;

#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;

pub use client::{
    ActionsJob, ActionsStep, AllPrFiles, ApprovalReview, ApprovalTarget, BaseBranchFacts,
    BatchResult, BranchCommit, BranchRef, CheckOutcome, ChecksRollup, CodeHit, CommentPlacement,
    CommentReview, CommitOnBranch, CreatedPr, DirEntry, FactoryPrState, GitCommit, GithubClient,
    IssueCommentRef, IssueUpdate, MergeBypass, MergeCandidate, MergeCandidateSearch, MergeState,
    Mergeability, NewPullRequest, POLL_BATCH_SIZE, PolledPr, PostedComment, PrFilesAtHead,
    PrNumberRef, PrReviewState, RepoIssuesFilter, RequiredCheck, RequiredCheckState, RevertPr,
    ReviewCandidate, ReviewContribution, ReviewContributions, ReviewEvent, ReviewLineComment,
    SubmittedReview, create_github_client, has_every_label,
};
pub use endpoints::{GithubConfig, GithubEndpoints};
pub use errors::{ClientError, FailureReason, GithubError, GraphqlErrorEntry};
pub use shapes::{
    encode_repo_path, fork_qualified, review_external_id, summarize_check_items, summarize_checks,
    summarize_commit_statuses, summarize_review_decision, to_issue_detail, to_issue_summary,
    to_pr_detail, to_pr_summary, to_review_thread, to_stack_entry,
};
