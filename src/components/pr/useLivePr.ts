import { type RefObject, useEffect, useRef, useState } from "react";
import { pollWhileVisible } from "../../lib/pollWhileVisible";
import { fetchPrDetail, fetchPrFiles } from "../../lib/pr/api";
import { prDetailKey, prFileDiffPrefix, prFilesKey, prStackKey } from "../../lib/pr/cache";
import { refKey, refNumber } from "../../lib/pr/ref";
import { fetchPrStack } from "../../lib/pr/stack";
import type { PrDetail, PrFileSet, PrRef, PrStack } from "../../lib/pr/types";
import { invalidatePrefix, primeCache, type Resource, retain } from "../../lib/resourceCache";
import { isWriting } from "./usePageKeys";

/** How often the open PR is read again, for new checks and reviews. */
const LIVE_POLL_MS = 60_000;

/** Whether `now` still shows what `before` did, with no newer read on its way. */
const unchanged = (before: Resource<unknown>, now: Resource<unknown>) =>
  now.data === before.data && !now.loading && !now.refreshing;

/**
 * Keeps the open PR current: re-reads its detail and stack every minute while
 * the page is visible, and its diff and viewed files once the head moves.
 *
 * New rows can unmount a comment box along with the text in it. So each read
 * lands only if the user isn't writing under `root`, both when it starts and
 * when it answers; otherwise it waits for the next minute. That is also why
 * this fetches and primes the cache rather than invalidating it.
 *
 * Returns why the last read failed, or null.
 */
export function useLivePr(
  prRef: PrRef,
  root: RefObject<Element | null>,
  resources: {
    detail: Resource<PrDetail>;
    files: Resource<PrFileSet>;
    reloadViewed: () => Promise<void>;
  },
  intervalMs = LIVE_POLL_MS,
): string | null {
  const key = refKey(prRef);
  const [error, setError] = useState<string | null>(null);
  const latest = useRef({ key, ...resources });
  latest.current = { key, ...resources };

  // Moving to another PR keeps the old one's detail for a render, which the number tells apart.
  const shown = resources.detail.data;
  const head = (shown?.number === refNumber(prRef) && shown.headSha) || null;
  const files = resources.files;

  /** The head the diff on screen was read for. */
  const diffHead = useRef<string | null>(null);
  /** The head a reload was last tried for, so a failed one waits for the next minute. */
  const triedHead = useRef<string | null>(null);

  const report = (e: unknown) => {
    if (latest.current.key === key) setError(e instanceof Error ? e.message : String(e));
  };

  const reloadDiff = async (target: string) => {
    if (isWriting(root.current)) return;
    const before = latest.current.files;
    let next: PrFileSet;
    try {
      next = await fetchPrFiles(prRef);
    } catch (e) {
      report(e);
      return;
    }
    if (latest.current.key !== key) return;
    if (!unchanged(before, latest.current.files) || isWriting(root.current)) return;
    primeCache<PrFileSet>(prFilesKey(prRef), (current) => retain(current ?? undefined, next));
    invalidatePrefix(prFileDiffPrefix(prRef));
    // GitHub names the commit it listed. Another one means a push landed mid-read.
    if (prRef.provider === "azure" || next.headSha === target) diffHead.current = target;
    await latest.current.reloadViewed();
  };

  const refresh = async () => {
    const before = latest.current.detail;
    if (isWriting(root.current) || before.loading || before.refreshing) return;
    if (head && diffHead.current && head !== diffHead.current) await reloadDiff(head);
    const [detail, stack] = await Promise.allSettled([fetchPrDetail(prRef), fetchPrStack(prRef)]);
    if (detail.status === "rejected") {
      report(detail.reason);
      return;
    }
    if (latest.current.key !== key) return;
    setError(null);
    // A review or merge made meanwhile already asked for a newer answer than this one.
    if (!unchanged(before, latest.current.detail) || isWriting(root.current)) return;
    primeCache<PrDetail>(prDetailKey(prRef), (current) =>
      retain(current ?? undefined, detail.value),
    );
    if (stack.status === "fulfilled" && stack.value) {
      const next = stack.value;
      primeCache<PrStack>(prStackKey(prRef), (current) => retain(current ?? undefined, next));
    }
  };
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;

  // biome-ignore lint/correctness/useExhaustiveDependencies: starts over for each PR
  useEffect(() => {
    diffHead.current = null;
    triedHead.current = null;
    setError(null);
    return pollWhileVisible(() => refreshRef.current(), intervalMs, { immediate: false });
  }, [key, intervalMs]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: runs when the head or the diff changes
  useEffect(() => {
    if (!head) return;
    if (diffHead.current === null) {
      diffHead.current = head;
      return;
    }
    if (head === diffHead.current || files.loading || files.refreshing) return;
    // The header's refresh reloads the diff itself, which leaves only the viewed files.
    if (files.data?.headSha === head) {
      diffHead.current = head;
      void latest.current.reloadViewed();
      return;
    }
    if (triedHead.current === head) return;
    triedHead.current = head;
    void reloadDiff(head);
  }, [key, head, files.data, files.loading, files.refreshing]);

  return error;
}
