import { type ReactNode, useEffect, useState } from "react";
import { requestOpenPr } from "../../lib/nav";
import { pollWhileVisible } from "../../lib/pollWhileVisible";
import type { PrSummary } from "../../lib/pr/types";
import { hasConflicts, prGlanceCounts } from "../../lib/prGlance";
import { repoPrRef } from "../../lib/repos";
import { openExternal } from "../../lib/url";
import {
  type CheckRollup,
  type DetectedPrs,
  detectWorkspacePrs,
  linkWorkspacePr,
  runWorkspaceRepoAction,
  trackCurrentBranch,
  unlinkWorkspacePr,
  type WorkspaceRepoAction,
  type WorkspaceRepoDetail,
  type WorkspaceRepoPr,
  type WorkspaceRepoSync,
  workspaceRepoSync,
} from "../../lib/workspaces";
import CopyLinkButton from "../CopyLinkButton";
import WorkspaceStackLayer, { multiLayerStack, useRepoStack } from "./WorkspaceStackLayer";

const ROLLUP_LABEL: Record<CheckRollup, string> = {
  success: "✓ checks passing",
  failure: "✗ checks failing",
  pending: "● checks running",
  none: "no checks",
};
const ROLLUP_COLOR: Record<CheckRollup, string> = {
  success: "text-emerald-400",
  failure: "text-red-400",
  pending: "text-amber-400",
  none: "text-zinc-500",
};

const PR_STATE_STYLES: Record<string, string> = {
  open: "bg-emerald-900/40 text-emerald-200",
  merged: "bg-violet-900/60 text-violet-200",
  closed: "bg-zinc-800 text-zinc-400",
};

/** Builds the minimal PrSummary the in-app review needs from the poller cache. */
function buildPrSummary(repo: WorkspaceRepoDetail, pr: WorkspaceRepoPr): PrSummary | null {
  if (!pr.prNumber || !pr.prUrl) return null;
  return {
    ref: repoPrRef(repo.repo, pr.prNumber),
    title: "",
    url: pr.prUrl,
    author: "",
    draft: pr.isDraft ?? false,
    state: pr.prState ?? "open",
    createdAt: "",
    updatedAt: "",
  };
}

/** How often the push/pull sync refreshes. Each tick does a git fetch, so this
 *  is deliberately slower than the file/changes polling. */
const SYNC_REFRESH_INTERVAL_MS = 30_000;

/**
 * Polls a workspace repo's push/pull divergence, pausing while hidden. The
 * setter takes the counts a pull, merge or push answers with.
 */
function useRepoSync(
  workspaceId: string,
  workspaceRepoId: string,
): [WorkspaceRepoSync | null, (sync: WorkspaceRepoSync) => void] {
  const [sync, setSync] = useState<WorkspaceRepoSync | null>(null);

  useEffect(() => {
    let live = true;
    setSync(null);
    const stop = pollWhileVisible(async () => {
      try {
        const next = await workspaceRepoSync(workspaceId, workspaceRepoId);
        if (live) setSync(next);
      } catch {
        // Leave the last-known counts in place on a transient failure.
      }
    }, SYNC_REFRESH_INTERVAL_MS);
    return () => {
      live = false;
      stop();
    };
  }, [workspaceId, workspaceRepoId]);

  return [sync, setSync];
}

/**
 * Push/pull chips. Pull is surfaced first and highlighted — the priority when
 * both directions have work — covering both remote-branch commits and a base
 * that has moved on. Renders nothing when the branch is fully in sync.
 */
function SyncChips({ sync }: { sync: WorkspaceRepoSync }) {
  const pull = sync.behind + sync.baseBehind;
  const chips: ReactNode[] = [];
  if (pull > 0) {
    const label =
      sync.baseBehind > 0 && sync.behind > 0
        ? `↓ ${sync.behind} to pull · base +${sync.baseBehind}`
        : sync.baseBehind > 0
          ? `↓ base moved +${sync.baseBehind}`
          : `↓ ${sync.behind} to pull`;
    chips.push(
      <span key="pull" className="rounded bg-amber-900/40 px-1.5 py-0.5 text-amber-200">
        {label}
      </span>,
    );
  }
  if (sync.ahead > 0) {
    chips.push(
      <span key="push" className="rounded bg-zinc-800 px-1.5 py-0.5 text-zinc-300">
        ↑ {sync.ahead} to {sync.hasRemote ? "push" : "push (new branch)"}
      </span>,
    );
  }
  if (chips.length === 0) return null;
  return <span className="flex items-center gap-1.5">{chips}</span>;
}

