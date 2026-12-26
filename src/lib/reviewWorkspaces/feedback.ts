import { ensureOk, sidecarFetch } from "../api";
import type { ReportSection } from "./verification";

/**
 * Client for the reviewer's feedback on a verification report's items:
 * whether each was right, why not, and what they did with it. The weekly
 * review reflection reads what is saved here to tune the checks.
 */

/** Mirrors the server's `FEEDBACK_KINDS` (`review_workspaces/feedback.rs`). */
export type FeedbackKind =
  | "summary"
  | "mustRead"
  | "mustReadFlag"
  | "theme"
  | "claim"
  | "gap"
  | "unclaimed"
  | "change"
  | "concern"
  | "finding"
  | "approach"
  | "verdict"
  | "riskLevel"
  | "impact"
  | "mutation";

export type FeedbackVerdict = "accepted" | "rejected" | "rerated";
export type FeedbackAction = "posted-pr" | "added-workspace" | "asked";
export type FeedbackRating = "none" | "low" | "medium" | "high";

/** An item as the report showed it, stored with the feedback. */
export interface FeedbackItem {
  title: string;
  detail: string;
  rating?: string;
  path?: string;
  line?: number;
}

/** Mirrors the server's `ReportFeedback` (`review_workspaces/feedback.rs`), less what the tab doesn't read. */
export interface ReportFeedback {
  id: string;
  runId: string;
  section: string;
  kind: string;
  itemKey: string;
  verdict: FeedbackVerdict | null;
  rating: FeedbackRating | null;
  reason: string | null;
  actions: FeedbackAction[];
  updatedAt: string;
}

export interface FeedbackInput {
  /** The verification run that wrote `section`, or the mutation run for a `mutation` item. */
  runId: string;
  section: ReportSection;
  kind: FeedbackKind;
  itemKey: string;
  item: FeedbackItem;
  /** Null clears the verdict. */
  verdict?: FeedbackVerdict | null;
  rating?: FeedbackRating;
  reason?: string;
  action?: FeedbackAction;
}

/** The reviewer's rejections that match a finding, on this run or an earlier one. */
export interface RejectedBefore {
  /** The closest one's, then the newest's. */
  reason: string | null;
  /** What to clear to take them all back. Empty when they were only of findings like it. */
  answers: Pick<FeedbackInput, "runId" | "section" | "kind" | "itemKey" | "item">[];
  /** Set when they are why the finding is out of view. Without it they are only noted on it. */
  folds?: true;
}

export const rejectionNote = ({ answers }: RejectedBefore) =>
  answers.length > 0 ? "You rejected this before" : "You rejected one like this before";

/** Leaves room for the path under the server's 1000-character cap on an item key. */
const MAX_KEY_TITLE_CHARS = 600;

/**
 * Which item feedback is about, within one run's section: its kind, text and
 * place. JSON so a title holding `:` can't read as another item's key, and
 * the title cut so a long model-written one still fits the server's cap.
 */
export const feedbackItemKey = (kind: FeedbackKind, item: FeedbackItem) =>
  JSON.stringify([
    kind,
    item.title.slice(0, MAX_KEY_TITLE_CHARS),
    item.path ?? "",
    item.line ?? "",
  ]);

const path = (workspaceId: string, prId: string) =>
  `/api/review-workspaces/${workspaceId}/prs/${prId}/verification/feedback`;

export async function verificationFeedback(
  workspaceId: string,
  prId: string,
): Promise<ReportFeedback[]> {
  const res = await sidecarFetch(path(workspaceId, prId));
  await ensureOk(res, "read report feedback");
  return ((await res.json()) as { feedback: ReportFeedback[] }).feedback;
}

/** Records that the reviewer had these runs' results on screen, so an item left alone was passed over. */
export async function markResultsViewed(
  workspaceId: string,
  prId: string,
  runIds: string[],
): Promise<void> {
  const res = await sidecarFetch(
    `/api/review-workspaces/${workspaceId}/prs/${prId}/verification/viewed`,
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ runIds }),
    },
  );
  await ensureOk(res, "record the report as viewed");
}

export async function saveVerificationFeedback(
  workspaceId: string,
  prId: string,
  input: FeedbackInput,
): Promise<ReportFeedback> {
  const res = await sidecarFetch(path(workspaceId, prId), {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(input),
  });
  await ensureOk(res, "save report feedback");
  return res.json();
}
