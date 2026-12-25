/**
 * Provider dispatch for operations addressed by a {@link PrRef}. Each function
 * routes to the GitHub or Azure transport based on `ref.provider`, so the PR
 * components stay provider-agnostic.
 */

import {
  azAddStar,
  azFileContent,
  azMarkReady,
  azPostComment,
  azPrDetail,
  azPrFileDiff,
  azPrFiles,
  azPrStatus,
  azPrSummary,
  azRemoveStar,
  azReplyToThread,
  azSetThreadResolved,
  azSubmitVote,
} from "./azure";
import {
  ghAddStar,
  ghClosePr,
  ghDisableAutoMerge,
  ghEnableAutoMerge,
  ghFileContent,
  ghMarkReady,
  ghMergeBypass,
  ghMergePastRules,
  ghMergePr,
  ghPostComment,
  ghPrDetail,
  ghPrFiles,
  ghPrStatus,
  ghPrSummary,
  ghRemoveStar,
  ghReplyToThread,
  ghSetThreadResolved,
  ghSubmitReview,
} from "./github";
import { FULL_SHA } from "./ref";
import type {
  MergeBypassOffer,
  MergeMethod,
  NewComment,
  PostedCommentResult,
  PrDetail,
  PrFile,
  PrFileSet,
  PrRef,
  PrStatus,
  PrSummary,
  ReviewThread,
  SeenCommits,
} from "./types";

/** The list-row summary for one PR the user named rather than picked from a list. */
export const fetchPrSummary = (ref: PrRef): Promise<PrSummary> =>
  ref.provider === "github" ? ghPrSummary(ref) : azPrSummary(ref);

export const fetchPrStatus = (ref: PrRef): Promise<PrStatus> =>
  ref.provider === "github" ? ghPrStatus(ref) : azPrStatus(ref);

export const fetchPrDetail = (ref: PrRef): Promise<PrDetail> =>
  ref.provider === "github" ? ghPrDetail(ref) : azPrDetail(ref);

export const fetchPrFiles = (ref: PrRef): Promise<PrFileSet> =>
  ref.provider === "github" ? ghPrFiles(ref) : azPrFiles(ref);

/**
 * One file's diff. GitHub returns patches in the file list, so the file is
 * already complete and no request is made. Azure builds the patch on demand,
 * at `sha`, the commit of the list the file came from.
 */
export const fetchPrFileDiff = (ref: PrRef, file: PrFile, sha: string | null): Promise<PrFile> =>
  ref.provider === "github" ? Promise.resolve(file) : azPrFileDiff(ref, file.filename, sha);

/**
 * A file's full text at a commit, used to reveal the unchanged code a patch
 * leaves out. The commit comes from the PR detail the caller already loaded.
 */
export const fetchPrFileContent = (ref: PrRef, path: string, sha: string): Promise<string> =>
  (ref.provider === "github" ? ghFileContent(ref, path, sha) : azFileContent(ref, path, sha)).then(
    (r) => r.content,
  );

/** The request fields for `seen`, leaving out anything that isn't a full sha. */
export function seenFields(seen: SeenCommits | undefined): Record<string, string> {
  const out: Record<string, string> = {};
  for (const key of ["headSha", "baseSha", "mergeBaseSha"] as const) {
    const sha = seen?.[key];
    if (sha && FULL_SHA.test(sha)) out[key] = sha;
  }
  return out;
}

/** Posts a line comment; `seen` is what the page showed, recorded as where the user reviewed. */
export const postPrComment = (
  ref: PrRef,
  comment: NewComment,
  seen?: SeenCommits,
): Promise<PostedCommentResult> => {
  const body = { ...comment, ...seenFields(seen) };
  return ref.provider === "github" ? ghPostComment(ref, body) : azPostComment(ref, body);
};

/** An Azure comment id as the number Azure gave it, or undefined when there isn't one. */
function azureCommentId(id: string | undefined): number | undefined {
  return id && /^\d+$/.test(id) ? Number(id) : undefined;
}

/**
 * Replies to a review thread. Azure threads a reply under a parent comment: the
 * thread's first one, named when its id is known and otherwise left to the
 * server's default.
 */
