/**
 * Move the tab with `dragId` next to the tab with `targetId`. `position`
 * "before" places the dragged tab immediately before the target; "after"
 * places it immediately after. If either id is unknown, or the drop would
 * be a no-op (dragged tab already sits where it would land), returns the
 * original array unchanged so callers using referential equality can skip
 * the state update.
 *
 * Pure so the reorder math is unit-testable without a React tree.
 */
export function reorderTabs<T extends { id: string }>(
  tabs: T[],
  dragId: string,
  targetId: string,
  position: "before" | "after",
): T[] {
  if (dragId === targetId) return tabs;
  const fromIndex = tabs.findIndex((t) => t.id === dragId);
  const targetIndex = tabs.findIndex((t) => t.id === targetId);
  if (fromIndex === -1 || targetIndex === -1) return tabs;

  const without = tabs.filter((_, i) => i !== fromIndex);
  // `without`'s target index shifts left by one if the dragged tab was to
  // its left; convert that to the desired insertion index by adding one for
  // an "after" drop.
  const anchor = fromIndex < targetIndex ? targetIndex - 1 : targetIndex;
  const insertAt = position === "before" ? anchor : anchor + 1;
  // No-op when the drop would land where the dragged tab already sits — the
  // insertion index in `without` equals the tab's original index in `tabs`.
  if (insertAt === fromIndex) return tabs;

  without.splice(insertAt, 0, tabs[fromIndex]);
  return without;
}

/**
 * The order to save after a drag. `next` is the new order of the tabs shown;
 * pinned tabs that aren't shown right now (their session ended, or hasn't
 * started yet) keep their place from `prevOrder`, after the rightmost
 * of the ids that preceded them there and are still in `next`, so they come back where the user left them. Regular
 * tabs absent from `next` are closed, and drop out.
 */
export function saveStripOrder(next: string[], prevOrder: string[] | undefined): string[] {
  if (!prevOrder?.length) return next;
  const shown = new Set(next);
  const saved = [...next];
  let anchor = -1;
  for (const id of prevOrder) {
    if (shown.has(id)) {
      anchor = Math.max(anchor, saved.indexOf(id));
    } else if (id.startsWith("pinned:")) {
      saved.splice(anchor + 1, 0, id);
      anchor += 1;
    }
  }
  return saved;
}

/**
 * The ids of every tab in the strip, left to right, given the user's saved
 * order. Pinned tabs and regular tabs share one order so a drag can put either
 * kind anywhere. Ids the saved order doesn't know yet land where they did
 * before it existed: a new pinned tab leads the strip, a new regular tab goes
 * last. Saved ids that no longer exist are dropped.
 */
export function orderStripIds(
  pinnedIds: string[],
  tabIds: string[],
  order: string[] | undefined,
): string[] {
  if (!order?.length) return [...pinnedIds, ...tabIds];
  const live = new Set([...pinnedIds, ...tabIds]);
  const saved = order.filter((id) => live.has(id));
  const known = new Set(saved);
  return [
    ...pinnedIds.filter((id) => !known.has(id)),
    ...saved,
    ...tabIds.filter((id) => !known.has(id)),
  ];
}
