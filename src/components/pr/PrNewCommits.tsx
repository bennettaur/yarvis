import type { NewCommits } from "./useLivePr";

/** Says that the PR was pushed to since the diff on screen was read, and loads it on request. */
export default function PrNewCommits({
  newCommits,
  diffHead,
}: {
  newCommits: NewCommits;
  diffHead: string | null;
}) {
  return (
    <div
      role="status"
      className="flex shrink-0 flex-wrap items-center gap-2 border-b border-amber-900 bg-amber-950/30 px-6 py-2 text-xs text-amber-100"
    >
      <span>
        New commits were pushed. The diff, and anything you approve or merge, stays at{" "}
        <code>{diffHead?.slice(0, 7)}</code> until you load them.
        {newCommits.detailIsNewer &&
          " The status, checks and reviews shown are for the new commits."}
      </span>
      <button
        type="button"
        disabled={newCommits.loading}
        onClick={() => void newCommits.load()}
        className="rounded border border-amber-800 px-2 py-0.5 hover:bg-amber-900/50 disabled:opacity-50"
      >
        {newCommits.loading ? "Loading…" : "Load new commits"}
      </button>
      {newCommits.error && <span className="text-red-300">{newCommits.error}</span>}
    </div>
  );
}
