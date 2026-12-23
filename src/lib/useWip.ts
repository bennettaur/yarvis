import { useEffect, useState } from "react";
import { getWip, type WipItem } from "./wip";

/** The list searches GitHub, so it isn't reloaded too often. */
const REFRESH_MS = 5 * 60_000;
const CHECK_MS = 60_000;

/**
 * The work-in-progress roll-up. It has no live stream, unlike the attention
 * items, so it loads each time `active` turns on and reloads every few minutes
 * while it stays on, except while the window is hidden. A failed reload keeps
 * the list already shown.
 */
export function useWip(active: boolean, refreshMs = REFRESH_MS, checkMs = CHECK_MS) {
  const [wip, setWip] = useState<WipItem[]>([]);
  const [loading, setLoading] = useState(false);

  useEffect(() => {
    if (!active) return;
    let loadedAt = 0;
    const load = () => {
      loadedAt = Date.now();
      setLoading(true);
      getWip()
        .then(setWip)
        .catch((e) => console.error("[wip] failed to load the work-in-progress list:", e))
        .finally(() => setLoading(false));
    };
    load();
    // Checked more often than it reloads, so a window that comes back into
    // view after a long time catches up soon.
    const timer = setInterval(() => {
      if (document.visibilityState !== "hidden" && Date.now() - loadedAt >= refreshMs) load();
    }, checkMs);
    return () => clearInterval(timer);
  }, [active, refreshMs, checkMs]);

  return { wip, loading };
}
