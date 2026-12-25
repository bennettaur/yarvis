import { useEffect, useRef, useState } from "react";

/** The server starts what came due once a minute, so what ran shows up to this much later. */
const TICK_MS = 60_000;
/** The longest delay a timer takes; a longer one fires at once. */
const MAX_DELAY_MS = 2 ** 31 - 1;

/**
 * Reads the lists again when a time they show passes, so none is left in the
 * past, and once more after the server has started what came due then.
 */
export function useRefreshWhenDue(times: readonly (string | null)[], refresh: () => void) {
  const [followUp, setFollowUp] = useState<number | null>(null);
  const refreshRef = useRef(refresh);
  refreshRef.current = refresh;

  const now = Date.now();
  const refreshAt = times.flatMap((time) => {
    if (!time) return [];
    const at = new Date(time).getTime();
    return [at, at + TICK_MS];
  });
  const next = Math.min(
    ...refreshAt.filter((at) => at > now),
    followUp ?? Number.POSITIVE_INFINITY,
  );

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
