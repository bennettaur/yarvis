import { useEffect, useRef, useState } from "react";
import { type AutomationRow, needsPass } from "../../lib/automations";

/** The server starts what came due once a minute, so what ran shows up to this much later. */
const TICK_MS = 60_000;
/** The longest delay a timer takes; a longer one fires at once. */
const MAX_DELAY_MS = 2 ** 31 - 1;

/**
 * Reads the lists again when a time they show passes, so none is left in the
 * past, and once more after the server has started what came due then.
 */
export function useRefreshWhenDue(rows: readonly AutomationRow[], refresh: () => void) {
  const [followUp, setFollowUp] = useState<number | null>(null);
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;

  const now = Date.now();
  const times = rows.flatMap((row) => {
    if (!row.nextAt) return [];
    const at = new Date(row.nextAt).getTime();
    // A pass says when it is done; the rest only change in a list read again.
    return needsPass(row) ? [at] : [at, at + TICK_MS];
  });
  const next = Math.min(...times.filter((at) => at > now), followUp ?? Number.POSITIVE_INFINITY);

  useEffect(() => {
    const delay = next - Date.now();
    if (delay > MAX_DELAY_MS) return;
    const timer = setTimeout(
      () => {
        setFollowUp((current) => (current === next ? null : next + TICK_MS));
        refreshRef.current();
      },
      Math.max(delay, 0),
    );
    return () => clearTimeout(timer);
  }, [next]);
}
