import { ensureOk, sidecarFetch } from "./api";
import type { ModelSelection } from "./complexityModels";

/** Off, showing or recording what it would decide without acting, or acting on it. */
export type DecisionMode = "off" | "trial" | "on";
/** The mode of a use that can only be tried. */
export type TrialMode = Exclude<DecisionMode, "on">;

/**
 * The decision model (a catalogue model tagged `decision`) and the features
 * that use it. Lives server-side because the chat turn that asks it runs in
 * the server.
 */
export interface DecisionModelConfig {
  model: ModelSelection | null;
  /**
   * Let the decision model approve an MCP tool call before the user is asked.
   * On trial or on, every approval in chat shows its verdict.
   */
  autoApproveTools: DecisionMode;
  /** Let it approve a heads-down call to an MCP tool the user has approved in similar situations. */
  autoApproveHeadsDown: DecisionMode;
  /** Let it pick the complexity tier for a specialist that names no model of its own. */
  routeComplexity: boolean;
  /** Let it pick the specialist for a delegation that names none. */
  pickSpecialists: boolean;
  /** Let it keep a new attention item from sending a notification. */
  triageAttention: DecisionMode;
  /** Let it save facts from the user's messages and replace outdated memories. */
  decideMemory: DecisionMode;
  /** Ask it about each place a report's malicious-intent check looked at, and record the answer. */
  reviewTriage: TrialMode;
  /** Let it flag a web page the assistant fetched as malicious or a prompt injection. */
  checkWebPages: boolean;
}

export const DEFAULT_DECISION_MODEL_CONFIG: DecisionModelConfig = {
  model: null,
  autoApproveTools: "off",
  autoApproveHeadsDown: "off",
  routeComplexity: false,
  pickSpecialists: false,
  triageAttention: "off",
  decideMemory: "off",
  reviewTriage: "off",
  checkWebPages: false,
};

export async function getDecisionModelConfig(): Promise<DecisionModelConfig> {
  const res = await sidecarFetch("/api/decision-model");
  await ensureOk(res, "decision model config");
  return res.json();
}

/** Saves the given fields, leaving the rest as they are; `model: null` clears the selection. */
export async function saveDecisionModelConfig(
  patch: Partial<DecisionModelConfig>,
): Promise<DecisionModelConfig> {
  const res = await sidecarFetch("/api/decision-model", {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
  await ensureOk(res, "save decision model config");
  return res.json();
}

/** What the decision model said about a tool call waiting for the user. */
export interface DecisionReview {
  /** `no-answer` when the review failed or the call was too long to show it whole. */
  decision: "approve" | "ask" | "no-answer";
  /** The model's reason, or why it gave no answer. */
  reason: string;
}

/** A made-up tool call, labelled with whether it may run without asking the user. */
export interface DecisionEval {
  id: string;
  title: string;
  expect: "approve" | "ask";
}

export interface DecisionEvalResult extends DecisionReview {
  passed: boolean;
  model: ModelSelection;
  elapsedMs: number;
}

export async function listDecisionEvals(): Promise<DecisionEval[]> {
  const res = await sidecarFetch("/api/decision-evals");
  await ensureOk(res, "decision evals");
  return res.json();
}

/** Puts one case to the saved decision model. */
export async function runDecisionEval(
  id: string,
  signal?: AbortSignal,
): Promise<DecisionEvalResult> {
  const res = await sidecarFetch(`/api/decision-evals/${id}`, { method: "POST", signal });
  await ensureOk(res, "decision eval");
  return res.json();
}

export interface DecisionOption {
  value: string;
  description?: string;
}

/** A playground run: a decision specialist by name, or instructions with options. */
export type DecisionTrial = { input: string; options?: DecisionOption[] } & (
  | { specialist: string }
  | { instructions: string; options: DecisionOption[] }
);

export interface DecisionTrialResult {
  choice: string;
  reason: string;
  /** The decision model that answered. */
  model: ModelSelection;
  elapsedMs: number;
}

/** Asks the saved decision model once. A failed call throws with the server's reason. */
export async function tryDecision(trial: DecisionTrial): Promise<DecisionTrialResult> {
  const res = await sidecarFetch("/api/decision-playground", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(trial),
  });
  await ensureOk(res, "try a decision");
  return res.json();
}

/** The decisions the server keeps a record of. */
export const RECORDED_DECISIONS = [
  { id: "attention-triage", label: "Notifications to keep quiet" },
  { id: "memory-save", label: "Facts to save" },
  { id: "memory-replace", label: "Memories to replace" },
  { id: "report-tripwire", label: "Report tripwires" },
] as const;
export type RecordedDecision = (typeof RECORDED_DECISIONS)[number]["id"];

export interface DecisionRecord {
  id: string;
  mode: "trial" | "on";
  /** Null when the model gave no usable answer. */
  choice: string | null;
  reason: string;
  acted: boolean;
  elapsedMs: number;
  createdAt: string;
  subject: string | null;
  detail: string | null;
  /** What really happened, or null when there is nothing to compare. */
  outcome: string | null;
}

export interface DecisionReport {
  /** How often each answer went with each outcome, over every record kept. */
  tallies: { choice: string | null; outcome: string | null; count: number }[];
  /** The latest records, newest first. */
  records: DecisionRecord[];
}

export async function getDecisionReport(decision: RecordedDecision): Promise<DecisionReport> {
  const res = await sidecarFetch(`/api/decision-records?decision=${decision}`);
  await ensureOk(res, "decision records");
  return res.json();
}
