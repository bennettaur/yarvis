import { useCallback, useEffect, useRef, useState } from "react";
import { type DisplayError, formatError } from "../../../lib/errors";
import { pollWhileVisible } from "../../../lib/pollWhileVisible";
import { refDisplayRepo, refNumber } from "../../../lib/pr/ref";
import { ptyExists, startReviewShell } from "../../../lib/pty";
import { reviewShellSessionId } from "../../../lib/reviewWorkspaces/api";
import ErrorNotice from "../../ErrorNotice";
import LoadingIndicator from "../../LoadingIndicator";
import TerminalPanel from "../../TerminalPanel";
import { isTextEntry } from "../reviewShortcuts";
import type { TabContext } from "./types";

/** As often as the workspace session tab checks its session. */
const LIVENESS_POLL_MS = 4000;

type ShellState =
  | { kind: "checking" }
  | { kind: "closed" }
  | { kind: "live" }
  | { kind: "failed"; error: DisplayError };

/**
 * The user's own shell in the PR's checkout, for fixing its setup by hand.
 * Nothing confines it and the checkout is the PR author's code, so the tab
 * warns and opens one only on a click. One already running is shown as it is:
 * the user was warned when they opened it.
 */
export default function TerminalTab({ ctx }: { ctx: TabContext }) {
  const { workspaceId, pr } = ctx;
  const sessionId = reviewShellSessionId(pr.id);
  const checkoutReady = pr.status === "ready" && pr.worktreeStatus === "ready" && !!pr.headSha;
  const [shell, setShell] = useState<ShellState>({ kind: "checking" });
  const [terminalKey, setTerminalKey] = useState(0);
  const [opening, setOpening] = useState(false);
  const [openError, setOpenError] = useState<DisplayError | null>(null);
  // Only the latest check may set the state, so a slow one can't undo an open.
  const attempt = useRef(0);

  const check = useCallback(async () => {
    const mine = ++attempt.current;
    let next: ShellState;
    let running: boolean | null = null;
    try {
      running = await ptyExists(sessionId);
      next = { kind: running ? "live" : "closed" };
    } catch (e) {
      next = { kind: "failed", error: formatError(e) };
    }
    if (mine !== attempt.current) return;
    // Not knowing whether it runs says nothing about a shell already on screen.
    setShell((s) => (running === null && s.kind === "live" ? s : next));
  }, [sessionId]);

  useEffect(() => {
    const stop = pollWhileVisible(check, LIVENESS_POLL_MS);
    return () => {
      stop();
      attempt.current++;
    };
  }, [check]);

  // A terminal whose shell ended never attaches again, so the next shell needs
  // a new one. A check sent before the end can't bring the old one back.
  const ended = () => {
    attempt.current++;
    setShell({ kind: "closed" });
    setTerminalKey((k) => k + 1);
  };

  const open = async () => {
    setOpening(true);
    setOpenError(null);
    try {
      await startReviewShell(workspaceId, pr.id);
      await check();
    } catch (e) {
      setOpenError(formatError(e));
    } finally {
      setOpening(false);
    }
  };

  if (shell.kind === "checking") {
    return (
      <div className="p-4">
        <LoadingIndicator label="Looking for the terminal…" />
      </div>
    );
  }
  if (shell.kind === "failed") {
    return (
      <div className="p-4">
        <ErrorNotice
          error={shell.error}
          actions={
            <button
              type="button"
              onClick={() => void check()}
              className="rounded-md border border-zinc-700 px-2 py-1 text-xs text-zinc-200 hover:bg-zinc-800"
            >
              Retry
            </button>
          }
        />
      </div>
    );
  }
  if (shell.kind === "live") {
    return (
      <div className="flex h-full min-h-0 flex-col">
        <p className="border-b border-zinc-800 px-3 py-1.5 text-xs text-amber-300">
          Not sandboxed: this shell runs as you, in code from this PR. Closing the tab leaves it
          running; type exit to end it.
        </p>
        <div className="min-h-0 flex-1">
          <TerminalPanel
            key={terminalKey}
            sessionId={sessionId}
            embedded
            onExit={ended}
            // The poll can bring the shell up while the reader writes a comment,
            // whose next keys would then go to it.
            takesFocus={!isTextEntry(document.activeElement)}
          />
        </div>
      </div>
    );
  }
  return (
    <div className="flex max-w-xl flex-col items-start gap-3 p-4">
      <h3 className="text-sm font-medium text-zinc-100">
        Open a terminal in the checkout of {refDisplayRepo(pr.ref)}#{refNumber(pr.ref)}?
      </h3>
      <p className="text-xs text-zinc-300">
        The terminal is not sandboxed. It is a normal shell that runs as you, with your files, your
        credentials and your network. The checkout holds code from this PR, and any of it you run
        (install hooks, build scripts, tests) can use all of that. Your shell's own hooks, such as
        mise or direnv, may act on the PR's files as soon as it opens. Only open it if you trust the
        author.
      </p>
      {openError && <ErrorNotice error={openError} />}
      <button
        type="button"
        onClick={() => void open()}
        disabled={opening || !checkoutReady}
        title={checkoutReady ? undefined : "The PR isn't checked out yet"}
        className="rounded-md bg-indigo-600 px-3 py-1.5 text-sm font-medium hover:bg-indigo-500 disabled:opacity-40"
      >
        {opening ? "Opening…" : "Open terminal"}
      </button>
    </div>
  );
}
