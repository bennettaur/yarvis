import { useCallback, useMemo, useState } from "react";
import { prsListPrefix } from "../../lib/pr/cacheKeys";
import { ghMergeQueue, ghMergeQueued } from "../../lib/pr/github";
import { finishMergeRun, startMergeRun, useMergeRun } from "../../lib/pr/mergeRun";
import { refDisplayRepo, refNumber } from "../../lib/pr/ref";
import type { MergeMethod, MergeQueueEntry, PrSummary, QueueMergeResult } from "../../lib/pr/types";
import { PROVIDER_FRESHNESS, useCachedResource } from "../../lib/resourceCache";
import { useArmed } from "../../lib/useArmed";

/** The queue's cache key, under the GitHub lists so a credentials change drops it too. */
export const MERGE_QUEUE_KEY = `${prsListPrefix("github")}merge-queue`;

/** How long the confirm's Merge ignores clicks, so a double click on Merge all can't answer it. */
const ARMING_MS = 400;

const METHOD_LABEL: Record<MergeMethod, string> = {
  MERGE: "merge commit",
  SQUASH: "squash",
  REBASE: "rebase",
};

function resultMessage(result: QueueMergeResult): string {
  const merged = result.merged.map((r) => `#${refNumber(r)}`).join(", ");
  const done = merged ? `Merged ${merged}.` : "Nothing merged.";
  if (!result.stopped) return done;
  return `${done} Stopped at #${refNumber(result.stopped.ref)}: ${result.stopped.reason}`;
}

function EntryTitle({
  entry,
  onReview,
}: {
  entry: MergeQueueEntry;
  onReview: (pr: PrSummary) => void;
}) {
  const pr = entry.summary;
  return (
    <button
      type="button"
      onClick={() => onReview(pr)}
      className="min-w-0 truncate text-left text-sm text-zinc-200 hover:text-sky-300"
      title={`Open ${refDisplayRepo(pr.ref)}#${refNumber(pr.ref)}`}
    >
      <span className="text-zinc-500">
        {refDisplayRepo(pr.ref)}#{refNumber(pr.ref)}
      </span>{" "}
      {pr.title}
    </button>
  );
}

/**
 * The "My PRs" tab's ready-to-merge queue: which of the user's open GitHub PRs
 * could merge now, a button that merges them in order, and what holds up each
 * of the rest. The server decides all of it, so the Mac app can show the same.
 */
export default function MergeQueueSection({
  onReview,
  onMerged,
}: {
  onReview: (pr: PrSummary) => void;
  /** Called after a merge run that merged something, so the lists can reload. */
  onMerged?: () => void;
}) {
  const queue = useCachedResource(MERGE_QUEUE_KEY, ghMergeQueue, PROVIDER_FRESHNESS);
  const [confirming, setConfirming] = useState(false);
  const armed = useArmed(confirming ? "confirm" : null, ARMING_MS);
  const { merging, message, error: mergeError } = useMergeRun();

  const entries = queue.data?.entries;
  const ready = useMemo(() => (entries ?? []).filter((e) => e.ready), [entries]);
  const blocked = useMemo(() => (entries ?? []).filter((e) => !e.ready), [entries]);

  const { refresh } = queue;
  const mergeAll = useCallback(async () => {
    setConfirming(false);
    if (!startMergeRun()) return;
    try {
      const result = await ghMergeQueued(ready);
      finishMergeRun({ message: resultMessage(result) });
      if (result.merged.length > 0) onMerged?.();
    } catch (e) {
      finishMergeRun({ error: e instanceof Error ? e.message : String(e) });
    } finally {
      await refresh();
    }
  }, [ready, onMerged, refresh]);

  // Shown even before the queue loads: a result is dropped once the section is
  // left, so it has to have been on screen by then.
  const runResult = (
    <>
      {message && <p className="text-sm text-zinc-300">{message}</p>}
      {mergeError && <p className="text-sm text-red-400">{mergeError}</p>}
    </>
  );

  if (!queue.data) {
    return (
      <section className="rounded-lg border border-zinc-800 p-4">
        <h3 className="text-sm font-medium text-zinc-300">Ready to merge</h3>
        <p className="mt-1 text-sm text-zinc-600">
          {queue.error ? queue.error : "Checking which of your PRs can merge…"}
        </p>
        {runResult}
      </section>
    );
  }

  return (
    <section className="space-y-3 rounded-lg border border-zinc-800 p-4">
      <div className="flex items-center justify-between gap-3">
        <h3 className="text-sm font-medium text-zinc-300">
          Ready to merge <span className="ml-1 text-xs text-zinc-600">{ready.length}</span>
        </h3>
        {ready.length > 0 &&
          (confirming ? (
            <div className="flex items-center gap-2">
              <span className="text-xs text-zinc-400">
                Merge {ready.length === 1 ? "this PR" : `these ${ready.length} PRs, in order`}?
              </span>
              <button
                type="button"
                onClick={() => void mergeAll()}
                disabled={!armed}
                className="rounded-md bg-emerald-600 px-3 py-1 text-xs font-medium text-white hover:bg-emerald-700 disabled:opacity-50"
              >
                Merge
              </button>
              <button
                type="button"
                onClick={() => setConfirming(false)}
                className="rounded-md border border-zinc-700 px-3 py-1 text-xs text-zinc-300 hover:bg-zinc-800"
              >
                Cancel
              </button>
            </div>
          ) : (
            <button
              type="button"
              onClick={() => setConfirming(true)}
              disabled={merging}
              title="Merge each ready PR in turn, pinned to the commit shown, stopping at the first that can't merge"
              className="rounded-md bg-emerald-600 px-3 py-1 text-xs font-medium text-white hover:bg-emerald-700 disabled:opacity-50"
            >
              {merging ? "Merging…" : ready.length === 1 ? "Merge" : `Merge all ${ready.length}`}
            </button>
          ))}
      </div>

      {ready.length === 0 ? (
        <p className="text-sm text-zinc-600">None of your open PRs can merge yet.</p>
      ) : (
        <ul className="space-y-1">
          {ready.map((e) => (
            <li key={e.summary.url} className="flex items-center justify-between gap-3">
              <EntryTitle entry={e} onReview={onReview} />
              {e.mergeMethod && (
                <span className="shrink-0 text-xs text-zinc-600">
                  {METHOD_LABEL[e.mergeMethod]}
                </span>
              )}
            </li>
          ))}
        </ul>
      )}

      {runResult}

      {blocked.length > 0 && (
        <details className="group">
          <summary className="cursor-pointer text-sm text-zinc-400 hover:text-zinc-200">
            Not ready <span className="ml-1 text-xs text-zinc-600">{blocked.length}</span>
          </summary>
          <ul className="mt-2 space-y-2">
            {blocked.map((e) => (
              <li key={e.summary.url} className="space-y-1">
                <EntryTitle entry={e} onReview={onReview} />
                <div className="flex flex-wrap gap-1">
                  {e.blockers.map((b) => (
                    <span
                      key={`${b.kind}:${b.label}`}
                      className="rounded bg-zinc-800 px-1.5 py-0.5 text-xs text-amber-300"
                    >
                      {b.label}
                    </span>
                  ))}
                </div>
              </li>
            ))}
          </ul>
        </details>
      )}

      {queue.data.truncated && (
        <p className="text-xs text-zinc-600">
          You have more open PRs than the queue reads; it judged the 50 newest.
        </p>
      )}
    </section>
  );
}
