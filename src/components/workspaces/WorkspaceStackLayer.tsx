import { useState } from "react";
import { requestOpenPr } from "../../lib/nav";
import { hasPullRequest } from "../../lib/pr/stack";
import type { PrStack, StackEntry } from "../../lib/pr/types";
import { stackEntryBadge } from "../../lib/prGlance";
import { parseRepoRemote } from "../../lib/repos";
import { PROVIDER_FRESHNESS, type Resource, useCachedResource } from "../../lib/resourceCache";
import { openExternal } from "../../lib/url";
import {
  type WorkspaceRepoDetail,
  type WorkspaceStack,
  workspaceRepoStack,
  workspaceStackKey,
} from "../../lib/workspaces";
import CopyLinkButton from "../CopyLinkButton";

/**
 * The layer the status line starts on. The server marks the branch checked out
 * in the worktree as current, which is the answer whenever `gh stack` spoke;
 * the workspace's own branch and its main PR are the fallbacks for a stack only
 * the API walk found. The top layer is the last resort, since it is the one a
 * stack is usually being built on.
 */
function defaultLayer(stack: PrStack, repo: WorkspaceRepoDetail): StackEntry {
  const { entries } = stack;
  return (
    entries.find((e) => e.isCurrent) ??
    entries.find((e) => e.headRef === repo.branch) ??
    entries.find((e) => repo.pr?.prNumber != null && e.number === repo.pr.prNumber) ??
    (entries[entries.length - 1] as StackEntry)
  );
}

const layerKey = (entry: StackEntry): string => entry.headRef || `#${entry.number}`;

function layerLabel(entry: StackEntry): string {
  const name = hasPullRequest(entry) ? `#${entry.number} ${entry.headRef}` : entry.headRef;
  return entry.isCurrent ? `${name} (checked out)` : name;
}

/**
 * The stack the repo's primary worktree is on, for the status line. Read once
 * and cached rather than polled, for the reason the Stack tab gives: a read
 * costs a `gh` subprocess and a provider call per layer. The Stack tab primes
 * the same cache entry, so a refresh or merge there shows here too.
 */
export function useRepoStack(
  workspaceId: string,
  repo: WorkspaceRepoDetail,
): Resource<WorkspaceStack> {
  // Azure DevOps has no stacks, and the route refuses to look.
  const github = parseRepoRemote(repo.repo.cloneUrl)?.provider !== "azure";
  return useCachedResource(
    github ? workspaceStackKey(workspaceId, repo.id) : null,
    () => workspaceRepoStack(workspaceId, repo.id),
    PROVIDER_FRESHNESS,
  );
}

/** Whether a stack read found more than the one PR the status line already lists. */
export function stackOf(resource: Resource<WorkspaceStack>): PrStack | null {
  const stack = resource.data?.stack ?? null;
  return stack && stack.entries.length > 1 ? stack : null;
}

/**
 * Where the workspace sits in its stack of PRs, on the status line under the
 * header: "PR n of m" for the checked-out layer, with a picker to look at any
 * other layer's state and open it.
 *
 * The poller only searches the branches a workspace recorded, so a stack built
 * in one worktree (`gh stack add` checking out each new branch in place) has
 * layers it never finds, and the status line said "No PR yet" beside a Stack
 * tab listing them (#402). The stack read runs `gh stack view` in the worktree,
 * so it knows the branch actually checked out.
 */
export default function WorkspaceStackLayer({
  repo,
  stack,
  refreshing,
  onRefresh,
}: {
  repo: WorkspaceRepoDetail;
  stack: PrStack;
  refreshing: boolean;
  onRefresh: () => void;
}) {
  const [picked, setPicked] = useState<string | null>(null);

  const selected =
    stack.entries.find((e) => picked !== null && layerKey(e) === picked) ??
    defaultLayer(stack, repo);
  const position = stack.entries.indexOf(selected) + 1;
  const badge = stackEntryBadge(selected);
  const openable = hasPullRequest(selected);

  return (
    <div
      data-testid="workspace-stack-layer"
      className="flex flex-wrap items-center gap-x-3 gap-y-1"
    >
      <span className="flex items-center gap-1.5">
        <span className="text-zinc-400">
          PR {position} of {stack.entries.length}
          {stack.stackNumber !== null && ` in stack #${stack.stackNumber}`}
        </span>
        <select
          aria-label="Stack layer"
          value={layerKey(selected)}
          onChange={(e) => setPicked(e.target.value)}
          className="rounded border border-zinc-700 bg-zinc-900 px-1 py-0.5 font-mono text-zinc-200"
        >
          {[...stack.entries].reverse().map((entry) => (
            <option key={layerKey(entry)} value={layerKey(entry)}>
              {layerLabel(entry)}
            </option>
          ))}
        </select>
      </span>
      <span className={badge.className} title={badge.label}>
        {badge.icon} {badge.status}
      </span>
      {selected.needsUpdate && (
        <span className="text-amber-400" title="The layer below has moved since this branch">
          needs restack
        </span>
      )}
      <span className="flex items-center gap-1.5">
        {openable && (
          <button
            type="button"
            onClick={() =>
              requestOpenPr({
                ref: selected.ref,
                title: selected.title,
                url: selected.url,
                author: "",
                draft: selected.draft,
                state: selected.state,
                createdAt: "",
                updatedAt: "",
              })
            }
            className="rounded border border-indigo-700/60 bg-indigo-900/30 px-1.5 py-0.5 text-indigo-200 hover:bg-indigo-900/60"
          >
            Review
          </button>
        )}
        {selected.url && (
          <>
            <button
              type="button"
              onClick={() => openExternal(selected.url)}
              className="rounded border border-zinc-700 px-1.5 py-0.5 text-zinc-300 hover:bg-zinc-800"
            >
              Open ↗
            </button>
            <CopyLinkButton
              url={selected.url}
              subject="PR link"
              title={`Copy the link to ${repo.repo.name} #${selected.number}`}
            />
          </>
        )}
        <button
          type="button"
          onClick={onRefresh}
          disabled={refreshing}
          title="Read the stack again, after restacking in a terminal say"
          className="px-1 py-0.5 text-zinc-500 hover:text-zinc-300 disabled:opacity-50"
        >
          {refreshing ? "Refreshing…" : "Refresh"}
        </button>
      </span>
    </div>
  );
}
