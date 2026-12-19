/**
 * What the quick switcher (Cmd+K) can jump to, and how a typed query ranks it.
 * Pure, so the matching and ordering are testable without rendering.
 */

import { NAV_ITEMS, type Tab } from "../components/shell/nav";
import { refDisplayRepo, refNumber } from "./pr/ref";
import type { RecentPlace } from "./recentPlaces";
import type { ReviewWorkspaceSummary } from "./reviewWorkspaces/api";
import type { WorkspaceSummary } from "./workspaces";

export type SwitchTarget =
  | { kind: "workspace"; id: string }
  | { kind: "review"; id: string; prId?: string }
  | { kind: "tab"; tab: Tab };

export interface SwitchItem {
  key: string;
  /** What the row is, shown as a small label: "Workspace", "Review", "PR", "View". */
  label: string;
  title: string;
  subtitle: string;
  /** Matched after the title, so a repo name or PR number finds the row too. */
  keywords: string[];
  target: SwitchTarget;
}

/** Past this many rows the list stops being scannable; a few more letters narrow it. */
export const MAX_SWITCH_ROWS = 50;

export function workspaceItems(workspaces: WorkspaceSummary[]): SwitchItem[] {
  return workspaces
    .filter((ws) => ws.status !== "archived" && ws.status !== "archiving")
    .map((ws) => {
      const prs = ws.prs.map((pr) => `${pr.repoName}#${pr.prNumber}`);
      return {
        key: `workspace:${ws.id}`,
        label: "Workspace",
        title: ws.name,
        subtitle: [...ws.repoNames, ...prs.map((pr) => `PR ${pr}`)].join(" · "),
        keywords: [ws.slug, ...ws.repoNames, ...prs],
        target: { kind: "workspace", id: ws.id },
      };
    });
}

/**
 * A review workspace, and each PR in it on a row of its own, so typing a PR's
 * title lands on that PR rather than only on the workspace holding it.
 */
export function reviewItems(workspaces: ReviewWorkspaceSummary[]): SwitchItem[] {
  return workspaces
    .filter((ws) => ws.status === "active")
    .flatMap((ws) => {
      const prs = ws.prs.map((pr) => ({
        pr,
        ref: `${refDisplayRepo(pr.ref)}#${refNumber(pr.ref)}`,
      }));
      const workspace: SwitchItem = {
        key: `review:${ws.id}`,
        label: "Review",
        title: ws.name,
        subtitle: prs.map(({ pr }) => pr.title).join(" · "),
        keywords: prs.flatMap(({ pr, ref }) => [pr.title, ref]),
        target: { kind: "review", id: ws.id },
      };
      const prRows = prs.map(
        ({ pr, ref }): SwitchItem => ({
          key: `review-pr:${pr.id}`,
          label: "PR",
          title: pr.title,
          subtitle: `${ref} · in ${ws.name}`,
          keywords: [ref, ws.name, pr.author ?? "", pr.headRef ?? ""],
          target: { kind: "review", id: ws.id, prId: pr.id },
        }),
      );
      return [workspace, ...prRows];
    });
}

export function tabItems(): SwitchItem[] {
  return NAV_ITEMS.map((item) => ({
    key: `tab:${item.id}`,
    label: "View",
    title: item.label,
    subtitle: "Go to view",
    keywords: [item.id],
    target: { kind: "tab", tab: item.id },
  }));
}

/**
 * How well `item` answers `tokens`, or null when a token matches nowhere.
 * Every word typed has to appear somewhere, the way a search for "auth fix"
 * means both words. A word at the start of the title counts most, then at the
 * start of any word in it, then anywhere in it, then in the keywords.
 */
export function matchScore(item: SwitchItem, tokens: string[]): number | null {
  const title = item.title.toLowerCase();
  const otherText = [item.subtitle, ...item.keywords].join(" ").toLowerCase();
  let score = 0;
  for (const token of tokens) {
    if (title.startsWith(token)) score += 4;
    else if (title.split(/[\s\-_/#:.]+/).some((word) => word.startsWith(token))) score += 3;
    else if (title.includes(token)) score += 2;
    else if (otherText.includes(token)) score += 1;
    else return null;
  }
  return score;
}

/** Matches the keys `workspaceItems` and `reviewItems` give their rows. */
const placeKey = (place: RecentPlace) => `${place.kind}:${place.id}`;

/**
 * The rows for `query`, best first. Places visited recently win ties, and with
 * no query they lead the list. The place on screen goes last among them, so
 * the first row is always somewhere else, which makes Cmd+K then Enter a
 * flip back to the previous workspace.
 *
 * A review PR gets its own row only once something is typed: with an empty
 * query its workspace stands in for it.
 */
export function rankSwitchItems(
  items: SwitchItem[],
  query: string,
  recent: RecentPlace[],
  onScreen: RecentPlace | null,
): SwitchItem[] {
  const current = onScreen ? placeKey(onScreen) : null;
  const recency = new Map<string, number>();
  for (const place of recent) {
    const key = placeKey(place);
    if (key !== current && !recency.has(key)) recency.set(key, recency.size);
  }
  if (current) recency.set(current, recency.size);
  const recentRank = (item: SwitchItem) => recency.get(item.key) ?? Number.POSITIVE_INFINITY;

  const tokens = query.toLowerCase().split(/\s+/).filter(Boolean);
  const scored = items.flatMap((item, index) => {
    if (tokens.length === 0) {
      const isReviewPr = item.target.kind === "review" && item.target.prId !== undefined;
      return isReviewPr ? [] : [{ item, index, score: 0 }];
    }
    const score = matchScore(item, tokens);
    return score === null ? [] : [{ item, index, score }];
  });
  scored.sort(
    (a, b) => b.score - a.score || recentRank(a.item) - recentRank(b.item) || a.index - b.index,
  );
  return scored.slice(0, MAX_SWITCH_ROWS).map(({ item }) => item);
}
