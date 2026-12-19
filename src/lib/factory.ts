import { ensureOk, sidecarFetch } from "./api";

/**
 * Client for the factory (`/api/factory`): a queue of tickets, each built in
 * a workspace of its own until it has a draft PR. Types mirror the server's
 * rows.
 */

export type FactoryRunStatus = "queued" | "building" | "pr_open" | "failed" | "cancelled";

export interface FactoryRun {
  id: string;
  repoId: string;
  repoOwner: string;
  repoName: string;
  sourceKind: string;
  sourceNumber: number;
  sourceTitle: string;
  sourceUrl: string;
  /** The line it was queued on; null only for runs queued before lines. */
  lineId: string | null;
  /** The line's name when the run was queued, kept after a rename or delete. */
  lineName: string | null;
  status: FactoryRunStatus;
  priority: number;
  position: number;
  workspaceId: string | null;
  prNumber: number | null;
  prUrl: string | null;
  error: string | null;
  createdAt: string;
  startedAt: string | null;
  finishedAt: string | null;
  updatedAt: string;
}

export interface FactoryEvent {
  id: string;
  runId: string;
  kind: string;
  detail: string | null;
  createdAt: string;
}

/** How many build at once is each line's own rule, in Settings. */
export interface FactoryConfig {
  paused: boolean;
  /** A build with no linked PR after this long fails. */
  buildTimeoutMinutes: number;
}

export const FACTORY_CACHE_KEYS = {
  runs: "factory:runs",
  config: "factory:config",
  repos: "factory:repos",
  /** The core settings, for the lines and the warning threshold. Settings'
   *  Factory lines section invalidates it on save. */
  settings: "factory:settings",
};

async function request<T>(path: string, method = "GET", body?: unknown): Promise<T> {
  const res = await sidecarFetch(path, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  await ensureOk(res, `${method} ${path}`);
  return res.json() as Promise<T>;
}

export async function listFactoryRuns(): Promise<FactoryRun[]> {
  const { runs } = await request<{ runs: FactoryRun[] }>("/api/factory/runs");
  return runs;
}

export async function enqueueFactoryRun(input: {
  lineId: string;
  repoId: string;
  number: number;
  priority?: number;
}): Promise<FactoryRun> {
  const { run } = await request<{ run: FactoryRun }>("/api/factory/runs", "POST", input);
  return run;
}

export async function cancelFactoryRun(id: string): Promise<void> {
  await request(`/api/factory/runs/${encodeURIComponent(id)}/cancel`, "POST");
}

export async function moveFactoryRun(id: string, direction: "up" | "down"): Promise<boolean> {
  const { moved } = await request<{ moved: boolean }>(
    `/api/factory/runs/${encodeURIComponent(id)}/move`,
    "POST",
    { direction },
  );
  return moved;
}

export async function listFactoryEvents(id: string): Promise<FactoryEvent[]> {
  const { events } = await request<{ events: FactoryEvent[] }>(
    `/api/factory/runs/${encodeURIComponent(id)}/events`,
  );
  return events;
}

export async function getFactoryConfig(): Promise<FactoryConfig> {
  return request<FactoryConfig>("/api/factory/config");
}

export async function saveFactoryConfig(config: FactoryConfig): Promise<FactoryConfig> {
  return request<FactoryConfig>("/api/factory/config", "PUT", config);
}
