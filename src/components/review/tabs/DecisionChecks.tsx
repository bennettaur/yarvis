import { useEffect, useState } from "react";
import { cancelAgentRun } from "../../../lib/agentRuns";
import type { DecisionCheckSubject } from "../../../lib/repos";
import type { ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import {
  type DecisionCheckResult,
  type DecisionCheckStatus,
  startDecisionChecks,
} from "../../../lib/reviewWorkspaces/decisionChecks";
import { Loader } from "../../ai-elements/loader";
import { useDecisionChecks } from "./reviewData";
import { Location, type OpenLocation } from "./VerificationReportView";

/** How often the checks are re-read while a run goes. */
const POLL_MS = 3000;

const STATUS: Record<DecisionCheckStatus, { label: string; className: string }> = {
  failed: { label: "Failed", className: "border-red-800 text-red-300" },
  notJudged: { label: "Not judged", className: "border-amber-800 text-amber-300" },
  unsure: { label: "Unsure", className: "border-amber-800 text-amber-300" },
  passed: { label: "Passed", className: "border-emerald-800 text-emerald-300" },
};

function StatusChip({ status }: { status: DecisionCheckStatus }) {
  const { label, className } = STATUS[status];
  return <span className={`shrink-0 rounded border px-1.5 text-[11px] ${className}`}>{label}</span>;
}

/** Which files or claims the answer covers, for what their list doesn't show. */
function coverage(result: DecisionCheckResult, asksAbout: DecisionCheckSubject): string {
  const { files, passedFiles, skippedBinary, skippedLockfiles } = result;
  const parts = [];
  if (passedFiles > 0) parts.push(`${passedFiles} passed`);
  if (skippedBinary > 0) parts.push(`${skippedBinary} binary skipped`);
  if (skippedLockfiles > 0) {
    parts.push(`${skippedLockfiles} ${skippedLockfiles === 1 ? "lockfile" : "lockfiles"} skipped`);
  }
  if (asksAbout === "claims") return parts.length === 0 ? "" : `Claims: ${parts.join(", ")}.`;
  const nothingJudged = files.length + passedFiles === 0;
  if (parts.length === 0) return nothingJudged ? "No changed file was judged." : "";
  return `Files: ${parts.join(", ")}${nothingJudged ? ", so nothing was judged" : ""}.`;
}

/**
 * The repo's yes/no checks, answered by the decision model. Its own card
 * below the report, because the answers are advice on trial: they never reach
 * the report or its verdict. A repo with no checks shows nothing.
 */
export default function DecisionChecks({
  workspaceId,
  pr,
  claimsResult,
  onOpen,
}: {
  workspaceId: string;
  pr: ReviewWorkspacePr;
  /** `claimsResultKey` of the PR's checklist. */
  claimsResult: string;
  onOpen: OpenLocation;
}) {
  const { data, error, refresh } = useDecisionChecks(workspaceId, pr.id, claimsResult);
  const [actionError, setActionError] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);
  const run = data?.run ?? null;
  const running = run?.status === "running";
  useEffect(() => {
    if (!running) return;
    const timer = setInterval(() => void refresh(), POLL_MS);
    return () => clearInterval(timer);
  }, [running, refresh]);

  if (error && !data) {
    return <p className="text-xs text-red-400">Couldn't read the decision checks: {error}</p>;
  }
  if (!data || data.checks.length === 0) return null;

  const act = async (action: () => Promise<unknown>) => {
    setActionError(null);
    try {
      await action();
    } catch (e) {
      setActionError(e instanceof Error ? e.message : String(e));
    }
    await refresh();
  };
  const start = async () => {
    setStarting(true);
    await act(() => startDecisionChecks(workspaceId, pr.id));
    setStarting(false);
  };
  const notReady = pr.status !== "ready" || pr.worktreeStatus !== "ready";
  // A new base can add files to the diff without moving the head.
  const older =
    data.resultHeadSha === null
      ? null
      : data.resultHeadSha !== pr.headSha
        ? `older head (${data.resultHeadSha.slice(0, 7)})`
        : data.resultMergeBaseSha !== pr.mergeBaseSha
          ? "older base"
          : null;

  return (
    <section
      aria-label="Decision checks"
      className="space-y-2 rounded-lg border border-zinc-800 p-3 text-sm"
    >
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="font-medium text-zinc-200">Decision checks</h2>
        <span className="rounded border border-zinc-700 px-1.5 text-[11px] text-zinc-400">
          Experimental
        </span>
        {older && (
          <span className="rounded border border-amber-800 px-1.5 text-[11px] text-amber-300">
            {older}
          </span>
        )}
        <span className="ml-auto flex items-center gap-2">
          {running && (
            <span className="flex items-center gap-1.5 text-xs text-zinc-400">
              {run.live ? (
                <>
                  <Loader size={12} /> Running
                </>
              ) : (
                "Running in another Yarvis instance"
              )}
            </span>
          )}
          {running && run.live && (
            <button
              type="button"
              onClick={() => void act(() => cancelAgentRun(run.id))}
              className="rounded border border-zinc-700 px-2 py-0.5 text-xs text-zinc-300 hover:bg-zinc-800"
            >
              Cancel
            </button>
          )}
          {!running && (
            <button
              type="button"
              onClick={() => void start()}
              disabled={starting || notReady || !data.modelReady}
              title={notReady ? "Waiting for the checkout" : undefined}
              className="rounded border border-zinc-700 px-2 py-0.5 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
            >
              {starting ? "Starting…" : run ? "Re-run" : "Run"}
            </button>
          )}
        </span>
      </div>
      <p className="text-xs text-zinc-500">
        This repo's yes/no checks, answered by the decision model from each file's diff, or from the
        code cited for a claim. They don't change the report or its verdict.
        {data.resultModel && ` Judged by ${data.resultModel}.`}
      </p>
      {!data.modelReady && (
        <p className="text-xs text-amber-300">
          No decision model is set up. Choose one in Settings → Tools & MCP to run these.
        </p>
      )}
      <ul className="divide-y divide-zinc-800/60">
        {data.checks.map(({ name, question, asksAbout, result }) => (
          <li key={name} className="py-1.5">
            <div className="flex items-center gap-2">
              <span className="min-w-0 truncate text-zinc-200" title={question}>
                {name}
              </span>
              {result ? (
                <StatusChip status={result.status} />
              ) : (
                <span className="text-xs text-zinc-500">Not run</span>
              )}
            </div>
            {result && (
              <>
                <p className="text-[11px] text-zinc-500">{coverage(result, asksAbout)}</p>
                <ul className="ml-3 space-y-1">
                  {result.files.map((f) => (
                    <li
                      key={`${f.path}:${f.line}:${f.claim}:${f.note}`}
                      className="text-xs text-zinc-400"
                    >
                      <span className="flex flex-wrap items-center gap-1.5">
                        <StatusChip status={f.status} />
                        <Location path={f.path} line={f.line} onOpen={onOpen} />
                        {f.probability !== null && (
                          <span
                            title={
                              asksAbout === "claims"
                                ? "How likely the model thinks the code doesn't support this claim"
                                : "How likely the model thinks this breaks the rule"
                            }
                          >
                            {Math.round(f.probability * 100)}%
                          </span>
                        )}
                      </span>
                      {/* Model-written, so shown as plain text. */}
                      {f.claim && <p className="text-zinc-300">{f.claim}</p>}
                      {f.note && <p>{f.note}</p>}
                    </li>
                  ))}
                </ul>
              </>
            )}
          </li>
        ))}
      </ul>
      {!running && run?.status === "failed" && (
        <p className="text-xs text-red-400">The last run failed: {run.error}</p>
      )}
      {!running && run?.status === "cancelled" && (
        <p className="text-xs text-zinc-500">The last run was cancelled.</p>
      )}
      {(actionError ?? error) && (
        <p role="alert" className="text-xs text-red-400">
          {actionError ?? error}
        </p>
      )}
    </section>
  );
}
