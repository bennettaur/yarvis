import { useEffect, useRef } from "react";
import { pollWhileVisible } from "./pollWhileVisible";
import { primeCache, type Resource, useCachedResource } from "./resourceCache";

/**
 * A cached resource read again every `intervalMs` while the window is visible.
 * A failed poll keeps the last answer. `key` names everything `load` reads.
 */
export function usePolledResource<T>(
  key: string,
  load: () => Promise<T>,
  intervalMs: number,
): Resource<T> {
  const resource = useCachedResource(key, load);
  const loadRef = useRef(load);
  loadRef.current = load;
  useEffect(
    () =>
      pollWhileVisible(
        async () => {
          const next = await loadRef.current();
          // An unchanged answer keeps the old value, so nothing re-renders.
          primeCache(key, (current: T | null) =>
            JSON.stringify(current) === JSON.stringify(next) && current ? current : next,
          );
        },
        intervalMs,
        { immediate: false },
      ),
    [key, intervalMs],
  );
  return resource;
}
