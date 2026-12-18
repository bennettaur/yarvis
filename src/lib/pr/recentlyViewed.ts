import { listEvents } from "../events";
import { isPrRef } from "./panelState";
import { refKey, refNumber } from "./ref";
import type { PrRef } from "./types";

export const RECENT_PRS_LIMIT = 10;

/** More events than PRs listed, since going back and forth logs the same PR repeatedly. */
const EVENTS_READ = 200;

export interface RecentPr {
  ref: PrRef;
  title: string;
}

/** The distinct PRs in `pr.viewed` payloads, which arrive newest first. */
export function recentPrsFrom(events: { payload: Record<string, unknown> | null }[]): RecentPr[] {
  const prsByKey = new Map<string, RecentPr>();
  for (const { payload } of events) {
    const { ref, title } = payload ?? {};
    if (!isPrRef(ref)) continue;
    const key = refKey(ref);
    // A view logged before the PR had loaded has an empty title, so an older one may fill it.
    const known = prsByKey.get(key);
    if (known?.title) continue;
    prsByKey.set(key, { ref, title: typeof title === "string" ? title : "" });
  }
  return [...prsByKey.values()]
    .slice(0, RECENT_PRS_LIMIT)
    .map((pr) => ({ ...pr, title: pr.title || `PR #${refNumber(pr.ref)}` }));
}

/** Read from the server's activity log, so views from every device show. */
export async function listRecentPrs(): Promise<RecentPr[]> {
  const page = await listEvents({ types: ["pr.viewed"], limit: EVENTS_READ });
  return recentPrsFrom(page.items);
}
