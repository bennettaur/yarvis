import { useCallback, useEffect, useRef, useState } from "react";
import { writeClipboard } from "../../lib/clipboard";
import { refKey } from "../../lib/pr/ref";
import type { PrRef, ReviewThread } from "../../lib/pr/types";
import { repoPrRef } from "../../lib/repos";
import {
  formatCommentLocation,
  formatReviewComments,
  isResolved,
  openPrThreads,
  type PrThreadGroup,
  useReviewComments,
} from "../../lib/workspaceReview";
import type { WorkspaceRepoDetail } from "../../lib/workspaces";
import { FEEDBACK_MS } from "../CopyButton";
import ReviewCommentCard from "./ReviewCommentCard";
import WorkspacePrThreads from "./WorkspacePrThreads";

type CopyState = "idle" | "copied" | "failed";

const COPY_LABELS: Record<CopyState, string> = {
  idle: "Copy for Claude",
  copied: "Copied",
  failed: "Copying failed",
};

/**
 * Every self-review comment in the workspace, in the order they were written.
 * The copy button is the point of the view: it turns the whole review into the
 * text to paste into an agent session, which is what the notes were collected
 * for. Resolved comments stay listed (so a decision isn't lost) but are left
 * out of the copied text.
 *
 * Below them, each repo's pull request shows its review threads from the
 * provider, and the open ones go into the copied text too unless the reviewer
 * unticks "Include PR threads".
 */
export default function WorkspaceReviewComments({
  workspaceId,
  repos,
  onOpenFile,
}: {
  workspaceId: string;
  repos: WorkspaceRepoDetail[];
  onOpenFile: (workspaceRepoId: string, path: string) => void;
}) {
  const { comments, error, toggleResolved, remove } = useReviewComments(workspaceId);
  const [copyState, setCopyState] = useState<CopyState>("idle");
  const resetTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Each PR's threads as its section last loaded them, keyed by `refKey`, so a
  // repo whose PR changes never pairs the new PR's label with the old threads.
  const [prThreads, setPrThreads] = useState<Record<string, ReviewThread[]>>({});
  const [includePrThreads, setIncludePrThreads] = useState(true);
  const onPrThreads = useCallback((prRef: PrRef, threads: ReviewThread[]) => {
    const key = refKey(prRef);
    setPrThreads((current) =>
      current[key] === threads ? current : { ...current, [key]: threads },
    );
  }, []);

  // Only the PR the poller found for each repo's workspace branch: the view
  // spans the workspace, not the worktree picked in the side panel.
  const repoPrs = repos.flatMap((r) =>
    r.pr?.prNumber
      ? [
          {
            prRef: repoPrRef(r.repo, r.pr.prNumber),
            label: `${r.repo.name} #${r.pr.prNumber}`,
          },
        ]
      : [],
  );
  const prGroups: PrThreadGroup[] = repoPrs.map((p) => ({
    label: p.label,
    threads: prThreads[refKey(p.prRef)] ?? [],
  }));
  const prOpenCount = prGroups.reduce((n, g) => n + openPrThreads(g.threads).length, 0);

  useEffect(() => {
    return () => {
      if (resetTimer.current) clearTimeout(resetTimer.current);
    };
  }, []);

  // A single-repo workspace has nothing to disambiguate, so the repo name would
  // only lengthen every location line.
  const repoNameFor = (workspaceRepoId: string): string | null =>
    repos.length > 1 ? (repos.find((r) => r.id === workspaceRepoId)?.repo.name ?? null) : null;

  const open = comments.filter((c) => !isResolved(c));
  const hasSomethingToCopy = open.length > 0 || (includePrThreads && prOpenCount > 0);

  const copy = async () => {
    try {
      await writeClipboard(
        formatReviewComments(comments, repoNameFor, includePrThreads ? prGroups : []),
      );
      setCopyState("copied");
    } catch (e) {
      console.error("[workspaces] copying the review comments failed:", e);
      setCopyState("failed");
    }
    if (resetTimer.current) clearTimeout(resetTimer.current);
    resetTimer.current = setTimeout(() => setCopyState("idle"), FEEDBACK_MS);
  };

  return (
    <div className="space-y-2">
      {error && <p className="text-xs text-red-400">{error}</p>}
      <div className="flex items-center gap-2 text-xs text-zinc-500">
        <span>
          {open.length} open
          {comments.length > open.length && ` · ${comments.length - open.length} resolved`}
        </span>
        <span className="ml-auto flex items-center gap-2">
          {prOpenCount > 0 && (
            <label className="flex items-center gap-1">
              <input
                type="checkbox"
                checked={includePrThreads}
                onChange={(e) => setIncludePrThreads(e.target.checked)}
              />
              Include PR threads
            </label>
          )}
          <button
            type="button"
            onClick={() => void copy()}
            disabled={!hasSomethingToCopy}
            className={`rounded border border-zinc-700 px-2 py-0.5 hover:bg-zinc-800 hover:text-zinc-200 disabled:opacity-50 ${
              copyState === "failed" ? "text-red-400" : ""
            }`}
          >
            {COPY_LABELS[copyState]}
          </button>
        </span>
      </div>
      {comments.length === 0 ? (
        <p className="text-xs text-zinc-500">
          No comments yet. Open a changed file's diff and drag down the line numbers to leave one.
        </p>
      ) : (
        <ul className="space-y-2">
          {comments.map((comment) => (
            <li key={comment.id}>
              <ReviewCommentCard
                comment={comment}
                location={formatCommentLocation(comment, repoNameFor)}
                onOpenLocation={() => onOpenFile(comment.workspaceRepoId, comment.path)}
                onToggleResolved={() => void toggleResolved(comment)}
                onDelete={() => void remove(comment.id)}
              />
            </li>
          ))}
        </ul>
      )}
      {repoPrs.map((p) => (
        // Keyed on the PR so a new PR for the repo starts with fresh section state.
        <div key={refKey(p.prRef)} className="border-t border-zinc-800 pt-2">
          <WorkspacePrThreads prRef={p.prRef} label={p.label} onThreads={onPrThreads} />
        </div>
      ))}
    </div>
  );
}
