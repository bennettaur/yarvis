import { ensureOk, sidecarFetch } from "../api";
import { refApiPath } from "./ref";
import type {
  AzFilter,
  NewComment,
  PostedCommentResult,
  PrDetail,
  PrFile,
  PrFileSet,
  PrRef,
  PrStatus,
  PrSummary,
  StarredPr,
} from "./types";

/** Azure-native PR summary as the server routes return it. */
interface AzRawSummary {
  prId: number;
  title: string;
  url: string;
  org: string;
  project: string;
  repo: string;
  author: string;
  draft: boolean;
  status: string;
  createdAt: string;
}

async function get<T>(path: string): Promise<T> {
  const res = await sidecarFetch(path);
  await ensureOk(res, path);
  return res.json();
}

async function send<T>(path: string, method: string, body?: unknown): Promise<T> {
  const res = await sidecarFetch(path, {
    method,
    headers: body ? { "Content-Type": "application/json" } : undefined,
    body: body ? JSON.stringify(body) : undefined,
  });
  await ensureOk(res, path);
  return res.json();
}

function toSummary(raw: AzRawSummary): PrSummary {
  return {
    ref: { provider: "azure", org: raw.org, project: raw.project, repo: raw.repo, prId: raw.prId },
    title: raw.title,
    url: raw.url,
    author: raw.author,
    draft: raw.draft,
    state: raw.status,
    createdAt: raw.createdAt,
    updatedAt: raw.createdAt,
  };
}

/** Narrows a ref to its Azure variant (callers only pass Azure refs here). */
function az(ref: PrRef): Extract<PrRef, { provider: "azure" }> {
  if (ref.provider !== "azure") throw new Error("expected an azure ref");
  return ref;
}

/**
 * Why the Azure viewer call failed, as classified by the server. Lets the PRs
 * page tell the user which secret to fix instead of a single generic hint.
 */
export type AzureViewerReason =
  | "missing_token"
  | "missing_org_url"
  | "invalid_org_url"
  | "unauthorized"
  | "upstream_error"
  | "unknown";

export class AzureViewerError extends Error {
  constructor(
    readonly reason: AzureViewerReason,
    readonly status: number,
  ) {
    super(`azure viewer error: ${reason} (status ${status})`);
    this.name = "AzureViewerError";
  }
}

export async function azViewer(): Promise<{ login: string; id?: string }> {
  const res = await sidecarFetch("/api/azure/viewer");
  if (!res.ok) {
    const reason = await res
      .json()
      .then((b: { reason?: AzureViewerReason }) => b?.reason)
      .catch(() => undefined);
    throw new AzureViewerError(reason ?? "unknown", res.status);
  }
  return res.json();
}

export async function azSearch(scope: "mine" | "review", project?: string): Promise<PrSummary[]> {
  const query = new URLSearchParams({ scope });
  if (project) query.set("project", project);
  const raw = await get<AzRawSummary[]>(`/api/azure/search?${query.toString()}`);
  return raw.map(toSummary);
}

/**
 * The list-row summary for one PR, used to open a PR the user named by link.
 * The org goes along so the server can refuse a link into an org other than
 * the configured one.
 */
export async function azPrSummary(ref: PrRef): Promise<PrSummary> {
  const query = new URLSearchParams({ org: az(ref).org });
  return toSummary(await get<AzRawSummary>(`${refApiPath(ref)}/summary?${query.toString()}`));
}

export const azPrStatus = (ref: PrRef) => get<PrStatus>(refApiPath(ref));
export const azPrDetail = (ref: PrRef) => get<PrDetail>(`${refApiPath(ref)}/detail`);
export const OUTDATED_SERVER =
  "This Yarvis server is too old to say which commit an Azure DevOps diff is of. Update the server to approve or comment.";

/** A server older than `withHead` answers with the bare list, which names no commit. */
export const azPrFiles = async (ref: PrRef): Promise<PrFileSet> => {
  const answer = await get<PrFileSet | PrFile[]>(`${refApiPath(ref)}/files?withHead=true`);
  return Array.isArray(answer)
    ? { headSha: null, files: answer, incomplete: false, outdatedServer: true }
    : answer;
};
export const azPrFileDiff = (ref: PrRef, path: string, sha: string | null) =>
  get<PrFile>(
    `${refApiPath(ref)}/file?path=${encodeURIComponent(path)}${
      sha ? `&ref=${encodeURIComponent(sha)}` : ""
    }`,
  );
export const azFileContent = (ref: PrRef, path: string, sha: string) =>
  get<{ content: string }>(
    `${refApiPath(ref)}/content?path=${encodeURIComponent(path)}&ref=${encodeURIComponent(sha)}`,
  );
export const azPostComment = (ref: PrRef, comment: NewComment & Record<string, unknown>) =>
  send<PostedCommentResult>(`${refApiPath(ref)}/comments`, "POST", comment);
export const azReplyToThread = (
  ref: PrRef,
  threadId: string,
  body: string,
  parentCommentId?: number,
) =>
  send<{ ok: boolean }>(
    `${refApiPath(ref)}/threads/${encodeURIComponent(threadId)}/replies`,
    "POST",
    { body, parentCommentId },
  );
export const azSetThreadResolved = (ref: PrRef, threadId: string, resolved: boolean) =>
  send<{ ok: boolean }>(
    `${refApiPath(ref)}/threads/${encodeURIComponent(threadId)}/${resolved ? "resolve" : "unresolve"}`,
    "POST",
  );

export const azMarkReady = (ref: PrRef) =>
  send<{ ok: boolean }>(`${refApiPath(ref)}/ready`, "POST");

export const azSubmitVote = (
  ref: PrRef,
  vote: number,
  body?: string,
  seen: Record<string, string> = {},
) => send<{ ok: boolean }>(`${refApiPath(ref)}/vote`, "POST", { vote, body, ...seen });

export const azFilters = () => get<AzFilter[]>("/api/azure/filters");
export const azCreateFilter = (name: string, scope: "mine" | "review", project: string | null) =>
  send<AzFilter>("/api/azure/filters", "POST", { name, scope, project });
export const azDeleteFilter = (id: string) =>
  send<{ deleted: boolean }>(`/api/azure/filters/${id}`, "DELETE");

interface AzRawStar {
  org: string;
  project: string;
  repo: string;
  prId: number;
  title: string | null;
  url: string | null;
}

export async function azStars(): Promise<StarredPr[]> {
  const raw = await get<AzRawStar[]>("/api/azure/stars");
  return raw.map((s) => ({
    ref: { provider: "azure", org: s.org, project: s.project, repo: s.repo, prId: s.prId },
    title: s.title,
    url: s.url,
  }));
}

export function azAddStar(ref: PrRef, title?: string | null, url?: string | null) {
  const r = az(ref);
  return send<{ ok: boolean }>("/api/azure/stars", "POST", {
    org: r.org,
    project: r.project,
    repo: r.repo,
    prId: r.prId,
    title,
    url,
  });
}

export function azRemoveStar(ref: PrRef) {
  const r = az(ref);
  // Project/repo names can contain spaces and dots, so encode each segment.
  const seg = encodeURIComponent;
  return send<{ deleted: boolean }>(
    `/api/azure/stars/${seg(r.org)}/${seg(r.project)}/${seg(r.repo)}/${r.prId}`,
    "DELETE",
  );
}
