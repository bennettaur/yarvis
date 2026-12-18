import type { AgentActivity } from "../../lib/workspaces";

export const AGENT_ACTIVITY_LABELS: Record<AgentActivity, string> = {
  working: "Agent is working",
  blocked: "Agent is waiting on a permission prompt",
};

/** A small spinner while a workspace's agent works, or an amber ring while it waits on a permission prompt. */
export default function AgentActivityIndicator({ activity }: { activity?: AgentActivity }) {
  if (!activity) return null;
  const label = AGENT_ACTIVITY_LABELS[activity];
  return (
    <span
      role="img"
      aria-label={label}
      title={label}
      className={
        activity === "working"
          ? "h-2.5 w-2.5 shrink-0 animate-spin rounded-full border-[1.5px] border-indigo-400 border-t-transparent motion-reduce:animate-none"
          : "h-2.5 w-2.5 shrink-0 rounded-full border-[1.5px] border-amber-400"
      }
    />
  );
}
