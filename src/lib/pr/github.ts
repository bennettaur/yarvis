import { ensureOk, sidecarFetch } from "../api";
import { refApiPath } from "./ref";
import type {
  GhFilter,
  GhPrConfig,
  MergeBypassOffer,
  MergeMethod,
  MergeQueue,
  MergeQueueEntry,
  NewComment,
  PostedCommentResult,
  PrDetail,
  PrFileSet,
  PrInvolvement,
  PrRef,
  PrStatus,
  PrSummary,
  QueueMergeResult,
  ReviewingList,
  StarredPr,
} from "./types";

/** Flat PR summary as the server's GitHub routes return it (identity inline). */
interface GhRawSummary {
  number: number;
  title: string;
  url: string;
  owner: string;
  repo: string;
  author: string;
  draft: boolean;
  state: string;
  createdAt: string;
  updatedAt: string;
  baseRef?: string;
  headRef?: string;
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

function toSummary(raw: GhRawSummary): PrSummary {
  return {
    ref: { provider: "github", owner: raw.owner, repo: raw.repo, number: raw.number },
    title: raw.title,
    url: raw.url,
    author: raw.author,
    draft: raw.draft,
    state: raw.state,
    createdAt: raw.createdAt,
    updatedAt: raw.updatedAt,
    baseRef: raw.baseRef,
    headRef: raw.headRef,
  };
}

interface GhRawInvolvement extends Omit<PrInvolvement, "summary"> {
  summary: GhRawSummary;
}

interface GhRawReviewingList {
  inProgress: GhRawInvolvement[];
  complete: GhRawInvolvement[];
}

function toInvolvement(raw: GhRawInvolvement): PrInvolvement {
  return { ...raw, summary: toSummary(raw.summary) };
}

/** Narrows a ref to its GitHub variant (callers only pass GitHub refs here). */
function gh(ref: PrRef): Extract<PrRef, { provider: "github" }> {
  if (ref.provider !== "github") throw new Error("expected a github ref");
  return ref;
}

export const ghViewer = () => get<{ login: string }>("/api/github/viewer");

export async function ghSearch(query: string): Promise<PrSummary[]> {
  const raw = await get<GhRawSummary[]>(`/api/github/search?q=${encodeURIComponent(query)}`);
  return raw.map(toSummary);
}

/**
 * The list-row summary for one PR, used to open a PR the user named by link or
 * by repo + number instead of picking it out of a list.
 */
export async function ghPrSummary(ref: PrRef): Promise<PrSummary> {
  return toSummary(await get<GhRawSummary>(`${refApiPath(ref)}/summary`));
}

/** PRs the user is part-way through reviewing, split into outstanding and done. */
export async function ghReviewing(): Promise<ReviewingList> {
  const raw = await get<GhRawReviewingList>("/api/github/reviewing");
  return {
    inProgress: raw.inProgress.map(toInvolvement),
    complete: raw.complete.map(toInvolvement),
  };
}

interface GhRawQueueEntry extends GhRawSummary, Omit<MergeQueueEntry, "summary"> {}

interface GhRawKey {
  owner: string;
  repo: string;
  number: number;
}

const toRef = (k: GhRawKey): PrRef => ({
  provider: "github",
  owner: k.owner,
  repo: k.repo,
  number: k.number,
});

/** The user's open PRs, ready ones first, with what holds up each of the rest. */
export async function ghMergeQueue(): Promise<MergeQueue> {
  const raw = await get<{ entries: GhRawQueueEntry[]; truncated: boolean }>(
    "/api/github/merge-queue",
  );
  return {
    truncated: raw.truncated,
    entries: raw.entries.map((e) => ({
      summary: toSummary(e),
      headSha: e.headSha,
      mergeMethod: e.mergeMethod,
      ready: e.ready,
      blockers: e.blockers,
      stackedOn: e.stackedOn,
    })),
  };
}

/**
 * Merges the given queue entries one at a time, in order, each pinned to the
 * head the page showed. The server judges each afresh and stops at the first
 * that can't merge.
 */
export async function ghMergeQueued(entries: MergeQueueEntry[]): Promise<QueueMergeResult> {
  const prs = entries.map((e) => ({ ...gh(e.summary.ref), headSha: e.headSha }));
  const raw = await send<{ merged: GhRawKey[]; stopped: (GhRawKey & { reason: string }) | null }>(
    "/api/github/merge-queue/merge",
    "POST",
    { prs: prs.map(({ owner, repo, number, headSha }) => ({ owner, repo, number, headSha })) },
  );
  return {
    merged: raw.merged.map(toRef),
    stopped: raw.stopped ? { ref: toRef(raw.stopped), reason: raw.stopped.reason } : null,
  };
}

export const ghPrConfig = () => get<GhPrConfig>("/api/github/config");
export const ghSavePrConfig = (config: GhPrConfig) =>
  send<GhPrConfig>("/api/github/config", "PUT", config);

export const ghPrStatus = (ref: PrRef) => get<PrStatus>(refApiPath(ref));
export const ghPrDetail = (ref: PrRef) => get<PrDetail>(`${refApiPath(ref)}/detail`);
export const ghPrFiles = (ref: PrRef) => get<PrFileSet>(`${refApiPath(ref)}/files`);
export const ghFileContent = (ref: PrRef, path: string, sha: string) =>
  get<{ content: string }>(
    `${refApiPath(ref)}/content?path=${encodeURIComponent(path)}&ref=${encodeURIComponent(sha)}`,
  );
export const ghPostComment = (ref: PrRef, comment: NewComment & Record<string, unknown>) =>
  send<PostedCommentResult>(`${refApiPath(ref)}/comments`, "POST", comment);
export const ghReplyToThread = (ref: PrRef, threadId: string, body: string) =>
  send<{ ok: boolean }>(
    `${refApiPath(ref)}/threads/${encodeURIComponent(threadId)}/replies`,
    "POST",
    { body },
  );
export const ghSetThreadResolved = (ref: PrRef, threadId: string, resolved: boolean) =>
  send<{ ok: boolean }>(
    `${refApiPath(ref)}/threads/${encodeURIComponent(threadId)}/${resolved ? "resolve" : "unresolve"}`,
    "POST",
  );

export const ghMarkReady = (ref: PrRef) =>
  send<{ ok: boolean }>(`${refApiPath(ref)}/ready`, "POST");

export const ghSubmitReview = (
  ref: PrRef,
  event: "APPROVE" | "REQUEST_CHANGES" | "COMMENT",
  body?: string,
  seen: Record<string, string> = {},
) => send<{ ok: boolean }>(`${refApiPath(ref)}/reviews`, "POST", { event, body, ...seen });

// `headSha` is the commit the user reviewed; GitHub refuses the merge once the
// branch has moved past it.
export const ghMergePr = (ref: PrRef, method: MergeMethod, headSha: string) =>
  send<{ ok: boolean }>(`${refApiPath(ref)}/merge`, "POST", { method, headSha });

export const ghMergeBypass = (ref: PrRef) =>
  get<MergeBypassOffer>(`${refApiPath(ref)}/merge-bypass`);

// The server refuses a merge that differs from the offer the user confirmed.
export const ghMergePastRules = (
  ref: PrRef,
  method: MergeMethod,
  { headSha, baseRef, rules }: MergeBypassOffer,
) =>
  send<{ ok: boolean }>(`${refApiPath(ref)}/merge-bypass`, "POST", {
    method,
    headSha,
    baseRef,
    rules,
  });

export const ghEnableAutoMerge = (ref: PrRef, method: MergeMethod, headSha: string) =>
  send<{ ok: boolean }>(`${refApiPath(ref)}/auto-merge`, "POST", { method, headSha });

export const ghDisableAutoMerge = (ref: PrRef) =>
  send<{ ok: boolean }>(`${refApiPath(ref)}/auto-merge`, "DELETE");

export const ghClosePr = (ref: PrRef, comment?: string) =>
  send<{ ok: boolean }>(`${refApiPath(ref)}/close`, "POST", { comment });

export const ghFilters = () => get<GhFilter[]>("/api/github/filters");
export const ghCreateFilter = (name: string, query: string) =>
  send<GhFilter>("/api/github/filters", "POST", { name, query });
export const ghDeleteFilter = (id: string) =>
  send<{ deleted: boolean }>(`/api/github/filters/${id}`, "DELETE");

interface GhRawStar {
  owner: string;
  repo: string;
  number: number;
  title: string | null;
  url: string | null;
}

export async function ghStars(): Promise<StarredPr[]> {
  const raw = await get<GhRawStar[]>("/api/github/stars");
  return raw.map((s) => ({
    ref: { provider: "github", owner: s.owner, repo: s.repo, number: s.number },
    title: s.title,
    url: s.url,
  }));
}

export function ghAddStar(ref: PrRef, title?: string | null, url?: string | null) {
  const r = gh(ref);
  return send<{ ok: boolean }>("/api/github/stars", "POST", {
    owner: r.owner,
    repo: r.repo,
    number: r.number,
    title,
    url,
  });
}

export function ghRemoveStar(ref: PrRef) {
  const r = gh(ref);
  return send<{ deleted: boolean }>(`/api/github/stars/${r.owner}/${r.repo}/${r.number}`, "DELETE");
}
