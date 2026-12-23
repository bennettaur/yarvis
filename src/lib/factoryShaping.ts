import { ensureOk, sidecarFetch } from "./api";

/** How a run opens: research on an idea first, or an interview first. */
export type ShapingKind = "pitch" | "feature";

/** A pitch or feature being turned into requirements, in a session the user
 *  talks to. It names no line and no repo. */
export interface ShapingRun {
  id: string;
  kind: ShapingKind;
  title: string;
  pitch: string;
  status: "active" | "done";
  workspaceId: string | null;
  workspaceStatus: "creating" | "active" | "archiving" | "archived" | "error" | null;
  /** Why the workspace couldn't be set up or removed. */
  workspaceError: string | null;
  createdAt: string;
  finishedAt: string | null;
}

export interface ShapingDoc {
  /** Null until the session writes the file, or when `problem` is set. */
  content: string | null;
  /** Names the version read, so a save can't overwrite a newer one. Null once
   *  the run is finished. */
  hash: string | null;
  /** Why a doc that is there can't be shown. */
  problem: string | null;
}

/** One repo's part of a plan. */
export interface RepoPlan {
  cloneUrl: string;
  criteria: string[];
  /** Playbook text for a repo that isn't registered yet. */
  buildAndTest: string;
  tooling: string;
}

/** Everything the user reviews before accepting a plan. */
export interface PlanReview {
  /** Names exactly this version. Null when there is no doc to build. */
  hash: string | null;
  doc: string | null;
  title: string;
  /** `registered` is the `owner/name` of a repo Yarvis already has. */
  repos: (RepoPlan & { registered: string | null })[];
  /** `repos` is null for the built-in line, which builds in any repo. */
  lines: { id: string; name: string; repos: string[] | null }[];
  problem: string | null;
}

/** One repo's build in a run started from a plan. */
export interface PlanBuild {
  /** The run's, so a plan's repos share it. */
  id: string;
  repo: string;
  status: string;
}

export const SHAPING_CACHE_KEYS = {
  runs: "factory:shaping",
  run: (id: string) => `factory:shaping:${id}`,
};

const BASE = "/api/factory/shaping";

async function request<T>(path: string, method = "GET", body?: unknown): Promise<T> {
  const res = await sidecarFetch(path, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  await ensureOk(res, `${method} ${path}`);
  return res.json() as Promise<T>;
}

const runPath = (id: string) => `${BASE}/${encodeURIComponent(id)}`;

export const listShapingRuns = async () => (await request<{ runs: ShapingRun[] }>(BASE)).runs;

export const startShapingRun = async (input: { kind: ShapingKind; title: string; pitch: string }) =>
  (await request<{ run: ShapingRun }>(BASE, "POST", input)).run;

export const getShapingRun = (id: string) =>
  request<{ run: ShapingRun; doc: ShapingDoc; builds: PlanBuild[] }>(runPath(id));

export const getShapingPlan = (id: string) => request<PlanReview>(`${runPath(id)}/plan`);

/** Starts one run with a ticket per repo. Refused when the plan is no longer version `hash`. */
export const acceptShapingPlan = (
  id: string,
  plan: { hash: string; title: string; lineId: string; repos: RepoPlan[] },
) => request<{ builds: PlanBuild[] }>(`${runPath(id)}/accept`, "POST", plan);

export const saveShapingDoc = (id: string, content: string, hash: string) =>
  request<{ hash: string }>(`${runPath(id)}/doc`, "PUT", { content, hash });

/** Ends the run and deletes its workspace. The server keeps the doc. */
export const finishShapingRun = (id: string) =>
  request<{ ok: true }>(`${runPath(id)}/finish`, "POST");