export const replyToPrThread = (
  ref: PrRef,
  thread: Pick<ReviewThread, "id" | "comments">,
  body: string,
): Promise<{ ok: boolean }> =>
  ref.provider === "github"
    ? ghReplyToThread(ref, thread.id, body)
    : azReplyToThread(ref, thread.id, body, azureCommentId(thread.comments[0]?.id));

export const setPrThreadResolved = (
  ref: PrRef,
  threadId: string,
  resolved: boolean,
): Promise<{ ok: boolean }> =>
  ref.provider === "github"
    ? ghSetThreadResolved(ref, threadId, resolved)
    : azSetThreadResolved(ref, threadId, resolved);

export const addStar = (ref: PrRef, title?: string | null, url?: string | null) =>
  ref.provider === "github" ? ghAddStar(ref, title, url) : azAddStar(ref, title, url);

export const removeStar = (ref: PrRef) =>
  ref.provider === "github" ? ghRemoveStar(ref) : azRemoveStar(ref);

/**
 * A provider-neutral review action. `approve` and `request_changes` map to the
 * provider's native vocabulary; `publish` lifts a draft to ready-for-review.
 */
export type ReviewAction = "publish" | "approve" | "request_changes";

/**
 * Apply a review action to a PR. The optional `body` is shown to the PR author
 * — required on `request_changes` for both providers (the server enforces it,
 * but the UI should also gate the button).
 */
export async function applyReviewAction(
  ref: PrRef,
  action: ReviewAction,
  body?: string,
  seen?: SeenCommits,
): Promise<void> {
  if (ref.provider === "github") {
    if (action === "publish") {
      await ghMarkReady(ref);
      return;
    }
    const event = action === "approve" ? "APPROVE" : "REQUEST_CHANGES";
    await ghSubmitReview(ref, event, body, seenFields(seen));
    return;
  }
  if (action === "publish") {
    await azMarkReady(ref);
    return;
  }
  // Azure votes are numeric: 10 = approved, -10 = rejected.
  const vote = action === "approve" ? 10 : -10;
  await azSubmitVote(ref, vote, body, seenFields(seen));
}

/**
 * Merge / auto-merge are GitHub-only for now — Azure's completion flow isn't
 * wired up, and its PR detail reports no merge methods, so the UI never offers
 * these on an Azure PR. The dispatch guards the boundary regardless.
 */
function requireGithub(ref: PrRef, action = "merge"): void {
  if (ref.provider !== "github") {
    throw new Error(`${action} is only supported for GitHub pull requests`);
  }
}

export function mergePr(
  ref: PrRef,
  method: MergeMethod,
  headSha: string,
): Promise<{ ok: boolean }> {
  requireGithub(ref);
  return ghMergePr(ref, method, headSha);
}

/** What merging the PR past its branch rules would skip. Refused when GitHub doesn't offer it. */
export async function getMergeBypass(ref: PrRef): Promise<MergeBypassOffer> {
  requireGithub(ref);
  return ghMergeBypass(ref);
}

/** Merges past the branch rules. `confirmed` is the offer the user was shown and agreed to. */
export async function mergePastRules(
  ref: PrRef,
  method: MergeMethod,
  confirmed: MergeBypassOffer,
): Promise<{ ok: boolean }> {
  requireGithub(ref);
  return ghMergePastRules(ref, method, confirmed);
}

export function enableAutoMerge(
  ref: PrRef,
  method: MergeMethod,
  headSha: string,
): Promise<{ ok: boolean }> {
  requireGithub(ref);
  return ghEnableAutoMerge(ref, method, headSha);
}

export function disableAutoMerge(ref: PrRef): Promise<{ ok: boolean }> {
  requireGithub(ref);
  return ghDisableAutoMerge(ref);
}

/** Closes the PR without merging. GitHub-only, like merge; a blank comment posts nothing. */
export function closePr(ref: PrRef, comment?: string): Promise<{ ok: boolean }> {
  requireGithub(ref, "closing");
  return ghClosePr(ref, comment);
}
