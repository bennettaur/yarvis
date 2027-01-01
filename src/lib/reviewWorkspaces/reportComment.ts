import { sidecarFetch } from "../api";
import { ensureDraftOk } from "./drafts";

/**
 * Client for posting parts of a verification report to its PR as one comment.
 * The server writes the text, so what is shown is exactly what posts.
 */

export type ReportCommentPart = "summary" | "runs" | "claims";

/** Mirrors the server's `ReportCommentPreview`. */
export interface ReportCommentPreview {
  /** The parts this report has. */
  available: { part: ReportCommentPart; label: string }[];
  /** The comment as it would post; empty until a part is picked. */
  body: string;
  /** What to know before posting: the PR's newer commits, and tickets the comment may quote. */
  notice?: string;
  /** Why it can't be posted as it is. */
  problem?: string;
}

const path = (workspaceId: string, prId: string) =>
  `/api/review-workspaces/${workspaceId}/prs/${prId}/report-comment`;

export async function previewReportComment(
  workspaceId: string,
  prId: string,
  parts: readonly ReportCommentPart[],
): Promise<ReportCommentPreview> {
  const res = await sidecarFetch(`${path(workspaceId, prId)}?parts=${parts.join(",")}`);
  await ensureDraftOk(res, "preview the comment");
  return (await res.json()) as ReportCommentPreview;
}

/** Refused with a 409 when the comment is no longer the one `shown`. */
export async function postReportComment(
  workspaceId: string,
  prId: string,
  parts: readonly ReportCommentPart[],
  shown: string,
): Promise<void> {
  const res = await sidecarFetch(path(workspaceId, prId), {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ parts, shown }),
  });
  await ensureDraftOk(res, "post the comment");
}
