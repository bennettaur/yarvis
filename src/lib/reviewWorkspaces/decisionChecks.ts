import type { AgentRunStatus } from "../agentRuns";
import { ensureOk, sidecarFetch } from "../api";
import type { DecisionCheck, DecisionCheckSubject } from "../repos";

/**
 * A repo's decision checks on one PR: yes/no questions the decision model
 * answers. Experimental, and apart from the verification report: nothing here
 * feeds the report or its verdict.
 */

/** Mirrors the server's `Status` in `review_workspaces/decision_checks.rs`. */
export type DecisionCheckStatus = "failed" | "notJudged" | "unsure" | "passed";

export interface DecisionCheckFile {
  /** For a claim, the path cited for it. Empty when there is none. */
  path: string;
  /** Set when this is about a claim rather than a file. */
  claim?: string;
  /** The line cited for the claim. */
  line?: number;
  status: DecisionCheckStatus;
  /** How likely the model thought the rule is broken; null when it doesn't say. */
  probability: number | null;
  /** The model's reason, or why it wasn't judged. */
  note: string | null;
}

export interface DecisionCheckResult {
  status: DecisionCheckStatus;
  /** Every file or claim that didn't pass, worst first. */
  files: DecisionCheckFile[];
  passedFiles: number;
  skippedBinary: number;
  skippedLockfiles: number;
}

export interface DecisionChecksState {
  /** Whether a usable decision model is saved. Always false for a repo with no checks. */
  modelReady: boolean;
  /** The repo's checks as saved now; `result` is null until one is judged as it stands. */
  checks: (Pick<DecisionCheck, "name" | "question"> & {
    asksAbout: DecisionCheckSubject;
    result: DecisionCheckResult | null;
  })[];
  /** What the results were judged on, and by which model; null with no result to show. */
  resultHeadSha: string | null;
  resultMergeBaseSha: string | null;
  resultModel: string | null;
  /** The newest run, whose answers are the results above only once it succeeds. */
  run: {
    id: string;
    status: AgentRunStatus;
    error: string | null;
    /** Whether it runs in this Yarvis instance, which is the one that can cancel it. */
    live: boolean;
  } | null;
}

const path = (workspaceId: string, prId: string) =>
  `/api/review-workspaces/${workspaceId}/prs/${prId}/decision-checks`;

export async function getDecisionChecks(
  workspaceId: string,
  prId: string,
): Promise<DecisionChecksState> {
  const res = await sidecarFetch(path(workspaceId, prId));
  await ensureOk(res, "read decision checks");
  return res.json();
}

/** Starts a run on the PR's head, or answers with the one already running. */
export async function startDecisionChecks(
  workspaceId: string,
  prId: string,
): Promise<{ runId: string; existing: boolean }> {
  const res = await sidecarFetch(path(workspaceId, prId), { method: "POST" });
  await ensureOk(res, "run decision checks");
  return res.json();
}
