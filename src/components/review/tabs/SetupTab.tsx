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
  /** Nothing on the server is running the setup the PR says is running. */
  lost: boolean;
  error: string | null;
}

const NO_OUTPUT: LiveOutput = { text: "", lost: false, error: null };

/** The PR's own code prints this, and could print until the page runs out of memory. */
const MAX_LIVE_CHARS = 64 * 1024;

const FOLLOW_AGAIN_MS = 1_000;

/**
 * The output of the setup run in flight. A stream that ends without the run's
 * outcome is followed again: the connection may have dropped, this page may
 * have fallen too far behind, or a run started over keeps the PR "running".
 */
function useLiveOutput(workspaceId: string, prId: string, running: boolean): LiveOutput {
  const [live, setLive] = useState(NO_OUTPUT);
  useEffect(() => {
    if (!running) return;
    setLive(NO_OUTPUT);
    const abort = new AbortController();
    void (async () => {
      while (!abort.signal.aborted) {
        // The stream is the PR's latest run, which can be a refresh. A long
        // run's start is no longer replayed, so no phase counts as setup.
        let phase: string | null = null;
        let text = "";
        let found = false;
        try {
          for await (const event of followReviewPrProgress(workspaceId, prId, abort.signal)) {
            if (abort.signal.aborted) return;
            if (event.type !== "log") phase = event.phase;
            if (phase !== null && phase !== "setup") {
              setLive({ ...NO_OUTPUT, lost: true });
              continue;
            }
            if (event.type === "done") return;
            found = true;
            if (event.type === "log") text = (text + event.text).slice(-MAX_LIVE_CHARS);
            setLive({ ...NO_OUTPUT, text });
          }
          if (abort.signal.aborted) return;
          if (!found) setLive((l) => ({ ...l, lost: true, error: null }));
        } catch (e) {
          if (abort.signal.aborted) return;
          setLive((l) => ({ ...l, error: e instanceof Error ? e.message : String(e) }));
        }
        await new Promise((resolve) => setTimeout(resolve, FOLLOW_AGAIN_MS));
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
  const status = setupStatusText(pr);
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
          {status ?? "Setup hasn't run"}
          {/* Declining a rerun moves the commit but keeps the earlier run's result. */}
          {status &&
            pr.setupConsent === "granted" &&
            pr.setupHeadSha &&
            ` at ${pr.setupHeadSha.slice(0, 7)}`}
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
          Couldn't follow the output: {live.error}. Trying again…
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
        {output ||
          (running && !live.lost ? "Waiting for output…" : "No setup output was captured.")}
      </pre>
    </div>
  );
}
