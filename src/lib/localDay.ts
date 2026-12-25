function pad(n: number): string {
  return String(n).padStart(2, "0");
}

/** The calendar day `daysAgo` before `now`, as `YYYY-MM-DD` in local time. */
export function localDay(now = new Date(), daysAgo = 0): string {
  // The Date constructor rolls over months and years, and counts calendar days
  // where subtracting 24 hours would slip on a clock change.
  const day = new Date(now.getFullYear(), now.getMonth(), now.getDate() - daysAgo);
  return `${day.getFullYear()}-${pad(day.getMonth() + 1)}-${pad(day.getDate())}`;
}
