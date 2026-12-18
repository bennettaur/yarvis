import { useEffect, useState } from "react";
import { userIsLooking } from "./userIsLooking";
import { type AgentActivity, getAgentActivity } from "./workspaces";

/** How often the activity indicators are read while the window is in front. */
export const AGENT_ACTIVITY_POLL_MS = 5_000;

const NONE: Record<string, AgentActivity> = {};

/**
 * Which workspaces' agents are working or blocked, kept current while the
 * page is mounted. A failed read keeps the last answer: the indicator is a
 * glance, not worth an error on screen.
 */
export function useWorkspaceAgentActivity(): Record<string, AgentActivity> {
  const [activity, setActivity] = useState<Record<string, AgentActivity>>(NONE);

  useEffect(() => {
    let active = true;
    const read = () =>
      getAgentActivity()
        .then((next) => {
          if (active) setActivity(next);
        })
        .catch(() => {});
    void read();
    // Ticks are skipped while the window is in the background, since nobody
    // is looking at the indicators then.
    const timer = setInterval(() => {
      if (userIsLooking()) void read();
    }, AGENT_ACTIVITY_POLL_MS);
    return () => {
      active = false;
      clearInterval(timer);
    };
  }, []);

  return activity;
}
