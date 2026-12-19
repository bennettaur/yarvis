import { useEffect } from "react";
import { primeCache, useCachedResource } from "./resourceCache";
import { type AgentActivity, getAgentActivity } from "./workspaces";

/** How often the activity indicators are read while the window is in front. */
export const AGENT_ACTIVITY_POLL_MS = 5_000;

export const AGENT_ACTIVITY_KEY = "workspaces:agent-activity";

const NONE: Record<string, AgentActivity> = {};

function sameActivity(a: Record<string, AgentActivity>, b: Record<string, AgentActivity>) {
  const keys = Object.keys(a);
  return keys.length === Object.keys(b).length && keys.every((k) => a[k] === b[k]);
}

/**
 * Which workspaces' agents are working or blocked. Read through the resource
 * cache, so the indicators survive a tab switch, and kept current by a poll
 * that runs only while the window is visible. A failed read keeps the last
 * answer: the indicator is a glance, not worth an error on screen.
 */
export function useWorkspaceAgentActivity(): Record<string, AgentActivity> {
  const res = useCachedResource(AGENT_ACTIVITY_KEY, getAgentActivity);

  // Chained rather than on an interval so a slow read can't overlap the next tick.
  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const tick = async () => {
      timer = null;
      try {
        const next = await getAgentActivity();
        // An unchanged answer keeps the old object, so the row props stay equal.
        if (live)
          primeCache(AGENT_ACTIVITY_KEY, (current: Record<string, AgentActivity> | null) =>
            current && sameActivity(current, next) ? current : next,
          );
      } catch {
        // Keep what's on screen; the next tick tries again.
      }
      if (live && !document.hidden) timer = setTimeout(tick, AGENT_ACTIVITY_POLL_MS);
    };
    const onVisibility = () => {
      if (!document.hidden && live && timer === null) void tick();
    };

    timer = setTimeout(tick, AGENT_ACTIVITY_POLL_MS);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      live = false;
      if (timer !== null) clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, []);

  return res.data ?? NONE;
}
