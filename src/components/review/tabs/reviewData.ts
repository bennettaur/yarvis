import { useCallback, useMemo, useState } from "react";
import { refKey } from "../../../lib/pr/ref";
import type { PrRef } from "../../../lib/pr/types";
import { listViewed, markManyViewed, setViewed } from "../../../lib/pr/viewed";
import {
  cachedFetch,
  invalidate,
  PROVIDER_FRESHNESS,
  primeCache,
  type Resource,
  SIDECAR_FRESHNESS,
  useCachedResource,
} from "../../../lib/resourceCache";
import {
  type ReviewFileContent,
  type ReviewFileDiff,
  type ReviewTree,
  type ReviewWorkspacePr,
  reviewFile,
  reviewFileDiff,
  reviewTree,
} from "../../../lib/reviewWorkspaces/api";
import {
  AT_COMMIT,
  changedFilesKey,
  reviewWorkspacePrefix,
  useReviewChangedFiles,
} from "../../../lib/reviewWorkspaces/cache";
import {
  type DecisionChecksState,
  getDecisionChecks,
} from "../../../lib/reviewWorkspaces/decisionChecks";
import {
  listReviewDrafts,
  type ReviewDraft,
  type ReviewDrafts,
} from "../../../lib/reviewWorkspaces/drafts";
import {
  type FeedbackInput,
  type ReportFeedback,
  saveVerificationFeedback,
  verificationFeedback,
} from "../../../lib/reviewWorkspaces/feedback";
import {
  getMutationTesting,
  type MutationTestingState,
} from "../../../lib/reviewWorkspaces/mutation";
import { type LatestRereview, latestRereview } from "../../../lib/reviewWorkspaces/rereview";
import {
  type VerificationChecklist,
  type VerificationEvidence,
  type VerificationMustRead,
  type VerificationReport,
  type VerificationUpstack,
  verificationChecklist,
  verificationEvidence,
  verificationUpstack,
} from "../../../lib/reviewWorkspaces/verification";
import { type ModelSide, reviewUri } from "../editor";

// Re-exported so the tabs and trees reach every review read through this module.
export { changedFilesKey, useReviewChangedFiles };

/**
 * The review workspace's reads, all through `lib/resourceCache` so every tab
 * and tree naming the same PR shares one request, and a tab that remounts
 * paints from the cache rather than blank.
 */

type PrShas = Pick<ReviewWorkspacePr, "id" | "headSha" | "mergeBaseSha">;

export const treeKey = (pr: PrShas) =>
  pr.headSha ? `${reviewWorkspacePrefix(pr.id)}tree:${pr.headSha}` : null;

export function fileKey(pr: PrShas, path: string | null, side: ModelSide): string | null {
  const sha = side === "head" ? pr.headSha : pr.mergeBaseSha;
  return path && sha ? `${reviewWorkspacePrefix(pr.id)}file:${side}:${sha}:${path}` : null;
}

export function useReviewTree(workspaceId: string, pr: PrShas): Resource<ReviewTree> {
  const key = treeKey(pr);
  return useCachedResource(key, () => reviewTree(workspaceId, pr.id), AT_COMMIT);
}

export function fileDiffKey(pr: PrShas, path: string): string | null {
  return pr.headSha && pr.mergeBaseSha
    ? `${reviewWorkspacePrefix(pr.id)}diff:${pr.mergeBaseSha}..${pr.headSha}:${path}`
    : null;
}

/** One file's patch, from the merge-base to the head. */
export function useReviewFileDiff(
  workspaceId: string,
  pr: PrShas,
  path: string,
): Resource<ReviewFileDiff> {
  return useCachedResource(
    fileDiffKey(pr, path),
    () => reviewFileDiff(workspaceId, pr.id, path),
    AT_COMMIT,
  );
}

/** One side of a file; `path` null skips the read (an added file has no base). */
export function useReviewFile(
  workspaceId: string,
  pr: PrShas,
  path: string | null,
  side: ModelSide,
): Resource<ReviewFileContent> {
  const key = fileKey(pr, path, side);
  return useCachedResource(key, () => reviewFile(workspaceId, pr.id, path ?? "", side), AT_COMMIT);
}

export const verificationKey = (prId: string) => `${reviewWorkspacePrefix(prId)}verification`;

/** The PR's mutation-testing state: its latest pass and whether a new one may start. */
export const mutationKey = (prId: string) => `${reviewWorkspacePrefix(prId)}mutation`;

export function useMutationTesting(
  workspaceId: string,
  prId: string,
): Resource<MutationTestingState> {
  return useCachedResource(
    mutationKey(prId),
    () => getMutationTesting(workspaceId, prId),
    SIDECAR_FRESHNESS,
  );
}

