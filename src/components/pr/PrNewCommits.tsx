import { OUTDATED_SERVER } from "../../lib/pr/azure";
import type { PrRef } from "../../lib/pr/types";
import type { NewCommits } from "./useLivePr";

/**
 * Says that the PR was pushed to since the diff on screen was read, or that the
 * diff's commit isn't known, and loads the PR's latest commits on request.
 */
export default function PrNewCommits({
  newCommits,
  diffHead,
  provider,
  outdatedServer = false,
}: {
  newCommits: NewCommits;
  diffHead: string | null;
  provider: PrRef["provider"];
  /** The server can't name the commit, so there is nothing to reload. */
  outdatedServer?: boolean;
}) {
  const label = diffHead ? "Load new commits" : "Reload the diff";
  return (
    <div
      role="status"
      className="flex shrink-0 flex-wrap items-center gap-2 border-b border-amber-900 bg-amber-950/30 px-6 py-2 text-xs text-amber-100"
    >
      <span>
        {outdatedServer ? (
          OUTDATED_SERVER
        ) : !diffHead ? (
          "The diff's commit isn't known, most likely because of a push while it was loading. Reload it to approve or comment."
        ) : provider === "azure" ? (
          <>
            New commits were pushed. The diff stays at <code>{diffHead.slice(0, 7)}</code> until you
            load them. An Azure DevOps vote covers the whole PR, so load them before you approve.
          </>
        ) : (
          <>
            New commits were pushed. The diff, and anything you approve or merge, stays at{" "}
            <code>{diffHead.slice(0, 7)}</code> until you load them.
          </>
        )}
        {newCommits.detailIsNewer &&
          " The status, checks and reviews shown are for the new commits."}
      </span>
      {!outdatedServer && (
        <button
          type="button"
          disabled={newCommits.loading}
          onClick={() => void newCommits.load()}
          className="rounded border border-amber-800 px-2 py-0.5 hover:bg-amber-900/50 disabled:opacity-50"
        >
          {newCommits.loading ? "Loading…" : label}
        </button>
      )}
      {newCommits.error && <span className="text-red-300">{newCommits.error}</span>}
    </div>
  );
}
