/**
 * The activity log's date and time filter. Both ends are `datetime-local`
 * values (`YYYY-MM-DDTHH:mm`) in the user's own time zone, or "" for no bound,
 * and both include the whole of the minute they name.
 */
export interface EventRange {
  from: string;
  to: string;
}

export const ANY_TIME: EventRange = { from: "", to: "" };

export const RANGE_REVERSED = "The end of the range is before its start.";

export const QUICK_RANGES = [
  { id: "today", label: "Today" },
  { id: "yesterday", label: "Yesterday" },
  { id: "week", label: "Last 7 days" },
] as const;

export type QuickRange = (typeof QUICK_RANGES)[number]["id"];

function pad(n: number): string {
  return String(n).padStart(2, "0");
}

/** The calendar day `daysAgo` before `now`, as `YYYY-MM-DD` in local time. */
function localDay(now: Date, daysAgo: number): string {
  // The Date constructor rolls over months and years, and counts calendar days
  // where subtracting 24 hours would slip on a clock change.
  const day = new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysAgo);
  return `${day.getFullYear()}-${pad(day.getMonth() + 1)}-${pad(day.getDate())}`;
}

/** Whole days, ending today or yesterday. "Last 7 days" counts today as one. */
export function quickRange(id: QuickRange, now = new Date()): EventRange {
  const first = { today: 0, yesterday: 1, week: 6 }[id];
  const last = id === "yesterday" ? 1 : 0;
  return { from: `${localDay(now, first)}T00:00`, to: `${localDay(now, last)}T23:59` };
}

/** The bounds to ask the server for: `since` is inclusive, `before` is not. */
export function rangeBounds({ from, to }: EventRange): { since?: string; before?: string } {
  return {
    since: from ? new Date(from).toISOString() : undefined,
    before: to ? new Date(new Date(to).getTime() + 60_000).toISOString() : undefined,
  };
}

export function isReversed({ from, to }: EventRange): boolean {
  return from !== "" && to !== "" && new Date(to) < new Date(from);
}
