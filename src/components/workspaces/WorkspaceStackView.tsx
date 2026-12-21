import { useCallback, useEffect, useRef, useState } from "react";
import { currentLayer, mergePlan, needsUpdateCount } from "../../lib/pr/stack";
import type { MergeMethod } from "../../lib/pr/types";
import { primeCache } from "../../lib/resourceCache";
import {
  mergeWorkspaceRepoStack,
  type WorkspaceRepoDetail,
  type WorkspaceStack,
  type WorkspaceWorktree,
  workspaceRepoStack,
  workspaceStackKey,
} from "../../lib/workspaces";
import LoadingIndicator from "../LoadingIndicator";
import PrStackList from "../pr/PrStackList";

/**
 * The workspace detail's Stack tab: the chain of pull requests this repo's
 * branch sits in, and the one action a stack has that a single PR doesn't —
 * merging the whole thing up to a chosen layer.
 *
 * The stack is read in whichever of the repo's worktrees the column is showing,
 * and a layer checked out in another of them can be switched to from its row —
 * which is how a stack built one worktree per branch is walked.
 *
 * Unlike the file views beside it this one isn't polled. Reading it costs a
 * `gh stack view` subprocess plus provider round trips, where those views cost
 * a few local git commands, and a stack changes on the user's own actions rather than on
 * its own — so it loads on open and offers a refresh.
 */

/**
 * The strategies `gh stack merge` takes, plus the empty default. A repo can
 * disallow any of the three and the stack read carries no per-repo merge
 * settings, so the default sends none and leaves `gh` on whatever the repo last
 * used — the same thing that happens when someone runs the command by hand.
 */
const MERGE_METHODS: { value: MergeMethod | ""; label: string }[] = [
  { value: "", label: "Last-used method" },
  { value: "SQUASH", label: "Squash" },
  { value: "MERGE", label: "Merge commit" },
  { value: "REBASE", label: "Rebase" },
];

