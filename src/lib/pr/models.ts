import { ensureOk, sidecarFetch } from "../api";
import type { ModelSelection } from "../complexityModels";
import { type Resource, useCachedResource } from "../resourceCache";
import type { ReportSection } from "../reviewWorkspaces/verification";

/**
 * Which provider/model backs each PR review feature. Lives server-side, like
 * `complexityModels.ts`, because the server picks the model when it runs the
 * tour or answers a question.
 */

export const PR_MODEL_FEATURES = ["guide", "ask"] as const;

/** `guide` writes the guided review (the tour); `ask` answers line questions. */
export type PrModelFeature = (typeof PR_MODEL_FEATURES)[number];

export type PrModelConfig = Record<PrModelFeature, ModelSelection | null>;

export const DEFAULT_PR_MODEL_CONFIG: PrModelConfig = {
  guide: null,
  ask: null,
};

export async function getPrModelConfig(): Promise<PrModelConfig> {
  const res = await sidecarFetch("/api/pr-models");
  await ensureOk(res, "PR model config");
  return res.json();
}

/**
 * Each verification section takes a Claude Code model alias and effort rather
 * than a provider/model pair. On an OpenCode or Pi harness the alias is a tier
 * that `harnessModels` maps to one of that CLI's models, and effort doesn't
 * apply. The budget, when the user sets one, only warns: a run estimated over
 * it asks first, and nothing stops it once agreed.
 */
export const VERIFICATION_MODELS = ["sonnet", "opus", "haiku"] as const;

export type VerificationModel = (typeof VERIFICATION_MODELS)[number];

export const VERIFICATION_MODEL_LABELS: Record<VerificationModel, string> = {
  sonnet: "Claude Sonnet",
  opus: "Claude Opus",
  haiku: "Claude Haiku",
};

/** Claude Code's `--effort` levels; mirrors `CLAUDE_EFFORTS` in `server/crates/yarvis-agent-cli/src/claude_cli.rs`. */
export const VERIFICATION_EFFORTS = ["low", "medium", "high", "xhigh", "max"] as const;

export type VerificationEffort = (typeof VERIFICATION_EFFORTS)[number];

/** A model and effort for a run; either left out means "whatever applies otherwise". */
export interface RunChoice {
  model?: VerificationModel;
  effort?: VerificationEffort;
}

/** A budget as its settings field shows it: 0, no budget, is empty. */
export const budgetText = (budget: number) => (budget ? String(budget) : "");

export interface VerificationRunConfig {
  /** 0 is no budget. */
  maxBudgetUsd: number;
  /** The user's overrides, by section name. */
  sections: Partial<Record<ReportSection, RunChoice>>;
  /** The agent harness the checks run with; left out, the built-in agent. */
  harness?: string;
  /**
   * By harness id: the model an OpenCode or Pi harness runs each tier on,
   * since a section's model is a Claude Code alias.
   */
  harnessModels?: Record<string, HarnessModels>;
  /** The harnesses a check can run with: the built-in agent first, then saved Claude Code, OpenCode and Pi ones. */
  harnesses: { id: string; name: string; kind: "claude-code" | "opencode" | "pi" }[];
  /** The check that judges the others' findings, off until turned on. */
  secondOpinion: {
    enabled: boolean;
    /** The harness it runs with; left out, the same one as the checks. */
    harness?: string;
  };
  /** The checks that, with these settings, run on the second opinion's model. */
  secondOpinionSameModel: ReportSection[];
  /** Start a report for a PR a coding session links, when its commit has none. */
  startOnLink: boolean;
  /** Every section, in report order, with what it runs on when not overridden. */
  sectionDefaults: {
    section: ReportSection;
    label: string;
    model: VerificationModel;
    effort: VerificationEffort;
  }[];
}

export interface VerificationRunConfigPatch {
  /** 0 clears it. */
  maxBudgetUsd?: number;
  /** Replaces each named section's override; an empty one puts it back on its default. */
  sections?: Partial<Record<ReportSection, RunChoice>>;
  /** `null` goes back to the built-in agent. */
  harness?: string | null;
  /** Replaces each named harness's tiers; `null` clears them. */
  harnessModels?: Record<string, HarnessModels | null>;
  /** `harness: null` goes back to the checks' harness. */
  secondOpinion?: { enabled?: boolean; harness?: string | null };
  startOnLink?: boolean;
}

/**
 * The model an OpenCode or Pi harness runs each tier on, as `provider/model`,
 * with OpenCode's optional `#variant` or Pi's `:thinking` level.
 */
export type HarnessModels = Partial<Record<VerificationModel, string>>;

/** Mirrors `valid_harness_model` in `server/crates/yarvis-server/src/features/pr/models.rs`. */
export const HARNESS_MODEL_PATTERN = /^[A-Za-z0-9][\w.-]*\/[^\s#]+(#[\w.-]+)?$/;

/** Mirrors `model_fits_harness` in `server/crates/yarvis-server/src/features/pr/models.rs`: Pi has no `#variant`. */
export function modelFitsHarness(kind: string, model: string): boolean {
  return HARNESS_MODEL_PATTERN.test(model) && (kind !== "pi" || !model.includes("#"));
}

/** Cache key for the verification settings; Settings invalidates it on save. */
export const VERIFICATION_SETTINGS_KEY = "pr-models:verification";

/** The verification settings, cached for the tabs that show the harness choice. */
export function useVerificationSettings(): Resource<VerificationRunConfig> {
  return useCachedResource(VERIFICATION_SETTINGS_KEY, getVerificationRunConfig);
}

/** Mirrors `VERIFICATION_BUDGET_MIN_USD` in `server/crates/yarvis-server/src/features/pr/models.rs`. */
export const VERIFICATION_BUDGET_MIN_USD = 0.25;

export async function getVerificationRunConfig(): Promise<VerificationRunConfig> {
  const res = await sidecarFetch("/api/pr-models/verification");
  await ensureOk(res, "verification report settings");
  return res.json();
}

/** Saves the given fields, leaving the rest as they are. */
export async function saveVerificationRunConfig(
  patch: VerificationRunConfigPatch,
): Promise<VerificationRunConfig> {
  const res = await sidecarFetch("/api/pr-models/verification", {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
  await ensureOk(res, "save verification report settings");
  return res.json();
}

/**
 * The "What's changed" summary on a re-review: a Claude Code model, its own
 * budget, and whether it starts by itself when the tab opens.
 */
export interface RereviewRunConfig {
  model: VerificationModel;
  /** 0 is no budget. */
  maxBudgetUsd: number;
  autoStart: boolean;
}

export async function getRereviewRunConfig(): Promise<RereviewRunConfig> {
  const res = await sidecarFetch("/api/pr-models/rereview");
  await ensureOk(res, "re-review summary settings");
  return res.json();
}

/** Saves the given fields, leaving the rest as they are. */
export async function saveRereviewRunConfig(
  patch: Partial<RereviewRunConfig>,
): Promise<RereviewRunConfig> {
  const res = await sidecarFetch("/api/pr-models/rereview", {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
  await ensureOk(res, "save re-review summary settings");
  return res.json();
}

/** Saves the given features, leaving the rest as they are; `null` clears one. */
export async function savePrModelConfig(patch: Partial<PrModelConfig>): Promise<PrModelConfig> {
  const res = await sidecarFetch("/api/pr-models", {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
  await ensureOk(res, "save PR model config");
  return res.json();
}
