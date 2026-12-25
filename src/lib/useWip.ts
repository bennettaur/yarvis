import { useCallback, useEffect, useRef, useState } from "react";
import { invalidate, PROVIDER_FRESHNESS, primeCache, useCachedResource } from "./resourceCache";
import { getWip, WIP_KEY, type WipOverview } from "./wip";

const NOTHING_YET: WipOverview = { items: [], unavailable: [] };

/** The list searches GitHub, so it isn't reloaded too often. */
const REFRESH_MS = 5 * 60_000;
const CHECK_MS = 60_000;

/**
 * The work-in-progress roll-up, one copy shared by the attention bar and the
 * Tasks page. It has no live stream, unlike the attention items, so it reloads
 * every few minutes while `active`, except while the window is hidden. A failed
 * reload keeps the list already shown and says so in `error`. `refresh` is for
 * the user asking for the list again.
 */
export function useWip(active: boolean, refreshMs = REFRESH_MS, checkMs = CHECK_MS) {
  const resource = useCachedResource(active ? WIP_KEY : null, () => getWip(), PROVIDER_FRESHNESS);
  const { data } = resource;
  const [asking, setAsking] = useState(false);
  const [askError, setAskError] = useState<string | null>(null);
  const loadedAt = useRef(0);

  // biome-ignore lint/correctness/useExhaustiveDependencies: each new list restarts the wait and settles a failed refresh
  useEffect(() => {
    loadedAt.current = Date.now();
    setAskError(null);
  }, [data]);

  useEffect(() => {
    if (!active) return;
    // Checked more often than it reloads, so a window that comes back into
    // view after a long time catches up soon.
    const timer = setInterval(() => {
      const due = Date.now() - loadedAt.current >= refreshMs;
      if (document.visibilityState === "hidden" || !due) return;
      loadedAt.current = Date.now();
      invalidate(WIP_KEY);
    }, checkMs);
    return () => clearInterval(timer);
  }, [active, refreshMs, checkMs]);

  // Not the resource's own refresh, which would get the server's held answers.
  const refresh = useCallback(() => {
    setAsking(true);
    getWip({ refresh: true })
      .then((loaded) => primeCache(WIP_KEY, loaded))
      .catch((e) => {
        console.error("[wip] failed to refresh the work-in-progress list:", e);
        setAskError(e instanceof Error ? e.message : String(e));
      })
      .finally(() => setAsking(false));
  }, []);

  const { items, unavailable } = data ?? NOTHING_YET;
  return {
    wip: items,
    unavailable,
    error: askError ?? resource.error,
    loading: asking || resource.loading || resource.refreshing,
    refresh,
  };
}