export default function WorkspaceStackView({
  workspaceId,
  repo,
  worktree,
  branch,
  worktrees,
  onViewWorktree,
}: {
  workspaceId: string;
  repo: WorkspaceRepoDetail;
  /** One of the repo's other worktrees to read the stack in; the primary one when unset. */
  worktree?: string;
  /** The branch checked out in the worktree being read. */
  branch: string | null;
  /** Every worktree of the repo in the workspace, for switching between layers. */
  worktrees: WorkspaceWorktree[];
  onViewWorktree: (worktree: WorkspaceWorktree) => void;
}) {
  const [data, setData] = useState<WorkspaceStack | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [method, setMethod] = useState<MergeMethod | "">("");
  // The merge is irreversible and takes layers the button alone doesn't show,
  // so it needs a second press with the count spelled out.
  const [confirming, setConfirming] = useState(false);
  const [merging, setMerging] = useState(false);
  const [mergeOutput, setMergeOutput] = useState<string | null>(null);

  // Switching repos, or pressing Refresh twice, can leave an older read still
  // in flight; only the newest one may write back. The sibling views in
  // `WorkspaceSidePanel` and the PR cache both guard this the same way.
  const latest = useRef(0);
  const load = useCallback(async () => {
    const seq = ++latest.current;
    setError(null);
    try {
      const next = await workspaceRepoStack(workspaceId, repo.id, worktree);
      if (seq !== latest.current) return;
      setData(next);
      // The status line under the header shows the primary worktree's stack
      // from the cache, so a refresh or merge here is news to it too. Another
      // worktree's stack is a different branch's and stays out of it.
      if (!worktree) primeCache(workspaceStackKey(workspaceId, repo.id), next);
    } catch (e) {
      // Whatever is on screen stays: a failed refresh is a reason to say so,
      // not to take away the stack the reader was looking at.
      if (seq === latest.current) setError(e instanceof Error ? e.message : String(e));
    }
  }, [workspaceId, repo.id, worktree]);

  useEffect(() => {
    setData(null);
    setConfirming(false);
    setMergeOutput(null);
    void load();
  }, [load]);

  const stack = data?.stack ?? null;
  const target = currentLayer(stack);
  // What the confirm button promises, and what the server recomputes before it
  // merges anything.
  const plan = stack && target ? mergePlan(stack, target.number) : [];
  // Each layer's head as shown, so a push after this render is refused.
  const planHeads = Object.fromEntries(
    (stack?.entries ?? [])
      .filter((entry) => plan.includes(entry.number))
      .map((entry) => [entry.number, entry.headSha ?? ""]),
  );
  const staleCount = needsUpdateCount(stack);

  const merge = async () => {
    if (!target) return;
    setMerging(true);
    setMergeOutput(null);
    try {
      const result = await mergeWorkspaceRepoStack(
        workspaceId,
        repo.id,
        target.number,
        plan,
        planHeads,
        method || undefined,
        worktree,
      );
      setMergeOutput(result.output || (result.merged ? "Merged." : "Nothing was merged."));
      await load();
    } catch (e) {
      setMergeOutput(e instanceof Error ? e.message : String(e));
    } finally {
      setMerging(false);
      setConfirming(false);
    }
  };

  if (!data) {
    return error ? (
      <p className="text-xs text-red-400">{error}</p>
    ) : (
      <LoadingIndicator className="text-xs text-zinc-500" />
    );
  }
  if (!stack || stack.entries.length === 0) {
    return (
      <div className="space-y-2 text-xs text-zinc-500">
        <p>
          No stack for <span className="font-mono">{branch ?? "this detached HEAD"}</span>.
        </p>
        {data.ghStackError && <p className="text-zinc-600">gh stack: {data.ghStackError}</p>}
        {data.prStackError && <p className="text-zinc-600">GitHub: {data.prStackError}</p>}
      </div>
    );
  }

  return (
    <div className="space-y-3 text-xs">
      {error && <p className="text-red-400">Couldn't refresh: {error}</p>}

      <div className="flex items-center gap-2 text-zinc-500">
        <span>
          {stack.entries.length} PR{stack.entries.length === 1 ? "" : "s"}
          {stack.stackNumber !== null && ` · stack #${stack.stackNumber}`}
        </span>
        <button
          type="button"
          onClick={() => void load()}
          className="rounded border border-zinc-700 px-1.5 py-0.5 text-zinc-400 hover:bg-zinc-800"
        >
          Refresh
        </button>
      </div>

      <PrStackList
        stack={stack}
        rowAction={(entry) => {
          if (entry.headRef === branch) return null;
          const layerWorktree = worktrees.find((w) => w.branch === entry.headRef);
          if (!layerWorktree) return null;
          return (
            <button
              type="button"
              onClick={() => onViewWorktree(layerWorktree)}
              title={`Show the files and changes in ${layerWorktree.path}`}
              className="shrink-0 pt-1 text-xs text-zinc-500 hover:text-zinc-300"
            >
              View
            </button>
          );
        }}
      />

      {data.prStackError && (
        <p className="text-zinc-600">
          Checks and reviews are unavailable ({data.prStackError}), so each layer shows only what{" "}
          <span className="font-mono">gh stack</span> knows.
        </p>
      )}

      {staleCount > 0 && (
        <p className="text-amber-400">
          {staleCount} branch{staleCount === 1 ? " needs" : "es need"} restacking — run{" "}
          <span className="font-mono">gh stack rebase</span> in this workspace.
        </p>
      )}

      {data.ghStackError ? (
        // Without the CLI the membership is only inferred, and `gh stack merge`
        // is the only way to merge a stack — so say why the button is absent
        // rather than leaving a stack that apparently cannot be merged.
        <p className="text-zinc-600">
          Derived from branch names; <span className="font-mono">gh stack</span> is unavailable here
          ({data.ghStackError}), so the stack can't be merged from yarvis.
        </p>
      ) : (
        target && (
          <div className="space-y-1 border-t border-zinc-800 pt-2">
            <div className="flex items-center gap-2">
              <select
                value={method}
                onChange={(e) => setMethod(e.target.value as MergeMethod | "")}
                className="rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-xs outline-none"
              >
                {MERGE_METHODS.map((m) => (
                  <option key={m.value} value={m.value}>
                    {m.label}
                  </option>
                ))}
              </select>
              <button
                type="button"
                disabled={merging}
                onClick={() => (confirming ? void merge() : setConfirming(true))}
                className="rounded-md border border-violet-700/60 bg-violet-900/30 px-2 py-1 text-violet-200 hover:bg-violet-900/60 disabled:opacity-50"
              >
                {merging
                  ? "Merging…"
                  : confirming
                    ? `Merge ${plan.length} PR${plan.length === 1 ? "" : "s"} — confirm`
                    : `Merge stack up to #${target.number}`}
              </button>
              {confirming && !merging && (
                <button
                  type="button"
                  onClick={() => setConfirming(false)}
                  className="text-zinc-500 hover:text-zinc-300"
                >
                  Cancel
                </button>
              )}
            </div>
            <p className="text-zinc-600">
              Merges {plan.map((n) => `#${n}`).join(", ")} — all of them or none.
            </p>
          </div>
        )
      )}

      {mergeOutput && (
        <pre className="whitespace-pre-wrap rounded bg-zinc-900 p-2 text-[11px] text-zinc-400">
          {mergeOutput}
        </pre>
      )}
    </div>
  );
}
