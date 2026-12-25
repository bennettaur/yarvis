import { ensureOk, sidecarFetch } from "../api";

/**
 * How a mutation-testing pass is sized: the Claude Code model and budget of
 * its planning run and of its explanation run, how many mutants it makes, and
 * how long one test command may run. Kept by the server, which reads it when
 * a pass starts.
 */
export interface MutationTestingConfig {
  /** A Claude Code model alias or id; null is Claude Code's own default. */
  planningModel: string | null;
  /** 0 is no budget, here and for the explanation. */
  planningBudgetUsd: number;
  explanationModel: string | null;
  explanationBudgetUsd: number;
  maxMutants: number;
  testTimeoutCapSeconds: number;
}

export const DEFAULT_MUTATION_TESTING_CONFIG: MutationTestingConfig = {
  planningModel: "sonnet",
  planningBudgetUsd: 0,
  explanationModel: "sonnet",
  explanationBudgetUsd: 0,
  maxMutants: 12,
  testTimeoutCapSeconds: 300,
};

/**
 * The limits the server enforces, so the inputs can say so before a save is
 * refused. A budget can also be 0, for none. Keep in sync with
 * `MutationTestingConfig` in
 * `server/crates/yarvis-server/src/features/review_workspaces/mutation_config.rs`.
 * The budgets have no upper limit because nothing stops a pass that goes over
 * them.
 */
export const MUTATION_LIMITS: Record<
  "planningBudgetUsd" | "explanationBudgetUsd" | "maxMutants" | "testTimeoutCapSeconds",
  { min: number; max?: number }
> = {
  planningBudgetUsd: { min: 0.1 },
  explanationBudgetUsd: { min: 0.05 },
  maxMutants: { min: 1, max: 30 },
  testTimeoutCapSeconds: { min: 30, max: 3600 },
};

/** What the user budgeted for a pass, or null when they set no budget. */
export function mutationBudgetText(config: MutationTestingConfig): string | null {
  const { planningBudgetUsd: planning, explanationBudgetUsd: explaining } = config;
  const usd = (n: number) => `$${n.toFixed(2)}`;
  if (planning && explaining) {
    return `Planning and explaining what survives are budgeted at ${usd(planning + explaining)} and may cost more.`;
  }
  if (planning) return `Planning is budgeted at ${usd(planning)} and may cost more.`;
  if (explaining) {
    return `Explaining what survives is budgeted at ${usd(explaining)} and may cost more.`;
  }
  return null;
}

export async function getMutationTestingConfig(): Promise<MutationTestingConfig> {
  const res = await sidecarFetch("/api/mutation-testing-config");
  await ensureOk(res, "mutation testing settings");
  return res.json();
}

export async function saveMutationTestingConfig(
  patch: Partial<MutationTestingConfig>,
): Promise<MutationTestingConfig> {
  const res = await sidecarFetch("/api/mutation-testing-config", {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(patch),
  });
  await ensureOk(res, "save mutation testing settings");
  return res.json();
}
