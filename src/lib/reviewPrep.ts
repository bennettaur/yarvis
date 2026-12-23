import { ensureOk, sidecarFetch } from "./api";
import type { RiskLevel } from "./attention";

/** The review-prep states that hold a slot, mirroring the server's `SLOT_STATES`. */
export type SlotState = "queued" | "verifying" | "ready" | "needs-go-ahead";

/** Review prep's stream of PRs for the user to review (`/api/review-prep/stream`), mirroring the server. */
export interface ReviewStream {
  /** How many PRs may be prepared or being prepared at once. */
  maxReady: number;
  /** The PRs holding a slot. A stack can take more than `maxReady`. */
  slots: { pr: string; state: SlotState; risk: RiskLevel | null }[];
  /** Oldest first, which is the order they start in. */
  backlog: { pr: string; backloggedAt: string | null }[];
}

export const REVIEW_STREAM_CACHE_KEY = "review-prep:stream";

export async function getReviewStream(): Promise<ReviewStream> {
  const res = await sidecarFetch("/api/review-prep/stream");
  await ensureOk(res, "load the review stream");
  return res.json();
}

/** The part of review prep's settings the page can change. */
export interface ReviewPrepConfig {
  maxReady: number;
}

/** The server's limit on `maxReady`, `MAX_READY` in `review_prep/config.rs`. */
export const MAX_READY_LIMIT = 50;

export async function getReviewPrepConfig(): Promise<ReviewPrepConfig> {
  const res = await sidecarFetch("/api/review-prep/config");
  await ensureOk(res, "review prep settings");
  return res.json();
}

export async function saveReviewPrepConfig(config: ReviewPrepConfig): Promise<ReviewPrepConfig> {
  const res = await sidecarFetch("/api/review-prep/config", {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ maxReady: config.maxReady }),
  });
  await ensureOk(res, "save review prep settings");
  return res.json();
}
