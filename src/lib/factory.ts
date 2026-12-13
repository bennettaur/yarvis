import { ensureOk, sidecarFetch } from "./api";

/**
 * Client for the factory (`/api/factory`): a queue of tickets, each built in
 * a workspace of its own until it has a draft PR. Types mirror the server's
 * rows.
 */

export type FactoryRunStatus = "queued" | "building" | "pr_open" | "failed" | "cancelled";

export type FactoryStepStatus = "running" | "waiting" | "done" | "failed" | "cancelled";

/** What a step's session reported with `factory_complete_step`. */
export type FactoryStepOutcome = "done" | "waiting_for_human" | "blocked" | "failed";

/** One agent session doing one job for a run. Only `build` steps exist so far. */
export interface FactoryStep {
  id: string;
  runId: string;
  kind: string;
  status: FactoryStepStatus;
  /** Null until the session reports, and on a step the app settled. */
  outcome: FactoryStepOutcome | null;
  /** The builder's own words when `outcome` is set, else the app's. */
  summary: string | null;
  data: Record<string, unknown> | null;
  workspaceId: string | null;
  createdAt: string;
  finishedAt: string | null;
  updatedAt: string;
}

export interface FactoryRequestOption {
  label: string;
  recommended: boolean;
}

/** Something a run is waiting on the user for. */
export interface FactoryRequest {
  id: string;
  runId: string;
  stepId: string | null;
  kind: "question" | "escalation";
  status: "open" | "answered" | "cancelled";
  /** Written by the app. */
  title: string;
  /** Written by whoever `bodySource` names. */
  body: string | null;
  /** `builder` when the body is model-written, `app` when Yarvis wrote it. */
  bodySource: "builder" | "app";
  options: FactoryRequestOption[];
  answer: string | null;
  choice: string | null;
  createdAt: string;
  answeredAt: string | null;
  repoOwner: string;
  repoName: string;
  sourceNumber: number;
  sourceTitle: string;
}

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
  /** Oldest first. */
  steps: FactoryStep[];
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
  requests: "factory:requests",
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

export async function listFactoryRequests(): Promise<FactoryRequest[]> {
  const { requests } = await request<{ requests: FactoryRequest[] }>("/api/factory/requests");
  return requests;
}

/** Answers a request with one of its options, the user's own words, or both. */
export async function answerFactoryRequest(
  id: string,
  answer: { choice?: string; answer?: string },
): Promise<{ delivered?: boolean; failed?: boolean }> {
  return request(`/api/factory/requests/${encodeURIComponent(id)}/answer`, "POST", answer);
}
