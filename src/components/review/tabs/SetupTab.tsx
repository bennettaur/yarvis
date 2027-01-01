import { useEffect, useRef, useState } from "react";
import { refDisplayRepo, refNumber } from "../../../lib/pr/ref";
import { followReviewPrProgress, type ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import type { TabContext } from "./types";

/** What the nav says about a PR's setup run; nothing when there was no run to show. */
export function setupStatusText(pr: Pick<ReviewWorkspacePr, "setupStatus">): string | null {
  if (pr.setupStatus === "running") return "Setup is running";
  if (pr.setupStatus === "succeeded") return "Setup finished";
  if (pr.setupStatus === "failed") return "Setup failed";
  return null;
}

interface LiveOutput {
  text: string;
  /** The stream ended without the run's outcome, so nothing here is running it. */
  lost: boolean;
  error: string | null;
}

const NO_OUTPUT: LiveOutput = { text: "", lost: false, error: null };

/** The output of the setup run in flight, from its start. */
function useLiveOutput(workspaceId: string, prId: string, running: boolean): LiveOutput {
  const [live, setLive] = useState(NO_OUTPUT);
  useEffect(() => {
    if (!running) return;
    setLive(NO_OUTPUT);
    const abort = new AbortController();
    void (async () => {
      let done = false;
      try {
        for await (const event of followReviewPrProgress(workspaceId, prId, abort.signal)) {
          if (event.type === "log") setLive((l) => ({ ...l, text: l.text + event.text }));
          else if (event.type === "done") done = true;
        }
        if (!done && !abort.signal.aborted) setLive((l) => ({ ...l, lost: true }));
      } catch (e) {
        if (abort.signal.aborted) return;
        setLive((l) => ({ ...l, error: e instanceof Error ? e.message : String(e) }));
      }
    })();
    return () => abort.abort();
  }, [workspaceId, prId, running]);
  return live;
}

/**
 * The PR's setup run: its output as it arrives, then how it ended with the end
 * of the output the server kept.
 */
export default function SetupTab({ ctx }: { ctx: TabContext }) {
  const { pr, workspaceId, openSetup } = ctx;
  const running = pr.setupStatus === "running";
  const failed = pr.setupStatus === "failed";
  const live = useLiveOutput(workspaceId, pr.id, running);
  const output = running ? live.text : pr.setupLog;

  const pane = useRef<HTMLPreElement>(null);
  const atEnd = useRef(true);
  // biome-ignore lint/correctness/useExhaustiveDependencies: new output is what moves the end
  useEffect(() => {
    if (pane.current && atEnd.current) pane.current.scrollTop = pane.current.scrollHeight;
  }, [output]);

  return (
    <div className="flex h-full min-h-0 flex-col bg-zinc-950">
      <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-zinc-800 px-3 py-1.5 text-xs">
        <span className="font-medium text-zinc-200">
          {refDisplayRepo(pr.ref)}#{refNumber(pr.ref)}
        </span>
        <span className={failed ? "text-red-300" : "text-zinc-500"}>
          {setupStatusText(pr) ?? "Setup hasn't run"}
          {pr.setupHeadSha && setupStatusText(pr) && ` at ${pr.setupHeadSha.slice(0, 7)}`}
        </span>
        {(failed || (running && live.lost)) && (
          <button
            type="button"
            onClick={openSetup}
            className="ml-auto rounded border border-zinc-700 px-2 py-0.5 text-zinc-300 hover:bg-zinc-800"
          >
            Run again…
          </button>
        )}
      </div>
      {running && live.lost && (
        <p className="shrink-0 border-b border-zinc-800 px-3 py-2 text-xs text-amber-300">
          There is no output to follow. Yarvis may have restarted while setup ran.
        </p>
      )}
      {running && live.error && (
        <p
          role="alert"
          className="shrink-0 border-b border-zinc-800 px-3 py-2 text-xs text-red-400"
        >
          Couldn't follow the output: {live.error}. The end of it shows here once setup is done.
        </p>
      )}
      <pre
        ref={pane}
        onScroll={(e) => {
          const el = e.currentTarget;
          atEnd.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
        }}
        className="min-h-0 flex-1 overflow-auto whitespace-pre-wrap px-3 py-2 font-mono text-xs text-zinc-300"
      >
        {output || (running ? "Waiting for output…" : "No setup output was captured.")}
      </pre>
    </div>
  );
}
