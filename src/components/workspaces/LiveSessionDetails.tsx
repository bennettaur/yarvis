import {
  contextLabel,
  contextPercent,
  type LiveSession,
  runsInAgentTab,
  sessionStatus,
  workLabel,
} from "../../lib/liveSessions";

function ContextBar({ session }: { session: LiveSession }) {
  const label = contextLabel(session);
  if (!label) return null;
  const percent = contextPercent(session);
  return (
    <span className="flex items-center gap-1.5" title="Context used at the session's last reply">
      {percent !== null && (
        <span className="h-1.5 w-16 overflow-hidden rounded-full bg-zinc-800">
          <span
            className={`block h-full ${percent >= 80 ? "bg-amber-400" : "bg-indigo-400"}`}
            style={{ width: `${percent}%` }}
          />
        </span>
      )}
      {label}
    </span>
  );
}

/** One session's kind of work, last action, model, context use and running subagents. */
export default function LiveSessionDetails({ session }: { session: LiveSession }) {
  return (
    <div className="space-y-1 text-xs text-zinc-400">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <span className={session.blocked ? "text-amber-300" : "text-zinc-200"}>
          {sessionStatus(session)}
        </span>
        <span>{runsInAgentTab(session) ? "Agent tab" : "Terminal tab"}</span>
        {session.lastAction && (
          <span className="font-mono" title="Last action">
            {session.lastAction}
          </span>
        )}
        {session.model && <span title="Model">{session.model}</span>}
        <ContextBar session={session} />
      </div>
      {session.subagents.length > 0 && (
        <ul aria-label="Running subagents" className="space-y-0.5 border-l border-zinc-800 pl-3">
          {session.subagents.map((subagent) => (
            <li key={subagent.id} className="flex flex-wrap items-center gap-x-3">
              <span className="text-zinc-300">{subagent.agentType ?? "subagent"}</span>
              <span>{workLabel(subagent.work)}</span>
              {subagent.lastAction && <span className="font-mono">{subagent.lastAction}</span>}
              {subagent.model && <span>{subagent.model}</span>}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
