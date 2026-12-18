import { listEvents } from "../events";
import { isPrSummary } from "./panelState";
import { refKey } from "./ref";
import type { PrSummary } from "./types";

export const RECENT_PRS_LIMIT = 10;

/** More events than PRs listed, since going back and forth logs the same PR repeatedly. */
const EVENTS_READ = 200;

/**
 * The distinct PRs in `pr.viewed` payloads, which arrive newest first. A summary
 * carries only ref, title and URL; the detail view loads the rest from the ref.
 */
export function recentPrsFrom(events: { payload: unknown }[]): PrSummary[] {
  const seen = new Map<string, PrSummary>();
  for (const { payload } of events) {
    if (seen.size === RECENT_PRS_LIMIT) break;
    if (!isPrSummary(payload)) continue;
    const key = refKey(payload.ref);
    if (seen.has(key)) continue;
    const { ref, title, url } = payload;
    seen.set(key, {
      ref,
      title,
      url,
      author: "",
      draft: false,
      state: "",
      createdAt: "",
      updatedAt: "",
    });
  }
  return [...seen.values()];
}

/** Read from the server's activity log, so views from every device show. */
export async function listRecentPrs(): Promise<PrSummary[]> {
  const page = await listEvents({ types: ["pr.viewed"], limit: EVENTS_READ });
  return recentPrsFrom(page.items);
}
