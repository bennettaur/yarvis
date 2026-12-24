import { ensureOk, sidecarFetch } from "./api";

/**
 * Client for the pages the Chrome extension recorded (`/api/browser-history`).
 * Recording is turned on in the extension, so this only says how much is
 * stored, how long it is kept, and deletes it.
 */
export interface BrowserHistoryStatus {
  retentionDays: number;
  /** Page visits stored. */
  count: number;
  /** When the oldest of them started, or null with none stored. */
  oldestAt: string | null;
}

export const MAX_RETENTION_DAYS = 365;

async function request(method: string, body?: unknown): Promise<BrowserHistoryStatus> {
  const path = "/api/browser-history";
  const res = await sidecarFetch(path, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  await ensureOk(res, `${method} ${path}`);
  return res.json() as Promise<BrowserHistoryStatus>;
}

export const getBrowserHistory = () => request("GET");

export const saveBrowserHistoryRetention = (retentionDays: number) =>
  request("PUT", { retentionDays });

export const deleteBrowserHistory = () => request("DELETE");

export function describeStored({ count, oldestAt }: BrowserHistoryStatus): string {
  if (count === 0 || !oldestAt) return "No pages stored.";
  const since = new Date(oldestAt).toLocaleDateString();
  return `${count} page ${count === 1 ? "visit" : "visits"} stored, since ${since}.`;
}
