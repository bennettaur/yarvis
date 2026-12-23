import { ChevronDown, ChevronRight } from "lucide-react";
import { useState } from "react";
import {
  contextPercent,
  type LiveSession,
  sessionStatus,
  useLiveSessions,
} from "../../lib/liveSessions";
import LiveSessionDetails from "./LiveSessionDetails";

const EXPANDED_KEY = "yarvis.workspaces.sessionsExpanded";

function summary(session: LiveSession): string {
  const count = session.subagents.length;
  const percent = contextPercent(session);
  return [
    sessionStatus(session),
    count > 0 && `${count} subagent${count === 1 ? "" : "s"}`,
    session.model,
    percent !== null && `${percent}% context`,
  ]
    .filter(Boolean)
    .join(" · ");
}

/** What the workspace's running sessions are doing: a line for each that opens into the details. */
export default function WorkspaceSessions({ workspaceId }: { workspaceId: string }) {
  const sessions = useLiveSessions(workspaceId).data ?? [];
  const [expanded, setExpanded] = useState(() => localStorage.getItem(EXPANDED_KEY) === "1");
  if (sessions.length === 0) return null;

  const toggle = () => {
    if (expanded) localStorage.removeItem(EXPANDED_KEY);
    else localStorage.setItem(EXPANDED_KEY, "1");
    setExpanded(!expanded);
  };
  const Chevron = expanded ? ChevronDown : ChevronRight;
  return (
    <div className="mt-2 text-xs">
      <button
        type="button"
        aria-expanded={expanded}
        onClick={toggle}
        className="flex max-w-full items-start gap-1 text-left text-zinc-400 hover:text-zinc-200"
      >
        <Chevron aria-hidden className="mt-0.5 h-3 w-3 shrink-0" />
        {expanded ? (
          "Sessions"
        ) : (
          <span className="min-w-0">
            {sessions.map((session) => (
              <span key={session.claudeSessionId} className="block truncate">
                {summary(session)}
              </span>
            ))}
          </span>
        )}
      </button>
      {expanded && (
        <ul className="mt-1 space-y-2 pl-4">
          {sessions.map((session) => (
            <li key={session.claudeSessionId}>
              <LiveSessionDetails session={session} />
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
