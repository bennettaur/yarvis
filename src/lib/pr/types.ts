/**
 * Provider-neutral pull-request shapes for the frontend. Identity lives in a
 * discriminated `PrRef`, so one set of components renders PRs from either
 * GitHub or Azure DevOps.
 */

export type Provider = "github" | "azure";

/** Discriminated PR identity. The org is implicit (server config) for Azure. */
export type PrRef =
  | { provider: "github"; owner: string; repo: string; number: number }
  | { provider: "azure"; org: string; project: string; repo: string; prId: number };

export interface PrSummary {
  ref: PrRef;
  title: string;
  url: string;
  author: string;
  draft: boolean;
  state: string;
  createdAt: string;
  updatedAt: string;
  /**
   * The branch this PR targets, when the list that produced this summary looked
   * it up. It is how a list spots a stack.
   */
  baseRef?: string;
  /** The branch this PR merges from. Unset for a PR from a fork. */
  headRef?: string;
}

export interface PrStatus {
  mergeable: boolean | null;
  mergeableState: string;
  /** The PR's head commit, so a poll can notice a push without reading the whole PR. */
  headSha: string | null;
  checks: { total: number; success: number; failure: number; pending: number };
}

/**
 * A PR the user has engaged with, plus their own footprint on it. Backs the
 * "Reviewing" list, where a merged PR or the user's own approval means the
 * review is done.
 */
export interface PrInvolvement {
  summary: PrSummary;
  merged: boolean;
  /** The user's submitted review verdicts, oldest first. */
  myReviewStates: ReviewerState[];
}

/** The "Reviewing" list, split into work still owed and work that has landed. */
export interface ReviewingList {
  inProgress: PrInvolvement[];
  complete: PrInvolvement[];
}

/** User configuration for the GitHub PR dashboard (mirrors the server shape). */
export interface GhPrConfig {
  /** GitHub search driving the "Needs review" list. */
  reviewQuery: string;
  /** How far back the "Reviewing" list looks for PRs the user has touched. */
  reviewingLookbackDays: number;
}

/** Which file of a diff a line belongs to: the base ("LEFT") or the head ("RIGHT"). */
export type DiffSide = "LEFT" | "RIGHT";

/**
 * One comment in a review thread. `id` is the provider's own: a GraphQL node id
 * on GitHub, the comment's number within its thread on Azure.
 */
export interface ReviewComment {
  id: string;
  author: string;
  body: string;
  createdAt: string;
  url?: string;
}

/**
 * A review thread, provider-neutral (mirrors the server's `ReviewThread`).
 * `line` is the last line of the range on `side`; a multi-line thread also has
 * `startLine` on `startSide`, which GitHub lets differ from `side`. A thread
 * the provider can no longer place on the current diff has a null `line`.
 */
export interface ReviewThread {
  id: string;
  path: string | null;
  line: number | null;
  startLine?: number;
  startSide?: DiffSide;
  side: DiffSide;
  isResolved: boolean;
  isOutdated: boolean;
  canReply: boolean;
  /** Whether the viewer may mark the thread resolved. */
  canResolve: boolean;
  /** Whether the viewer may reopen the thread once it is resolved. */
  canUnresolve: boolean;
  comments: ReviewComment[];
}

export interface CheckItem {
  name: string;
  status: string;
  conclusion: string | null;
  url: string | null;
  /** GitHub's id for a check run; for an Actions check, also its job's id. */
  checkRunId?: number;
}

/**
 * Provider-neutral reviewer verdict. `pending` covers both "requested but not
 * yet reviewed" and "vote reset"; `isRequested` distinguishes an outstanding
 * request from a review that was submitted and then dismissed.
 */
export type ReviewerState =
  | "approved"
  | "changes_requested"
  | "commented"
  | "pending"
  | "dismissed";

export interface Reviewer {
  login: string;
  state: ReviewerState;
  isRequested: boolean;
}

/** A merge strategy the repo allows, in GitHub's GraphQL vocabulary. */
export type MergeMethod = "MERGE" | "SQUASH" | "REBASE";

