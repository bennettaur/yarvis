import { useCallback, useEffect, useRef, useState } from "react";
import { type DisplayError, formatError } from "../../../lib/errors";
import { requestOpenWorkspace } from "../../../lib/nav";
import { pollWhileVisible } from "../../../lib/pollWhileVisible";
import { ptyExists, startClaudeSession } from "../../../lib/pty";
import { getWorkspace, type WorkspaceDetail } from "../../../lib/workspaces";
import ErrorNotice from "../../ErrorNotice";
import LoadingIndicator from "../../LoadingIndicator";
import TerminalPanel from "../../TerminalPanel";
import { agentSessionId } from "../../workspaces/agentTab";
import { isTextEntry } from "../reviewShortcuts";

/** As often as the workspace view checks the same session. */
const LIVENESS_POLL_MS = 4000;

type SessionState =
  | { kind: "checking" }
  | { kind: "live" }
  | { kind: "stopped"; workspace: WorkspaceDetail }
  | { kind: "failed"; error: DisplayError };

const buttonClass =
  "shrink-0 rounded-md border border-zinc-700 px-2 py-1 text-xs text-zinc-200 hover:bg-zinc-800 disabled:opacity-50";

/**
 * The agent session of the Yarvis workspace a PR is connected to: the same PTY
 * the workspace view shows, with the workspace's own permissions, unlike the
 * read-only Ask Claude. This only attaches; ending the session is left to the
 * workspace view, and starting one to the user.
 *
 * The terminal is mounted only while the session exists: attaching to an id
 * with no session spawns a plain shell under it instead.
 */
export default function SessionTab({
  workspaceId,
  workspaceName,
}: {
  workspaceId: string;
  workspaceName: string;
}) {
  const [session, setSession] = useState<SessionState>({ kind: "checking" });
  const [terminalKey, setTerminalKey] = useState(0);
  const [starting, setStarting] = useState(false);
  const [startError, setStartError] = useState<DisplayError | null>(null);
  // Only the latest check may set the state, so one sent before a start can't
  // answer "stopped" after it.
  const attempt = useRef(0);

  const check = useCallback(async () => {
    const mine = ++attempt.current;
    let next: SessionState;
    let running: boolean | null = null;
    try {
      running = await ptyExists(agentSessionId(workspaceId));
      next = running
        ? { kind: "live" }
        : { kind: "stopped", workspace: await getWorkspace(workspaceId) };
    } catch (e) {
      next = { kind: "failed", error: formatError(e) };
    }
    if (mine !== attempt.current) return;
    // Not knowing whether it runs says nothing about a session already on screen.
    setSession((s) => (running === null && s.kind === "live" ? s : next));
  }, [workspaceId]);

  useEffect(() => {
    const stop = pollWhileVisible(check, LIVENESS_POLL_MS);
    return () => {
      stop();
      attempt.current++;
    };
  }, [check]);

  // A terminal whose process ended never attaches again, so a session restarted
  // elsewhere needs a new one. The key forces it even when the check answers
  // before "checking" is drawn.
  const sessionEnded = () => {
    setSession({ kind: "checking" });
    setTerminalKey((k) => k + 1);
    void check();
  };

  const start = async (workspace: WorkspaceDetail) => {
    setStarting(true);
    setStartError(null);
    try {
      await startClaudeSession(workspace.id, workspace.rootPath, workspace.name, false);
      await check();
    } catch (e) {
      setStartError(formatError(e));
    } finally {
      setStarting(false);
    }
  };

  const openWorkspace = (
    <button
      type="button"
      onClick={() => requestOpenWorkspace({ id: workspaceId })}
      title={`Jump to the “${workspaceName}” workspace`}
      className={buttonClass}
    >
      Open workspace
    </button>
  );

  if (session.kind === "checking") {
    return (
      <div className="p-4">
        <LoadingIndicator label="Looking for the workspace's session…" />
      </div>
    );
  }
  if (session.kind === "failed") {
    return (
      <div className="p-4">
        <ErrorNotice
          error={session.error}
          actions={
            <button type="button" onClick={() => void check()} className={buttonClass}>
              Retry
            </button>
          }
        />
      </div>
    );
  }
  if (session.kind === "stopped") {
    const { workspace } = session;
    const active = workspace.status === "active";
    return (
      <div className="flex flex-col items-start gap-3 p-4 text-sm text-zinc-400">
        <p>
          {active
            ? `No agent session is running in the “${workspace.name}” workspace.`
            : `The “${workspace.name}” workspace can't run a session now. Its status is “${workspace.status}”.`}
        </p>
        <div className="flex gap-2">
          {active && (
            <button
              type="button"
              disabled={starting}
              onClick={() => void start(workspace)}
              title="Start your default agent in the workspace's folder"
              className={buttonClass}
            >
              {starting ? "Starting…" : "Start session"}
            </button>
          )}
          {openWorkspace}
        </div>
        {startError && <ErrorNotice error={startError} />}
      </div>
    );
  }
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex items-center gap-2 border-b border-emerald-900 bg-emerald-950/40 px-3 py-1.5 text-xs text-emerald-200">
        <span className="min-w-0 flex-1">
          The “{workspaceName}” workspace's own session: it can edit that workspace's files and run
          commands there. Closing this tab leaves it running.
        </span>
        {openWorkspace}
      </div>
      <div className="min-h-0 flex-1">
        <TerminalPanel
          key={terminalKey}
          sessionId={agentSessionId(workspaceId)}
          embedded
          onExit={sessionEnded}
          // The poll can bring the session up while the reader writes a comment,
          // whose next keys would then be instructions to the agent.
          takesFocus={!isTextEntry(document.activeElement)}
        />
      </div>
    </div>
  );
}
