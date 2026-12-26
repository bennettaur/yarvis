import { useState } from "react";
import { invalidate } from "../../../lib/resourceCache";
import type { MutationTestingState } from "../../../lib/reviewWorkspaces/mutation";
import {
  type ClaimProofRun,
  cancelClaimProof,
  startClaimProof,
  type VerificationClaim,
} from "../../../lib/reviewWorkspaces/verification";
import { Loader } from "../../ai-elements/loader";
import { verificationKey } from "./reviewData";

/** How many claims have a test that hasn't been run on this commit. */
export const unprovenTests = (claims: readonly VerificationClaim[]) =>
  claims.filter((c) => c.proofTest && (!c.proof?.current || c.proof.outcome === "not-run")).length;

/** The claims whose tests can be run, and the button that runs them. Nothing runs until it is clicked. */
export default function ClaimProofPanel({
  workspaceId,
  prId,
  headSha,
  claimsRunId,
  claims,
  run,
  gate,
  onOpenSetup,
}: {
  workspaceId: string;
  prId: string;
  headSha: string;
  claimsRunId: string;
  claims: readonly VerificationClaim[];
  run: ClaimProofRun | undefined;
  /** Whether this PR's tests may run, by mutation testing's rules. Null while it loads. */
  gate: Pick<MutationTestingState, "blocked"> | null;
  onOpenSetup: () => void;
}) {
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  /** The run being stopped, which takes a moment to end. */
  const [stopping, setStopping] = useState<string | null>(null);
  const runnable = claims.filter((c) => c.proofTest);
  if (runnable.length === 0) return null;
  if (run?.status === "running") {
    const stop = async () => {
      setStopping(run.id);
      setError(null);
      try {
        await cancelClaimProof(workspaceId, prId);
      } catch (e) {
        setStopping(null);
        setError(e instanceof Error ? e.message : String(e));
      } finally {
        invalidate(verificationKey(prId));
      }
    };
    return (
      <div className="space-y-1 text-sm text-zinc-400">
        <div className="flex items-center gap-2">
          <Loader /> Running the claims' tests on the base and the head…
          <button
            type="button"
            onClick={() => void stop()}
            disabled={stopping === run.id}
            className="text-xs text-sky-400 hover:text-sky-300 disabled:opacity-50"
          >
            {stopping === run.id ? "Stopping…" : "Stop"}
          </button>
        </div>
        {error && (
          <p role="alert" className="text-xs text-red-400">
            {error}
          </p>
        )}
      </div>
    );
  }

  const blocked = gate?.blocked;
  const confirm = !!blocked?.needsTestConfirmation;
  const start = async () => {
    setStarting(true);
    setError(null);
    try {
      await startClaimProof(workspaceId, prId, { headSha, claimsRunId, confirmRunTests: confirm });
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setStarting(false);
      invalidate(verificationKey(prId));
    }
  };
  const failure = error ?? run?.error;
  const left = unprovenTests(claims);
  return (
    <div className="space-y-1 text-sm">
      <details>
        <summary className="cursor-pointer text-zinc-300 hover:text-zinc-100">
          {left === 0
            ? "Run the claims' tests again"
            : left < runnable.length
              ? `${left} of ${runnable.length} claims' tests haven't run yet`
              : runnable.length === 1
                ? "1 claim has a test that could prove it"
                : `${runnable.length} claims have a test that could prove them`}
        </summary>
        <div className="mt-2 space-y-2 pl-4">
          <ul className="space-y-1.5 text-xs">
            {runnable.map((c) => (
              <li key={`${c.source}:${c.claim}`}>
                <span className="text-zinc-200">{c.claim}</span>
                <p className="text-zinc-400">
                  {c.proofTest?.name}: {c.proofTest?.reason}
                  {c.proofTest?.slow != null && (
                    <span className="text-zinc-500"> ({c.proofTest.slow ? "slow" : "quick"})</span>
                  )}
                  {c.proofTest?.keepsBehaviour && (
                    <span className="block text-zinc-500">
                      Should pass with and without the change.
                    </span>
                  )}
                </p>
              </li>
            ))}
          </ul>
          {blocked && !confirm ? (
            <p className="text-xs text-amber-200">
              Can't run them yet: {blocked.reason}.{" "}
              <button
                type="button"
                onClick={onOpenSetup}
                className="text-sky-400 hover:text-sky-300"
              >
                Open setup
              </button>
            </p>
          ) : (
            <>
              <p className="text-xs text-zinc-500">
                Each test runs twice with this PR and twice without it, in a sandbox.
              </p>
              {confirm && (
                <p className="text-xs text-amber-200">
                  This repo has no setup script, so the tests run on the checkout as it is. Starting
                  is your agreement to run this PR's tests.
                </p>
              )}
              <button
                type="button"
                onClick={() => void start()}
                disabled={starting || !gate}
                className="rounded bg-sky-700 px-3 py-1 text-xs text-white hover:bg-sky-600 disabled:opacity-50"
              >
                {starting ? "Starting…" : "Run these tests"}
              </button>
            </>
          )}
        </div>
      </details>
      {failure && (
        <p role="alert" className="text-xs text-red-400">
          The claims' tests didn't run: {failure}
        </p>
      )}
    </div>
  );
}