const ACTION_BUSY: Record<WorkspaceRepoAction, string> = {
  pull: "Pulling…",
  "merge-base": "Merging…",
  push: "Pushing…",
};

/**
 * Pull, merge-base and push buttons for whichever directions have work. Each
 * runs once per click; a refusal or a conflicted merge is shown beside them,
 * to fix by hand or hand to the agent.
 */
function SyncActions({
  workspaceId,
  repo,
  sync,
  onSynced,
}: {
  workspaceId: string;
  repo: WorkspaceRepoDetail;
  sync: WorkspaceRepoSync;
  onSynced: (sync: WorkspaceRepoSync) => void;
}) {
  const [busy, setBusy] = useState<WorkspaceRepoAction | null>(null);
  const [note, setNote] = useState<{ text: string; tone: "ok" | "warn" | "error" } | null>(null);

  const run = async (action: WorkspaceRepoAction) => {
    setBusy(action);
    setNote(null);
    try {
      const result = await runWorkspaceRepoAction(workspaceId, repo.id, action);
      onSynced(result.sync);
      setNote({ text: result.message, tone: result.conflictCount > 0 ? "warn" : "ok" });
    } catch (e) {
      setNote({ text: e instanceof Error ? e.message : String(e), tone: "error" });
    } finally {
      setBusy(null);
    }
  };

  const actions: { action: WorkspaceRepoAction; label: string; title: string }[] = [];
  if (sync.behind > 0) {
    actions.push({
      action: "pull",
      label: "Pull",
      title: `Fast-forward ${repo.branch} to origin/${repo.branch}`,
    });
  }
  if (sync.baseBehind > 0) {
    actions.push({
      action: "merge-base",
      label: `Merge ${repo.baseBranch}`,
      title: `Merge origin/${repo.baseBranch} into ${repo.branch}. Conflicts are left in the worktree.`,
    });
  }
  if (sync.ahead > 0) {
    actions.push({
      action: "push",
      label: "Push",
      title: `Push ${repo.branch} to origin`,
    });
  }
  if (actions.length === 0 && !note) return null;

  return (
    <span className="flex items-center gap-1.5">
      {actions.map(({ action, label, title }) => (
        <button
          key={action}
          type="button"
          onClick={() => void run(action)}
          disabled={busy !== null}
          title={title}
          className="rounded border border-zinc-700 px-1.5 py-0.5 text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
        >
          {busy === action ? ACTION_BUSY[action] : label}
        </button>
      ))}
      {note && (
        <span
          role={note.tone === "error" ? "alert" : "status"}
          className={
            note.tone === "error"
              ? "text-red-400"
              : note.tone === "warn"
                ? "text-amber-300"
                : "text-zinc-500"
          }
        >
          {note.text}
        </span>
      )}
    </span>
  );
}

/**
 * Shown when the worktree has moved onto a branch the workspace doesn't
 * track, such as a new branch stacked on the one it started on. Tracking it
 * makes PR tracking, sync and archive follow the work.
 */