/** What merging a PR past its branch rules would skip, as the server judged it at `headSha`. */
export interface MergeBypassOffer {
  headSha: string;
  baseRef: string;
  mergeMethods: MergeMethod[];
  /** One line per rule the merge skips; never empty. */
  rules: string[];
}

export interface PrDetail {
  number: number;
  title: string;
  body: string;
  state: string;
  draft: boolean;
  author: string;
  baseRef: string;
  headRef: string;
  /** True when `headRef` lives in a fork rather than in the repo the PR targets. */
  fromFork: boolean;
  /**
   * Commit the PR currently points at. Anchors anything derived from the code
   * as it stands right now — expanded file context, generated review material —
   * so a later push can be detected as having moved the ground underneath it.
   * Empty when the provider hasn't reported one yet.
   */
  headSha: string;
  additions: number;
  deletions: number;
  mergeable: string;
  /**
   * True when the head branch conflicts with the base (GitHub's CONFLICTING or
   * DIRTY, Azure's `conflicts`). Narrower than `mergeable` not being
   * MERGEABLE, which on Azure also covers a merge a branch policy rejected.
   */
  hasConflicts: boolean;
  /**
   * Merge methods the repo permits, so the UI only offers valid ones. Empty
   * when the provider doesn't expose them (Azure) — merge buttons stay hidden.
   */
  mergeMethods: MergeMethod[];
  /** True when auto-merge is already armed on the PR. */
  autoMergeEnabled: boolean;
  /** Viewer may arm auto-merge (repo allows it, viewer has permission). */
  canEnableAutoMerge: boolean;
  /** Viewer may cancel an already-armed auto-merge. */
  canDisableAutoMerge: boolean;
  /** Branch rules block the merge and GitHub says the viewer may merge past them. Never on Azure. */
  canBypassRules: boolean;
  checks: CheckItem[];
  /** True when the token was refused some of `checks`; see `ChecksList`. */
  checksUnavailable?: boolean;
  reviewThreads: ReviewThread[];
  /** True when the PR has more review threads than `reviewThreads` holds. */
  reviewThreadsTruncated?: boolean;
  /**
   * Comments on the PR itself rather than on a line, oldest first. GitHub
   * only: Azure's general comments are threads with no file, in `reviewThreads`.
   */
  conversation?: ReviewComment[];
  /** True when the PR has more conversation comments than `conversation` holds. */
  conversationTruncated?: boolean;
  /** Requested reviewers plus anyone who has already submitted a review. */
  reviewers: Reviewer[];
  /**
   * The viewer's own standing review, so the review buttons can show a verdict
   * already given instead of offering it again. `pending` when the viewer has
   * not reviewed or has been asked to look again. Absent when the provider
   * could not say who the viewer is.
   */
  viewerReview?: ReviewerState;
}

export interface PrFile {
  filename: string;
  status: string;
  additions: number;
  deletions: number;
  patch: string | null;
}

/**
 * A pull request's changed files and the commit they were read at. `headSha`
 * is null when a push landed mid-read, or the provider didn't name one.
 * `incomplete` is set when the provider stopped listing before the last file
 * (GitHub lists at most 3,000). `outdatedServer` is set when `headSha` is null
 * because the server is too old to send it, which no reload helps.
 */
export interface PrFileSet {
  headSha: string | null;
  files: PrFile[];
  incomplete: boolean;
  outdatedServer?: boolean;
}

/**
 * A line comment the user wants to post. A multi-line comment names its first
 * line in `startLine`; `line` is always the last.
 */
/**
 * The commits the page was showing when the user reviewed or commented. Sent
 * along so the server records the review at what was looked at — the "since
 * your last review" starting point — rather than wherever the PR has moved to.
 */
export interface SeenCommits {
  headSha?: string | null;
  baseSha?: string | null;
  mergeBaseSha?: string | null;
}

