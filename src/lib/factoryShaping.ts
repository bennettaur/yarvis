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
  request<{ run: ShapingRun; doc: ShapingDoc }>(runPath(id));

export const saveShapingDoc = (id: string, content: string, hash: string) =>
  request<{ hash: string }>(`${runPath(id)}/doc`, "PUT", { content, hash });

/** Ends the run and deletes its workspace. The server keeps the doc. */
export const finishShapingRun = (id: string) =>
  request<{ ok: true }>(`${runPath(id)}/finish`, "POST");
