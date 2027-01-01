import { ensureOk, SidecarError, sidecarFetch } from "../api";
import type { SeenCommits } from "../pr/types";

/**
 * Client for a review PR's draft comments: comments Yarvis proposes on lines
 * of the diff, from the verification report or another reviewer, that the
 * user accepts, edits or drops. Nothing posts until the user posts them.
 */

export type ReviewDraftStatus = "open" | "accepted" | "dropped" | "posted";
export type ReviewDraftOutcome = "accepted" | "edited" | "dropped";

/** Mirrors the server's `review_drafts` row. */
export interface ReviewDraft {
  id: string;
  /** What wrote it: `verification`, or another reviewer. */
  source: string;
  /** The problem's key within the source, the same on every run. */
  sourceKey: string;
  /** Where in the source it came from: a check's name, "Risk", "Looks off". */
  label: string;
  path: string;
  line: number;
  /** The commit `line` refers to. */
  headSha: string;
  title: string;
  /** The proposed text, model-written from the PR's code. */
  body: string;
  /** The user's text, when they changed the proposal. */
  editedBody: string | null;
  status: ReviewDraftStatus;
  outcome: ReviewDraftOutcome | null;
  /** The source no longer reports it at the PR's head. */
  stale: boolean;
}

export interface ReviewDrafts {
  headSha: string | null;
  drafts: ReviewDraft[];
}

const base = (workspaceId: string, prId: string) =>
  `/api/review-workspaces/${workspaceId}/prs/${prId}/drafts`;

export async function listReviewDrafts(workspaceId: string, prId: string): Promise<ReviewDrafts> {
  const res = await sidecarFetch(base(workspaceId, prId));
  await ensureOk(res, "read draft comments");
  return (await res.json()) as ReviewDrafts;
}

export type DraftAnswer = { action: "accept"; body?: string } | { action: "drop" | "reopen" };

/**
 * What the server compares with the draft it has. A push or a verification that
 * finished meanwhile can move a draft or reword it, and its id stays the same.
 */
const asShown = (d: ReviewDraft) => ({
  id: d.id,
  path: d.path,
  line: d.line,
  headSha: d.headSha,
  text: draftText(d),
});

/** Whether a draft still has the commit, place and text it had when it was `shown`. */
export const sameAsShown = (shown: ReviewDraft, current: ReviewDraft): boolean =>
  JSON.stringify(asShown(shown)) === JSON.stringify(asShown(current));

/** `ensureOk`, but a 409's reason is already a sentence for the user. */
export async function ensureDraftOk(res: Response, context: string): Promise<void> {
  if (res.status === 409) {
    const body = (await res
      .clone()
      .json()
      .catch(() => null)) as { error?: unknown } | null;
    if (typeof body?.error === "string") throw new SidecarError(body.error, res.status);
  }
  await ensureOk(res, context);
}

/** `draft` is the one the user saw: an accept is refused if it has changed since. */
export async function answerReviewDraft(
  workspaceId: string,
  prId: string,
  draft: ReviewDraft,
  answer: DraftAnswer,
): Promise<ReviewDraft> {
  const res = await sidecarFetch(`${base(workspaceId, prId)}/${draft.id}`, {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(
      answer.action === "accept" ? { ...answer, shown: asShown(draft) } : answer,
    ),
  });
  await ensureDraftOk(res, "update the draft");
  return (await res.json()) as ReviewDraft;
}

/**
 * Posts every accepted draft as one review, if they are still the ones
 * `shown`. Resolves with how many went up and, when some didn't, why: Azure
 * posts one thread at a time, so it can stop part way.
 */
export async function postReviewDrafts(
  workspaceId: string,
  prId: string,
  shown: readonly ReviewDraft[],
  summary: string,
  seen: SeenCommits,
): Promise<{ posted: number; error?: string }> {
  const commits = Object.fromEntries(Object.entries(seen).filter(([, v]) => typeof v === "string"));
  const res = await sidecarFetch(`${base(workspaceId, prId)}/post`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({
      ...(summary.trim() && { summary }),
      ...commits,
      shown: shown.map(asShown),
    }),
  });
  if (res.status === 502) return (await res.json()) as { posted: number; error?: string };
  await ensureDraftOk(res, "post the review");
  return (await res.json()) as { posted: number };
}

/** The text a draft posts with. */
export const draftText = (d: Pick<ReviewDraft, "body" | "editedBody">) => d.editedBody ?? d.body;

/**
 * The first accepted draft open in an editor. Posting would send its old text
 * and lose the edit.
 */
export const acceptedDraftBeingEdited = (
  accepted: readonly ReviewDraft[],
  edits: ReadonlyMap<string, unknown>,
): ReviewDraft | undefined => accepted.find((d) => edits.has(d.id));

/** Drafts grouped by the line they hang under, in line order, each group in the order given. */
export function draftsByLine(drafts: readonly ReviewDraft[]): [number, ReviewDraft[]][] {
  const groups = new Map<number, ReviewDraft[]>();
  for (const d of drafts) {
    const group = groups.get(d.line);
    if (group) group.push(d);
    else groups.set(d.line, [d]);
  }
  return [...groups].sort(([a], [b]) => a - b);
}

/**
 * Drafts shown on their line in a file's diff: still undecided or accepted,
 * and made at the head on screen, since a line from another commit may point
 * at different code.
 */
export function inlineDrafts(
  drafts: readonly ReviewDraft[],
  path: string,
  headSha: string | null,
): ReviewDraft[] {
  return drafts.filter(
    (d) =>
      d.path === path &&
      !d.stale &&
      d.headSha === headSha &&
      (d.status === "open" || d.status === "accepted"),
  );
}
