import {
  invalidate,
  invalidatePrefix,
  PROVIDER_FRESHNESS,
  type Resource,
  useCachedResource,
} from "../resourceCache";
import {
  fetchPrDetail,
  fetchPrFileContent,
  fetchPrFileDiff,
  fetchPrFiles,
  fetchPrStatus,
} from "./api";
import { refKey } from "./ref";
import { fetchPrStack } from "./stack";
import type { PrDetail, PrFile, PrFileSet, PrRef, PrStack, PrStatus } from "./types";

/**
 * The PR feature's view of the shared resource cache in `lib/resourceCache`:
 * the key naming for each PR resource, plus the request ceiling the providers
 * need. Several of the decomposed PR components name the same PR, so they share
 * one request; components naming different PRs stay isolated because their keys
 * differ.
 */

// Re-exported because the PR components reach the cache through this module,
// which owns the key names they would be invalidating.
export { invalidate };

/**
 * Ceiling on provider requests in flight at once. Both providers throttle, and
 * the per-file fetches below can be triggered en masse — expanding every file
 * of a review at once, say — so they queue behind this instead of arriving as
 * one burst. High enough that ordinary scrolling never waits on it.
 */
const MAX_IN_FLIGHT = 6;

let inFlight = 0;
const waiting: (() => void)[] = [];

/**
 * Runs `task` once a slot is free. Slots are released in a `finally` so a failed
 * request can't strand one — a few rejections would otherwise wedge the queue
 * permanently and the review would simply stop loading files.
 */
async function queued<T>(task: () => Promise<T>): Promise<T> {
  if (inFlight >= MAX_IN_FLIGHT) {
    await new Promise<void>((resolve) => waiting.push(resolve));
  }
  inFlight++;
  try {
    return await task();
  } finally {
    inFlight--;
    waiting.shift()?.();
  }
}

export const prDetailKey = (ref: PrRef) => `detail:${refKey(ref)}`;

/**
 * Named alongside {@link prDetailKey} because the two go stale together: a
 * merge or a review verdict changes how this pull request reads *and* how its
 * layer reads in the stack, so anything invalidating one invalidates both.
 */
export const prStackKey = (ref: PrRef) => `stack:${refKey(ref)}`;

/**
 * Drops everything cached for one pull request so each mounted piece refetches:
 * detail, stack, file list, status, and every per-file diff and full-text
 * fetch. For a reader who knows the PR moved on the provider (a push, a new
 * comment) and doesn't want to wait out the freshness window.
 */
export function invalidatePrReview(ref: PrRef): void {
  invalidate(prDetailKey(ref));
  invalidate(prStackKey(ref));
  invalidate(prFilesKey(ref));
  invalidate(prStatusKey(ref));
  invalidatePrefix(prFileDiffPrefix(ref));
  invalidatePrefix(prFileContentPrefix(ref));
}

export const prFilesKey = (ref: PrRef) => `files:${refKey(ref)}`;
export const prStatusKey = (ref: PrRef) => `status:${refKey(ref)}`;
// Per-file keys share this prefix; the trailing colon stops one PR's prefix
// matching another's (#7 and #70).
export const prFileDiffPrefix = (ref: PrRef) => `filediff:${refKey(ref)}:`;
export const prFileContentPrefix = (ref: PrRef) => `content:${refKey(ref)}:`;

export function usePrDetail(ref: PrRef | null): Resource<PrDetail> {
  return useCachedResource(
    ref ? prDetailKey(ref) : null,
    () => fetchPrDetail(ref!),
    PROVIDER_FRESHNESS,
  );
}

export function usePrFiles(ref: PrRef | null): Resource<PrFileSet> {
  return useCachedResource(
    ref ? prFilesKey(ref) : null,
    () => fetchPrFiles(ref!),
    PROVIDER_FRESHNESS,
  );
}

export function usePrStatus(ref: PrRef | null): Resource<PrStatus> {
  return useCachedResource(
    ref ? prStatusKey(ref) : null,
    () => fetchPrStatus(ref!),
    PROVIDER_FRESHNESS,
  );
}

/**
 * The stack a pull request belongs to. Walking it costs a provider round trip
 * per layer, so it sits behind the same cache as everything else here rather
 * than being refetched by each surface that shows it.
 */
export function usePrStack(ref: PrRef | null): Resource<PrStack | null> {
  return useCachedResource(
    ref ? prStackKey(ref) : null,
    () => fetchPrStack(ref!),
    PROVIDER_FRESHNESS,
  );
}

/**
 * One file's diff, loaded only when `enabled` (the file's diff is open or among
 * the first few prefetched). For GitHub the patch is already on `file`, which is
 * returned as it is, so a reloaded file list never shows an older patch.
 *
 * Queued rather than fired immediately: Azure has no unified-diff endpoint, so
 * each file costs two content fetches, and "Expand all" on a large PR would
 * otherwise open hundreds of connections at once and collect rate-limit errors.
 *
 * Keyed by `sha`, the file list's commit, so a patch never shows under another.
 */
export function usePrFileDiff(
  ref: PrRef,
  file: PrFile,
  sha: string | null,
  enabled: boolean,
): Resource<PrFile> {
  const onFile = ref.provider === "github";
  const key = enabled && !onFile ? `${prFileDiffPrefix(ref)}${sha ?? ""}:${file.filename}` : null;
  const resource = useCachedResource(
    key,
    () => queued(() => fetchPrFileDiff(ref, file, sha)),
    PROVIDER_FRESHNESS,
  );
  return onFile ? { ...resource, data: file } : resource;
}

/**
 * A file's full text at a commit, for revealing the context a patch omits.
 * Keyed by the commit so a push invalidates it rather than serving the reader
 * lines from a version of the file the diff no longer describes.
 */
export function usePrFileContent(
  ref: PrRef,
  path: string,
  sha: string,
  enabled: boolean,
): Resource<string> {
  const key = enabled && sha ? `${prFileContentPrefix(ref)}${sha}:${path}` : null;
  return useCachedResource(
    key,
    () => queued(() => fetchPrFileContent(ref, path, sha)),
    PROVIDER_FRESHNESS,
  );
}
