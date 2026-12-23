import { useLiveSessions } from "../../lib/liveSessions";
import { requestOpenWorkspace } from "../../lib/nav";
import LoadingIndicator from "../LoadingIndicator";
import LiveSessionDetails from "./LiveSessionDetails";

/** Every live session across the workspaces. Clicking one opens its terminal. */
export default function LiveSessionsList() {
  const { data: sessions, error } = useLiveSessions();
  if (!sessions) {
    return error ? (
      <p className="text-sm text-red-400">{error}</p>
    ) : (
      <LoadingIndicator label="Loading live sessions…" />
    );
  }
  if (sessions.length === 0) {
    return (
      <p className="text-sm text-zinc-500">No Claude Code sessions are running in a workspace.</p>
    );
  }
  return (
    <ul className="divide-y divide-zinc-800 rounded-xl border border-zinc-800 bg-zinc-900/50">
      {sessions.map((session) => (
        <li key={`${session.sessionKey}:${session.claudeSessionId}`} className="px-4 py-3">
          <button
            type="button"
            onClick={() =>
              requestOpenWorkspace({
                id: session.workspaceId,
                focusSessionKey: session.sessionKey,
              })
            }
            className="mb-1 text-sm text-zinc-100 hover:underline"
          >
            {session.workspaceName}
          </button>
          <LiveSessionDetails session={session} />
        </li>
      ))}
    </ul>
  );
}
