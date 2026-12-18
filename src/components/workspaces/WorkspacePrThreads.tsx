import { useEffect, useMemo, useState } from "react";
import { usePrDetail } from "../../lib/pr/cache";
import type { PrRef, ReviewThread } from "../../lib/pr/types";
import { openPrThreads } from "../../lib/workspaceReview";
import LoadingIndicator from "../LoadingIndicator";
import Markdown from "../Markdown";
import { ThreadView } from "../pr/ThreadView";
import { useThreadActions } from "../pr/useThreadActions";

/**
 * The review threads and conversation on one of the workspace's pull requests,
 * read live from the provider (GitHub or Azure DevOps) under the workspace's
 * own comments. Threads can be replied to and resolved here as in the PR view.
 *
 * `onThreads` hands the threads up so the comments view can put the open ones
 * in its "Copy for Claude" text; it gets an empty list until they load.
 */
export default function WorkspacePrThreads({
  workspaceRepoId,
  prRef,
  label,
  onThreads,
}: {
  workspaceRepoId: string;
  prRef: PrRef;
  /** How the PR is named in the heading, e.g. `web #12`. */
  label: string;
  onThreads: (workspaceRepoId: string, threads: ReviewThread[]) => void;
}) {
  const { data, error, loading, refreshing, refresh } = usePrDetail(prRef);
  const threads = useMemo(() => data?.reviewThreads ?? [], [data]);
  const actions = useThreadActions(prRef, threads);
  const [showResolved, setShowResolved] = useState(false);

  useEffect(() => {
    onThreads(workspaceRepoId, threads);
  }, [workspaceRepoId, threads, onThreads]);

  const open = openPrThreads(threads);
  const resolved = threads.filter((t) => t.isResolved);
  const conversation = data?.conversation ?? [];

  return (
    <section className="space-y-2" aria-label={`Comments on ${label}`}>
      <div className="flex items-center gap-2 text-xs text-zinc-500">
        <h3 className="font-medium text-zinc-400">
          Pull request · <span className="font-mono">{label}</span>
        </h3>
        {data && (
          <span>
            {open.length} open
            {resolved.length > 0 && ` · ${resolved.length} resolved`}
          </span>
        )}
        <button
          type="button"
          onClick={() => void refresh()}
          disabled={refreshing || loading}
          className="ml-auto rounded border border-zinc-700 px-1.5 py-0.5 text-zinc-400 hover:bg-zinc-800 disabled:opacity-50"
        >
          {refreshing ? "Refreshing…" : "Refresh"}
        </button>
      </div>
      {error && <p className="text-xs text-red-400">{error}</p>}
      {!data ? (
        !error && <LoadingIndicator className="text-xs text-zinc-500" />
      ) : (
        <>
          {threads.length === 0 && conversation.length === 0 && (
            <p className="text-xs text-zinc-500">No comments on the pull request yet.</p>
          )}
          {data.reviewThreadsTruncated && (
            <p className="text-xs text-zinc-500">
              Only the first {threads.length} review threads are shown.
            </p>
          )}
          <ul className="space-y-2">
            {open.map((thread) => (
              <li key={thread.id}>
                <ThreadView {...actions.viewProps(thread)} showLocation />
              </li>
            ))}
          </ul>
          {resolved.length > 0 && (
            <button
              type="button"
              onClick={() => setShowResolved((v) => !v)}
              className="text-xs text-zinc-500 hover:text-zinc-300"
            >
              {showResolved ? "Hide" : "Show"} {resolved.length} resolved
            </button>
          )}
          {showResolved && (
            <ul className="space-y-2">
              {resolved.map((thread) => (
                <li key={thread.id}>
                  <ThreadView {...actions.viewProps(thread)} showLocation />
                </li>
              ))}
            </ul>
          )}
          {conversation.length > 0 && (
            <div className="space-y-2">
              <h4 className="text-xs font-medium text-zinc-500">Conversation</h4>
              <ul className="space-y-2">
                {conversation.map((comment, i) => (
                  <li
                    key={comment.id || `at-${i}`}
                    className="rounded-lg border border-zinc-800 bg-zinc-900/50 p-3"
                  >
                    <div className="text-xs font-medium text-zinc-400">{comment.author}</div>
                    <Markdown allowImages>{comment.body}</Markdown>
                  </li>
                ))}
              </ul>
              {data.conversationTruncated && (
                <p className="text-xs text-zinc-500">Only the first comments are shown.</p>
              )}
            </div>
          )}
        </>
      )}
    </section>
  );
}