/**
 * The claim ledger's newest result, and whether it holds at the head. An answer
 * about claims shows only while they are the newest, so this is part of the
 * decision checks' key.
 */
export function claimsResultKey(checklist: VerificationChecklist | null): string {
  const result = checklist?.items.find((i) => i.section === "claims")?.result;
  return result ? `${result.id}${result.current ? "" : " old"}` : "";
}

/** The repo's decision checks and their newest answers on the PR. */
export function useDecisionChecks(
  workspaceId: string,
  prId: string,
  claimsResult: string,
): Resource<DecisionChecksState> {
  return useCachedResource(
    `${reviewWorkspacePrefix(prId)}decision-checks:${claimsResult}`,
    () => getDecisionChecks(workspaceId, prId),
    SIDECAR_FRESHNESS,
  );
}

/** The PR's verification checklist. Not pinned to a commit: a run finishing changes it. */
export function useVerificationChecklist(
  workspaceId: string,
  prId: string,
): Resource<VerificationChecklist> {
  return useCachedResource(
    verificationKey(prId),
    () => verificationChecklist(workspaceId, prId),
    SIDECAR_FRESHNESS,
  );
}

/**
 * The PR's draft comments. The key carries the head, the report's newest
 * results and whether each holds there, so a push, a finished check or a kept
 * result reads them again: the server brings them in line with the report on
 * every read.
 */
export const draftsPrefix = (prId: string) => `${reviewWorkspacePrefix(prId)}drafts:`;

export function draftsKey(
  prId: string,
  headSha: string | null,
  checklist: VerificationChecklist | null,
): string {
  const results =
    checklist?.items
      .map(({ result }) => (result ? `${result.id}${result.current ? "" : " old"}` : ""))
      .join(",") ?? "";
  return `${draftsPrefix(prId)}${headSha ?? ""}:${results}`;
}

export function useReviewDrafts(
  workspaceId: string,
  prId: string,
  key: string,
): Resource<ReviewDrafts> {
  return useCachedResource(key, () => listReviewDrafts(workspaceId, prId), SIDECAR_FRESHNESS);
}

/** The PR's drafts read once, for a caller that isn't showing them; shares the hooks' cache. */
export async function readReviewDrafts(workspaceId: string, pr: PrShas): Promise<ReviewDraft[]> {
  const checklist = await cachedFetch(verificationKey(pr.id), () =>
    verificationChecklist(workspaceId, pr.id),
  );
  const key = draftsKey(pr.id, pr.headSha, checklist);
  return (await cachedFetch(key, () => listReviewDrafts(workspaceId, pr.id))).drafts;
}

/** What CI, scanners and bots said about the PR. A provider call, so held longer. */
export const evidenceKey = (prId: string) => `${reviewWorkspacePrefix(prId)}evidence`;

export function useVerificationEvidence(
  workspaceId: string,
  prId: string,
): Resource<VerificationEvidence> {
  return useCachedResource(
    evidenceKey(prId),
    () => verificationEvidence(workspaceId, prId),
    PROVIDER_FRESHNESS,
  );
}

/** The reviewer's feedback on the PR's report items. */
export const feedbackKey = (prId: string) => `${reviewWorkspacePrefix(prId)}verification-feedback`;

export function useVerificationFeedback(workspaceId: string, prId: string) {
  const key = feedbackKey(prId);
  const resource = useCachedResource(
    key,
    () => verificationFeedback(workspaceId, prId),
    SIDECAR_FRESHNESS,
  );
  const save = useCallback(
    async (input: FeedbackInput) => {
      const saved = await saveVerificationFeedback(workspaceId, prId, input);
      // With no list loaded yet there is nothing to add the row to: a list of
      // just this row would hide every other verdict, so read the whole list.
      if (resource.data === null) invalidate(key);
      else {
        primeCache<ReportFeedback[]>(key, (current) =>
          current === null ? [saved] : [saved, ...current.filter((f) => f.id !== saved.id)],
        );
      }
    },
    [workspaceId, prId, key, resource.data],
  );
  return { feedback: resource.data ?? [], save };
}

export const upstackKey = (prId: string) => `${reviewWorkspacePrefix(prId)}upstack`;

/** What the PRs stacked on this one change in it, read from the provider. */
export function useVerificationUpstack(
  workspaceId: string,
  prId: string,
): Resource<VerificationUpstack> {
  return useCachedResource(
    upstackKey(prId),
    () => verificationUpstack(workspaceId, prId),
    PROVIDER_FRESHNESS,
  );
}

