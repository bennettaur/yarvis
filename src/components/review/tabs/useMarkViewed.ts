import { useEffect, useState } from "react";
import { markResultsViewed } from "../../../lib/reviewWorkspaces/feedback";

/**
 * Whether an element can be seen: in view, in a window that isn't hidden. A
 * review tab stays mounted behind the others, so being rendered doesn't say so.
 */
function useOnScreen(element: HTMLElement | null): boolean {
  const [onScreen, setOnScreen] = useState(false);
  useEffect(() => {
    // happy-dom (the test environment) has no IntersectionObserver.
    if (!element || typeof IntersectionObserver === "undefined") return;
    let inView = false;
    const update = () => setOnScreen(inView && !document.hidden);
    const observer = new IntersectionObserver((entries) => {
      inView = entries[entries.length - 1]?.isIntersecting ?? false;
      update();
    });
    observer.observe(element);
    document.addEventListener("visibilitychange", update);
    return () => {
      observer.disconnect();
      document.removeEventListener("visibilitychange", update);
    };
  }, [element]);
  return onScreen;
}

/**
 * Records that the reviewer saw these verification runs' results, once the
 * element showing them is on screen. Give it the returned `ref`.
 */
export function useMarkViewed(workspaceId: string, prId: string, runIds: string[]) {
  const [element, ref] = useState<HTMLElement | null>(null);
  const onScreen = useOnScreen(element);
  const shown = [...new Set(runIds)].join(",");
  useEffect(() => {
    if (!onScreen || !shown) return;
    markResultsViewed(workspaceId, prId, shown.split(",")).catch((e) =>
      console.warn("[verification] could not record the results as viewed:", e),
    );
  }, [onScreen, shown, workspaceId, prId]);
  return ref;
}
