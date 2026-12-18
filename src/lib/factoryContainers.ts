import { ensureOk, sidecarFetch } from "./api";

/**
 * Client for the factory's container runtime (`/api/factory/containers`):
 * whether this Mac can run container builders, and the images they run from.
 * Types mirror the server's.
 */

export interface ContainerRuntime {
  architecture: string | null;
  macosVersion: string | null;
  containerVersion: string | null;
  systemRunning: boolean;
  /** The host's Claude Code version, which the base image pins. */
  claudeVersion: string | null;
  /** Empty when container builders can run here. */
  problems: string[];
}

export type ContainerImageStatus = "building" | "ready" | "failed";

export interface ContainerImage {
  /** `base`, or `repo:<repoId>`. */
  key: string;
  image: "base" | "repo";
  repoId: string | null;
  status: ContainerImageStatus;
  /** The last image that built, kept while a rebuild runs or after one fails. */
  tag: string | null;
  /** The default-branch commit a repo layer was built from. */
  baseCommit: string | null;
  startedAt: string | null;
  finishedAt: string | null;
}

/** The last build's output tail and error, both redacted. Needs the admin scope. */
export interface ContainerImageOutput {
  output: string;
  error: string | null;
}

export type ImageFreshnessState = "current" | "stale" | "missing" | "not_built";

export interface ImageFreshness {
  state: ImageFreshnessState;
  expectedTag: string;
  /** The default-branch commit a repo layer would build from now. */
  commit: string | null;
}

export interface ContainerStatus {
  runtime: ContainerRuntime;
  images: ContainerImage[];
}

async function request<T>(path: string, method = "GET"): Promise<T> {
  const res = await sidecarFetch(path, { method });
  await ensureOk(res, `${method} ${path}`);
  return res.json() as Promise<T>;
}

export function getContainerStatus(): Promise<ContainerStatus> {
  return request<ContainerStatus>("/api/factory/containers");
}

/** `null` rebuilds the base image; a repo id rebuilds that repo's layer. */
export async function rebuildContainerImage(repoId: string | null): Promise<void> {
  const path = repoId
    ? `/api/factory/containers/repos/${encodeURIComponent(repoId)}/rebuild`
    : "/api/factory/containers/base/rebuild";
  await request<{ started: boolean }>(path, "POST");
}

export function checkContainerImage(repoId: string | null): Promise<ImageFreshness> {
  const path = repoId
    ? `/api/factory/containers/repos/${encodeURIComponent(repoId)}/check`
    : "/api/factory/containers/base/check";
  return request<ImageFreshness>(path, "POST");
}

export function getContainerImageOutput(repoId: string | null): Promise<ContainerImageOutput> {
  const path = repoId
    ? `/api/factory/containers/repos/${encodeURIComponent(repoId)}/output`
    : "/api/factory/containers/base/output";
  return request<ContainerImageOutput>(path);
}

export const FRESHNESS_LABELS: Record<ImageFreshnessState, string> = {
  current: "Up to date",
  stale: "Out of date: its inputs changed since it was built",
  missing: "Built, but the container runtime no longer has it",
  not_built: "Not built yet",
};