function BranchDrift({
  workspaceId,
  repo,
  checkedOut,
  onTracked,
}: {
  workspaceId: string;
  repo: WorkspaceRepoDetail;
  checkedOut: string;
  onTracked: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const track = async () => {
    setBusy(true);
    setError(null);
    try {
      const tracked = await trackCurrentBranch(workspaceId, repo.id);
      // The branch has moved either way; only the follow-up PR search failed.
      if (tracked.detectError) setError(`Couldn't search for PRs yet: ${tracked.detectError}`);
      onTracked();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <span className="flex flex-wrap items-center gap-1.5" data-testid="branch-drift">
      <span className="rounded bg-amber-900/40 px-1.5 py-0.5 text-amber-200">
        On <span className="font-mono">{checkedOut}</span>, tracking{" "}
        <span className="font-mono">{repo.branch}</span>
      </span>
      <button
        type="button"
        onClick={() => void track()}
        disabled={busy}
        title={`Track ${checkedOut} instead of ${repo.branch}. PRs from ${repo.branch} are unlinked and PRs are searched for again.`}
        className="rounded border border-zinc-700 px-1.5 py-0.5 text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
      >
        {busy ? "Tracking…" : "Track current branch"}
      </button>
      {error && (
        <span role="alert" className="text-red-400">
          {error}
        </span>
      )}
    </span>
  );
}

/** One line on what detection found, for the note beside its button. */
function summarizeDetection(found: DetectedPrs[]): { text: string; failed: boolean } {
  // The button only shows beside ready repos, and the server leaves out a
  // repo no configured provider can read, so an empty answer means no token.
  if (found.length === 0) {
    return { text: "No GitHub or Azure DevOps token can read these repos", failed: true };
  }
  const count = found.reduce((n, repo) => n + repo.prs.length, 0);
  return {
    text: count ? `Found ${count} PR${count === 1 ? "" : "s"}` : "No PR found",
    failed: false,
  };
}

/**
 * Searches every repo's branches for PRs now, rather than on the poller's
 * schedule, and adds what it finds. Reports what it found, or why it couldn't.
 */
export function DetectPrsButton({
  workspaceId,
  onDetected,
}: {
  workspaceId: string;
  onDetected: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<{ text: string; failed: boolean } | null>(null);

  const detect = async () => {
    setBusy(true);
    setNote(null);
    try {
      setNote(summarizeDetection(await detectWorkspacePrs(workspaceId)));
      onDetected();
    } catch (e) {
      setNote({ text: e instanceof Error ? e.message : String(e), failed: true });
    } finally {
      setBusy(false);
    }
  };

  return (
    <span className="flex items-center gap-1.5 text-xs">
      <button
        type="button"
        onClick={() => void detect()}
        disabled={busy}
        title="Search every branch in this workspace for pull requests now"
        className="rounded border border-zinc-700 px-1.5 py-0.5 text-zinc-400 hover:bg-zinc-800 disabled:opacity-50"
      >
        {busy ? "Detecting…" : "Detect PRs again"}
      </button>
      {note && (
        <span role="status" className={note.failed ? "text-red-400" : "text-zinc-500"}>
          {note.text}
        </span>
      )}
    </span>
  );
}

/**
 * Links a PR by number, for one that isn't on the worktree's branch or that
 * detection missed. Collapsed to a button until asked for.
 */
function LinkPrControl({
  workspaceId,
  repo,
  onLinked,
}: {
  workspaceId: string;
  repo: WorkspaceRepoDetail;
  onLinked: () => void;
}) {
  const [open, setOpen] = useState(false);
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (!open) {
    return (
      <button
        type="button"
        onClick={() => setOpen(true)}
        title={`Link a pull request to ${repo.repo.name} by its number`}
        className="rounded border border-zinc-700 px-1.5 py-0.5 text-zinc-400 hover:bg-zinc-800"
      >
        Link PR
      </button>
    );
  }

  const number = Number(value.trim().replace(/^#/, ""));
  const valid = Number.isInteger(number) && number > 0;
  const submit = async () => {
    if (!valid || busy) return;
    setBusy(true);
    setError(null);
    try {
      await linkWorkspacePr(workspaceId, repo.id, number);
      setOpen(false);
      setValue("");
      onLinked();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      className="flex items-center gap-1.5"
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <input
        // biome-ignore lint/a11y/noAutofocus: opened by an explicit click, to type straight away
        autoFocus
        value={value}
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") setOpen(false);
        }}
        placeholder="PR #"
        aria-label={`Pull request number for ${repo.repo.name}`}
        className="w-20 rounded border border-zinc-700 bg-zinc-900 px-1.5 py-0.5 font-mono text-zinc-200"
      />
      <button
        type="submit"
        disabled={!valid || busy}
        className="rounded border border-indigo-700/60 bg-indigo-900/30 px-1.5 py-0.5 text-indigo-200 hover:bg-indigo-900/60 disabled:opacity-50"
      >
        {busy ? "Linking…" : "Link"}
      </button>
      <button
        type="button"
        onClick={() => setOpen(false)}
        className="px-1 py-0.5 text-zinc-500 hover:text-zinc-300"
      >
        Cancel
      </button>
      {error && (
        <span role="alert" className="text-red-400">
          {error}
        </span>
      )}
    </form>
  );
}

/** One linked PR: its state and checks, and buttons to review, open, copy or unlink it. */
function PrRow({
  workspaceId,
  repo,
  pr,
  onChanged,
}: {
  workspaceId: string;
  repo: WorkspaceRepoDetail;
  pr: WorkspaceRepoPr;
  onChanged: () => void;
}) {
  const [unlinking, setUnlinking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const summary = buildPrSummary(repo, pr);
  const conflicts = hasConflicts(pr.mergeable);
  const number = pr.prNumber;
  if (number === null) return null;
  // Named only when it isn't the worktree's own branch, such as a stack layer.
  const otherBranch = pr.headBranch && pr.headBranch !== repo.branch ? pr.headBranch : null;

  const unlink = async () => {
    setUnlinking(true);
    setError(null);
    try {
      await unlinkWorkspacePr(workspaceId, repo.id, number);
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setUnlinking(false);
    }
  };

  return (
    <div
      data-testid="workspace-pr"
      className={`flex flex-wrap items-center gap-x-3 gap-y-1 ${pr.prState === "closed" ? "opacity-60" : ""}`}
    >
      <span className="flex items-center gap-1.5">
        <span className="font-mono text-zinc-400">#{number}</span>
        <span
          className={`rounded px-1.5 py-0.5 ${PR_STATE_STYLES[pr.prState ?? "open"] ?? "bg-zinc-800 text-zinc-300"}`}
        >
          {pr.prState ?? "open"}
        </span>
        {pr.isDraft && (
          <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-zinc-400">draft</span>
        )}
        {pr.reviewDecision === "approved" && (
          <span className="rounded bg-emerald-900/50 px-1.5 py-0.5 text-emerald-200">approved</span>
        )}
        {pr.reviewDecision === "changes_requested" && (
          <span className="rounded bg-amber-900/50 px-1.5 py-0.5 text-amber-200">
            changes requested
          </span>
        )}
        {otherBranch && <span className="font-mono text-zinc-500">{otherBranch}</span>}
      </span>
      <span className={ROLLUP_COLOR[pr.checkRollup]}>{ROLLUP_LABEL[pr.checkRollup]}</span>
      {conflicts && (
        <span className="rounded bg-red-900/50 px-1.5 py-0.5 text-red-200">⚠ merge conflicts</span>
      )}
      <span className="flex items-center gap-1.5">
        {summary && (
          <>
            <button
              type="button"
              onClick={() => requestOpenPr(summary)}
              className="rounded border border-indigo-700/60 bg-indigo-900/30 px-1.5 py-0.5 text-indigo-200 hover:bg-indigo-900/60"
            >
              Review
            </button>
            <button
              type="button"
              onClick={() => pr.prUrl && openExternal(pr.prUrl)}
              className="rounded border border-zinc-700 px-1.5 py-0.5 text-zinc-300 hover:bg-zinc-800"
            >
              Open ↗
            </button>
            <CopyLinkButton
              url={summary.url}
              subject="PR link"
              title={`Copy the link to ${repo.repo.name} #${number}`}
            />
          </>
        )}
        <button
          type="button"
          onClick={() => void unlink()}
          disabled={unlinking}
          title={`Stop showing #${number} in this workspace. Searching its branches won't add it back.`}
          className="px-1 py-0.5 text-zinc-500 hover:text-zinc-300 disabled:opacity-50"
        >
          Unlink
        </button>
      </span>
      {error && (
        <span role="alert" className="text-red-400">
          {error}
        </span>
      )}
    </div>
  );
}

/** A repo with more PRs than this shows only its main one until asked for the rest. */
const MAX_PRS_SHOWN = 3;

/**
 * A repo's linked PRs. Past {@link MAX_PRS_SHOWN} the main PR stays and the
 * rest fold behind a button with a count per state, so a failing PR still
 * shows while the list is folded. Unfolded, the rest scroll in a fixed height
 * to leave room for the terminal below.
 */
function PrRows({
  workspaceId,
  repo,
  onChanged,
}: {
  workspaceId: string;
  repo: WorkspaceRepoDetail;
  onChanged: () => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const row = (pr: WorkspaceRepoPr) => (
    <PrRow key={pr.prNumber} workspaceId={workspaceId} repo={repo} pr={pr} onChanged={onChanged} />
  );
  const prs = repo.prs.filter((pr) => pr.prNumber !== null);
  if (prs.length <= MAX_PRS_SHOWN) return prs.map(row);

  // The server lists the main PR first.
  const rest = prs.slice(1);
  return (
    <>
      {prs.slice(0, 1).map(row)}
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <button
          type="button"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
          className="rounded border border-zinc-700 px-1.5 py-0.5 text-zinc-400 hover:bg-zinc-800"
        >
          {expanded ? `▾ Hide ${rest.length} PRs` : `▸ Show ${rest.length} more PRs`}
        </button>
        {prGlanceCounts(rest).map(({ glance, icon, status, className, count }) => (
          <span
            key={glance}
            role="img"
            title={`${status}: ${count}`}
            aria-label={`${status}: ${count}`}
            className={className}
          >
            {icon} {count}
          </span>
        ))}
      </div>
      {expanded && (
        <div data-testid="workspace-more-prs" className="max-h-40 space-y-1 overflow-y-auto">
          {rest.map(row)}
        </div>
      )}
    </>
  );
}

/**
 * A prominent, always-visible PR + branch status block for one workspace repo:
 * the PRs linked to it with their state, checks and merge conflicts, and the
 * branch's push/pull divergence — surfaced on the workspace page rather than
 * hidden inside the side-panel tab.
 */
export default function WorkspacePrStatus({
  workspaceId,
  repo,
  showRepoName,
  onPrsChanged,
}: {
  workspaceId: string;
  repo: WorkspaceRepoDetail;
  /** Prefix the block with the repo name (for multi-repo workspaces). */
  showRepoName: boolean;
  /**
   * Called after a PR is linked or unlinked, or the tracked branch changes, to
   * re-read the workspace.
   */
  onPrsChanged: () => void;
}) {
  const [sync, setSync] = useRepoSync(workspaceId, repo.id);
  const stackResource = useRepoStack(workspaceId, repo);
  const stack = multiLayerStack(stackResource);

  return (
    <div className="space-y-1 text-xs">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        {showRepoName && <span className="font-medium text-zinc-300">{repo.repo.name}</span>}
        {/* A stack's layers are PRs the poller may not have linked, so the
            stack line below speaks for the repo instead. */}
        {repo.prs.length === 0 && !stack && (
          <span className="text-zinc-500">
            {repo.prsPolledAt ? "No PR yet" : "PR not polled yet"}
          </span>
        )}
        {repo.prsPollError && (
          <span className="text-red-400" title={repo.prsPollError}>
            Couldn't search for PRs: {repo.prsPollError}
          </span>
        )}
        {sync && <SyncChips sync={sync} />}
        {sync && (
          <SyncActions workspaceId={workspaceId} repo={repo} sync={sync} onSynced={setSync} />
        )}
        {sync?.checkedOutBranch && sync.checkedOutBranch !== repo.branch && (
          <BranchDrift
            workspaceId={workspaceId}
            repo={repo}
            checkedOut={sync.checkedOutBranch}
            onTracked={onPrsChanged}
          />
        )}
        <LinkPrControl workspaceId={workspaceId} repo={repo} onLinked={onPrsChanged} />
      </div>
      {stack && (
        <WorkspaceStackLayer
          repo={repo}
          stack={stack}
          refreshing={stackResource.refreshing}
          onRefresh={() => void stackResource.refresh()}
        />
      )}
      <PrRows workspaceId={workspaceId} repo={repo} onChanged={onPrsChanged} />
    </div>
  );
}