/** The PR's "What's changed" summaries, for the range from `from` (the last review when null). */
export const rereviewKey = (prId: string, from: string | null) =>
  `${reviewWorkspacePrefix(prId)}rereview:${from ?? "last"}`;

/** The PR's latest re-review summary. Not pinned to a commit: a run finishing changes it. */
export function useLatestRereview(
  workspaceId: string,
  prId: string,
  from: string | null,
): Resource<LatestRereview> {
  return useCachedResource(
    rereviewKey(prId, from),
    () => latestRereview(workspaceId, prId, from ?? undefined),
    SIDECAR_FRESHNESS,
  );
}

/** Each section's newest result, whatever head it was made at. */
export function reportOf(checklist: VerificationChecklist | null): VerificationReport | null {
  return checklist?.report ?? null;
}

/** The must-read entry naming `path`, if the report lists it. */
export function mustReadFor(
  report: VerificationReport | null,
  path: string,
): VerificationMustRead | null {
  return report?.mustRead.find((entry) => entry.path === path) ?? null;
}

/** The must-read entries by path, for a tree marking many files at once. */
export function mustReadByPath(
  report: VerificationReport | null,
): ReadonlyMap<string, VerificationMustRead> {
  return new Map((report?.mustRead ?? []).map((entry) => [entry.path, entry]));
}

/**
 * The `review://` URI of a file at one side of a PR. Built in this one place
 * so every tab of a PR names a file the same way and shares its model.
 */
export function modelUri(ref: PrRef, side: ModelSide, path: string): string {
  return reviewUri(refKey(ref), side, path);
}

export const reviewViewedKey = (ref: PrRef) => `review-ws:viewed:${refKey(ref)}`;

export interface ReviewViewed {
  viewed: ReadonlySet<string>;
  /** False until the provider's list has arrived; writes wait for it. */
  ready: boolean;
  error: string | null;
  toggle: (path: string) => Promise<void>;
  /** Marks files viewed without unmarking any already marked. */
  markAllViewed: (paths: string[]) => Promise<void>;
}

/** `current` with `paths` added or removed, as the sorted list the cache holds. */
export function withViewed(
  current: readonly string[] | null,
  paths: readonly string[],
  viewed: boolean,
): string[] {
  const next = new Set(current ?? []);
  for (const p of paths) {
    if (viewed) next.add(p);
    else next.delete(p);
  }
  return [...next].sort();
}

/**
 * Which files the reviewer has marked viewed, shared by every tab and tree of
 * the PR: ticking a file in its diff ticks it in the tree at once. Held as a
 * sorted list rather than a `Set`, since the cache compares values by their
 * JSON and every `Set` serialises to `{}`.
 *
 * A write lands in the cache first and is rolled back if the provider refuses
 * it, the same optimism `usePrViewedFiles` has.
 */
export function useReviewViewed(ref: PrRef): ReviewViewed {
  const key = reviewViewedKey(ref);
  const resource = useCachedResource(
    key,
    async () => [...(await listViewed(ref))].sort(),
    PROVIDER_FRESHNESS,
  );
  const [writeError, setWriteError] = useState<string | null>(null);
  const viewed = useMemo(() => new Set(resource.data ?? []), [resource.data]);
  const ready = resource.data !== null;

  const write = useCallback(
    async (paths: string[], value: boolean, save: () => Promise<string[]>) => {
      if (paths.length === 0) return;
      setWriteError(null);
      primeCache<string[]>(key, (current) => withViewed(current, paths, value));
      const failed = await save();
      if (failed.length === 0) return;
      primeCache<string[]>(key, (current) => withViewed(current, failed, !value));
      setWriteError(
        failed.length === 1
          ? `Could not mark ${failed[0]} ${value ? "viewed" : "unviewed"}`
          : `Could not mark ${failed.length} files viewed`,
      );
    },
    [key],
  );

  const toggle = useCallback(
    async (path: string) => {
      if (!ready) return;
      const value = !viewed.has(path);
      await write([path], value, () =>
        setViewed(ref, path, value).then(
          () => [],
          (e) => {
            console.error(`[review] could not mark ${path}:`, e);
            return [path];
          },
        ),
      );
    },
    [ready, viewed, write, ref],
  );

  const markAllViewed = useCallback(
    async (paths: string[]) => {
      if (!ready) return;
      const added = [...new Set(paths)].filter((p) => !viewed.has(p));
      await write(added, true, () => markManyViewed(ref, added));
    },
    [ready, viewed, write, ref],
  );

  return { viewed, ready, error: writeError ?? resource.error, toggle, markAllViewed };
}
