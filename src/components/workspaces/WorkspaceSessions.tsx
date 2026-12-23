import { ChevronDown, ChevronRight } from "lucide-react";
import { useState } from "react";
import { liveSessionId, sessionSummary, useLiveSessions } from "../../lib/liveSessions";
import LiveSessionDetails from "./LiveSessionDetails";

const EXPANDED_KEY = "yarvis.workspaces.sessionsExpanded";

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
              <span key={liveSessionId(session)} className="block truncate">
                {sessionSummary(session)}
              </span>
            ))}
          </span>
        )}
      </button>
      {expanded && (
        <ul className="mt-1 space-y-2 pl-4">
          {sessions.map((session) => (
            <li key={liveSessionId(session)}>
              <LiveSessionDetails session={session} />
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