export interface NewComment {
  path: string;
  line: number;
  body: string;
  /** Defaults to the new ("RIGHT") file. A range stays on this side. */
  side?: DiffSide;
  startLine?: number;
}

/** Where a posted review comment landed: on its lines, or on the whole file. */
export type CommentPlacement = "line" | "file";

export interface PostedCommentResult {
  ok: boolean;
  /**
   * "file" when GitHub refused the lines because they aren't part of the diff,
   * and the comment went on the whole file instead. Azure never sets it.
   */
  placement?: CommentPlacement;
}

/** Why a PR in the ready-to-merge queue can't merge yet; `label` is the server's text. */
export interface MergeBlocker {
  kind: string;
  label: string;
}

/** One of the user's open PRs, judged for the ready-to-merge queue. GitHub only. */
export interface MergeQueueEntry {
  summary: PrSummary;
  /** The commit the verdict is about; a merge from the queue is pinned to it. */
  headSha: string;
  mergeMethod: MergeMethod | null;
  ready: boolean;
  blockers: MergeBlocker[];
  /** The open PR this one is stacked on. */
  stackedOn?: number;
}

export interface MergeQueue {
  /** Ready PRs first, oldest first (the order "Merge all" takes), then the rest. */
  entries: MergeQueueEntry[];
  /** The user has more open PRs than the queue read. */
  truncated: boolean;
}

/** What a "Merge all" did: the PRs it merged, and the one it stopped at, if any. */
export interface QueueMergeResult {
  merged: PrRef[];
  stopped: { ref: PrRef; reason: string } | null;
}

/** A saved GitHub search (free-text query). */
export interface GhFilter {
  id: string;
  name: string;
  query: string;
  createdAt: string;
}

/** A saved Azure DevOps search (structured scope + optional project). */
export interface AzFilter {
  id: string;
  name: string;
  scope: "mine" | "review";
  project: string | null;
  createdAt: string;
}

/** A starred PR, normalized to its ref plus display fields. */
export interface StarredPr {
  ref: PrRef;
  title: string | null;
  url: string | null;
}

/**
 * One pull request's place in a stack — a chain of PRs where each targets the
 * one below it, so each layer's diff is only its own change. Mirrors the
 * server's `StackEntry`.
 */
export interface StackEntry {
  ref: PrRef;
  /** Zero for a branch `gh stack` tracks that has no pull request yet. */
  number: number;
  title: string;
  url: string;
  /** Branch this layer targets — the head of the layer below, or the trunk. */
  baseRef: string;
  headRef: string;
  /** The layer's head commit as GitHub reported it; empty when unknown. */
  headSha?: string;
  /** "open" | "closed" | "merged", or "none" for a branch with no PR. */
  state: string;
  merged: boolean;
  draft: boolean;
  queued: boolean;
  checks: { total: number; success: number; failure: number; pending: number };
  reviewDecision: "approved" | "changes_requested" | "review_required" | null;
  /** True for the pull request the stack was looked up from. */
  isCurrent: boolean;
  /** The layer below has moved; this branch needs restacking onto it. */
  needsUpdate: boolean;
  /**
   * False when the provider couldn't be reached for this layer, so its checks
   * and review verdict are unknown rather than empty. Without it a layer nobody
   * could read renders as a clean pull request awaiting review.
   */
  statusKnown: boolean;
}

/**
 * A pull request's stack, bottom (closest to the trunk) first.
 *
 * GitHub exposes no stack API — stacks are a `gh stack` CLI feature — so one is
 * reconstructed by walking base/head branch names through the ordinary
 * pull-request API, which needs no checkout and also finds hand-built stacks.
 * A workspace additionally runs the CLI; see `server/crates/yarvis-server/src/features/workspaces/stack.rs`.
 */
export interface PrStack {
  trunk: string;
  entries: StackEntry[];
  /** GitHub's repository-scoped stack number, when `gh stack` reported one. */
  stackNumber: number | null;
  /** True when the walk hit its depth cap, so layers are missing from `entries`. */
  truncated: boolean;
}
