import { type RefObject, useEffect, useRef, useState } from "react";
import { pollWhileVisible } from "../../lib/pollWhileVisible";
import { fetchPrDetail, fetchPrFiles } from "../../lib/pr/api";
import {
  invalidatePrReview,
  prDetailKey,
  prFileDiffPrefix,
  prFilesKey,
  prStackKey,
  prStatusKey,
} from "../../lib/pr/cache";
import { refKey, refNumber } from "../../lib/pr/ref";
import { fetchPrStack } from "../../lib/pr/stack";
import type { PrDetail, PrFileSet, PrRef, PrStack } from "../../lib/pr/types";
import {
  invalidate,
  invalidatePrefix,
  primeCache,
  type Resource,
  retain,
} from "../../lib/resourceCache";
import { isWriting } from "./usePageKeys";

/** How often the open PR is read again, for new checks and reviews. */
const LIVE_POLL_MS = 60_000;

const FINISH_COMMENT =
  "Post or clear the comment you're writing first. Loading the diff again would lose it.";

const isBusy = (resource: Resource<unknown>) => resource.loading || resource.refreshing;
const message = (e: unknown) => (e instanceof Error ? e.message : String(e));

/** Commits pushed since the diff on screen was read, or a diff whose own commit isn't known. */
export interface NewCommits {
  /** Whether the checks and reviews on screen belong to them, rather than to the diff's commit. */
  detailIsNewer: boolean;
  loading: boolean;
  /** Why the last try at loading them didn't work. */
  error: string | null;
  load: () => Promise<void>;
}

export interface LivePr {
  /** Why the last background read or refresh failed, or null. */
  error: string | null;
  newCommits: NewCommits | null;
  /** The header's refresh button. Leaves the diff alone while a comment is being written. */
  refresh: () => void;
  /** Whether that button's read, or a load of new commits, is running. */
  refreshing: boolean;
}

/**
 * Keeps the open PR current: re-reads its detail and stack every minute while
 * the page is visible.
 *
 * A review or merge acts on the commit the user read, so a push never changes
 * the diff on its own. The new commits are reported, and load when asked for.
 *
 * New rows can unmount a comment box along with the text in it. So each polled
 * read lands only if the user isn't writing under `root`, both when it starts and
 * when it answers; otherwise it waits for the next minute. That is also why
 * this fetches and primes the cache rather than invalidating it.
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
): LivePr {
  const key = refKey(prRef);
  const { detail, files } = resources;
  const fileSet = files.data;
  // Moving to another PR keeps the old one's detail for a render, which the number tells apart.
  const shown = detail.data?.number === refNumber(prRef) ? detail.data : null;
  const detailHead = shown?.headSha || null;

  const [error, setError] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  /** A newer head the poll saw, whose detail was kept off the screen. */
  const [pushedHead, setPushedHead] = useState<string | null>(null);
  const diffHead = fileSet?.headSha ?? null;

  const latest = useRef({ key, detail, diffHead });
  latest.current = { key, detail, diffHead };

  /** With `asked`, the user wants it now, comment or not: only a new diff would lose the text. */
  const readDetail = async (asked = false) => {
    const before = latest.current.detail;
    const mustWait = () => !asked && isWriting(root.current);
    if (mustWait() || isBusy(before)) return;
    const [detailRead, stackRead] = await Promise.allSettled([
      fetchPrDetail(prRef),
      fetchPrStack(prRef),
    ]);
    if (latest.current.key !== key) return;
    if (detailRead.status === "rejected") {
      setError(message(detailRead.reason));
      return;
    }
    setError(null);
    const next = detailRead.value;
    const { detail: now, diffHead: reading } = latest.current;
    // A review, merge or load made meanwhile has a newer answer than this one, or asked for one.
    if (now.data !== before.data || isBusy(now)) return;
    // Its checks and threads belong to commits the diff doesn't show.
    if (reading && now.data && next.headSha !== reading && next.headSha !== now.data.headSha) {
      setPushedHead(next.headSha);
      return;
    }
    setPushedHead(null);
    if (mustWait()) return;
    primeCache<PrDetail>(prDetailKey(prRef), (current) => retain(current ?? undefined, next));
    if (stackRead.status === "fulfilled" && stackRead.value) {
      const stack = stackRead.value;
      primeCache<PrStack>(prStackKey(prRef), (current) => retain(current ?? undefined, stack));
    }
  };
  const readDetailRef = useRef(readDetail);
  readDetailRef.current = readDetail;

  const refresh = () => {
    if (!files.data) {
      invalidatePrReview(prRef);
      return;
    }
    if (!isWriting(root.current)) {
      void load();
      return;
    }
    setRefreshing(true);
    void readDetail(true).finally(() => {
      if (latest.current.key === key) setRefreshing(false);
    });
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: starts over for each PR
  useEffect(() => {
    setError(null);
    setLoadError(null);
    setLoading(false);
    setRefreshing(false);
    setPushedHead(null);
    return pollWhileVisible(() => readDetailRef.current(), intervalMs, { immediate: false });
  }, [key, intervalMs]);

  const load = async () => {
    if (isWriting(root.current)) {
      setLoadError(FINISH_COMMENT);
      return;
    }
    setLoading(true);
    setLoadError(null);
    const before = latest.current.detail;
    try {
      const [nextDetail, nextFiles] = await Promise.all([
        fetchPrDetail(prRef),
        fetchPrFiles(prRef),
      ]);
      if (latest.current.key !== key) return;
      if (isWriting(root.current)) {
        setLoadError(FINISH_COMMENT);
        return;
      }
      setError(null);
      const { detail: now, diffHead: reading } = latest.current;
      // An approval sent while this loaded isn't in `nextDetail`, so read it again.
      if (now.data !== before.data || isBusy(now)) invalidate(prDetailKey(prRef));
      else primeCache(prDetailKey(prRef), nextDetail);
      primeCache(prFilesKey(prRef), nextFiles);
      // Diffs are cached by commit, so a new commit's load on their own. Dropping
      // the old ones too would read each open file again just to discard it.
      if (!nextFiles.headSha || nextFiles.headSha === reading) {
        invalidatePrefix(prFileDiffPrefix(prRef));
      }
      invalidate(prStackKey(prRef));
      invalidate(prStatusKey(prRef));
    } catch (e) {
      if (latest.current.key === key) setLoadError(message(e));
    } finally {
      if (latest.current.key === key) setLoading(false);
    }
  };

  /** The head the viewed files were last read for. */
  const viewedFor = useRef<{ key: string; head: string } | null>(null);
  const readHead = shown ? diffHead : null;
  // biome-ignore lint/correctness/useExhaustiveDependencies: runs when the diff's commit changes
  useEffect(() => {
    if (!readHead) return;
    const previous = viewedFor.current;
    viewedFor.current = { key, head: readHead };
    if (previous?.key !== key || previous.head === readHead) return;
    setPushedHead(null);
    setLoadError(null);
    void resources.reloadViewed();
  }, [key, readHead]);

  const detailIsNewer = readHead !== null && detailHead !== readHead;
  const pushed = pushedHead !== null && readHead !== null && pushedHead !== readHead;
  const unknownHead = shown !== null && fileSet !== null && !diffHead;
  const newCommits =
    (detailIsNewer || pushed || unknownHead) && !isBusy(files)
      ? { detailIsNewer, loading, error: loadError, load }
      : null;
  return {
    error: error ?? (newCommits ? null : loadError),
    newCommits,
    refresh,
    refreshing: refreshing || loading,
  };
}
