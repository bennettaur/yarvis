import type { AttentionItem } from "../../lib/attention";
import type { Tab } from "./nav";

/**
 * How many pending items open each page, for the dots on the nav rail. A page
 * with none is left out. A dot goes once the item is no longer pending:
 * answered, dismissed, or a note or alert opened from the bell. Opening the
 * page from the rail settles nothing, so it leaves the dot.
 */
export function waitingByTab(items: readonly AttentionItem[]): Partial<Record<Tab, number>> {
  const headsDown = items.filter((i) => i.navTarget?.type === "heads-down").length;
  return headsDown > 0 ? { "heads-down": headsDown } : {};
}
