import { refDisplayRepo, refNumber } from "./ref";
import type { PrSummary } from "./types";

/** The PRs page's keyboard and filter rules, the same as the Mac app's `PrsLogic.swift`. */

/**
 * The PRs whose title, repo, author or number hold every word of `query`,
 * ignoring case. A blank query keeps them all.
 */
export function filterPrs(prs: PrSummary[], query: string): PrSummary[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return prs;
  return prs.filter((pr) => {
    const haystack =
      `${pr.title} ${refDisplayRepo(pr.ref)} ${pr.author} #${refNumber(pr.ref)}`.toLowerCase();
    return words.every((word) => haystack.includes(word));
  });
}

/**
 * The item `delta` places from `current`, held at either end. With nothing
 * picked, or a pick no longer listed, a step forward lands on the first item
 * and a step back on the last.
 */
export function stepSelection(
  items: string[],
  current: string | null,
  delta: number,
): string | null {
  if (items.length === 0) return null;
  const at = current === null ? -1 : items.indexOf(current);
  if (at === -1) return (delta < 0 ? items[items.length - 1] : items[0]) ?? null;
  return items[Math.min(Math.max(at + delta, 0), items.length - 1)] ?? null;
}

/**
 * The first file after `current` not yet viewed, wrapping round to the top;
 * null when every file is viewed. With no file picked the search starts at the
 * top.
 */
export function nextUnviewedFile(
  order: string[],
  viewed: Set<string>,
  current: string | null,
): string | null {
  const start = current === null ? 0 : order.indexOf(current) + 1;
  return [...order.slice(start), ...order.slice(0, start)].find((p) => !viewed.has(p)) ?? null;
}
