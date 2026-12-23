import { useEffect } from "react";
import type { ReviewWorkspacePr } from "../../lib/reviewWorkspaces/api";
import { findWorkspaceForPr } from "../../lib/workspaces";
import {
  openTab,
  orphanedSessions,
  pruneTabs,
  rehomeSessions,
  type TabLayout,
} from "./tabs/tabLayout";

/**
 * Keeps the open tabs in step with the PRs in the review workspace. A removed
 * PR takes its tabs with it, except a workspace session tab, which moves to a
 * remaining PR connected to the same Yarvis workspace. A layout left empty
 * opens on the first PR's description, so there is always something to read.
 */
export function usePrunedTabs(
  /** Null until the review workspace has loaded. */
  prs: ReviewWorkspacePr[] | null,
  layout: TabLayout,
  update: (fn: (layout: TabLayout) => TabLayout) => void,
): void {
  const ordered = prs && [...prs].sort((a, b) => a.position - b.position);
  const prIds = ordered?.map((p) => p.id).join(",");
  const orphans = ordered
    ? orphanedSessions(layout, new Set(ordered.map((p) => p.id))).join(",")
    : "";

  // biome-ignore lint/correctness/useExhaustiveDependencies: keyed on which PRs there are, not on every poll's fresh rows
  useEffect(() => {
    if (!ordered) return;
    update((l) =>
      openFirstIfEmpty(pruneTabs(l, new Set(ordered.map((p) => p.id))), ordered[0]?.id),
    );
  }, [prIds, update]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: as above, plus which session tabs lost their PR
  useEffect(() => {
    if (!ordered || !orphans) return;
    let current = true;
    void Promise.all(
      ordered.map(async (p) => ({
        prId: p.id,
        // A failed lookup counts as not connected. That closes the tab at
        // worst, and the session keeps running.
        workspaceId: (await findWorkspaceForPr(p.ref).catch(() => null))?.id ?? null,
      })),
    ).then((owners) => {
      if (current) update((l) => openFirstIfEmpty(rehomeSessions(l, owners), ordered[0]?.id));
    });
    return () => {
      current = false;
    };
  }, [prIds, orphans, update]);
}

function openFirstIfEmpty(layout: TabLayout, firstPrId: string | undefined): TabLayout {
  const isEmpty = layout.groups.every((g) => g.tabs.length === 0);
  return isEmpty && firstPrId ? openTab(layout, { kind: "description", prId: firstPrId }) : layout;
}
