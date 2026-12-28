import { memo, useState } from "react";
import {
  describeUsage,
  getPass,
  type HeadsDownPass,
  type PassMessage,
  usageDetail,
} from "../../lib/headsDown";
import { useThrottledText } from "../../lib/useThrottledText";
import { useWorkspaceNames, type WorkspaceNames } from "../../lib/workspaceMentions";
import Markdown from "../Markdown";
import TurnActivity from "../TurnActivity";
import AgentMark from "./AgentMark";
import type { LivePass } from "./useLivePass";

/** The sleep reasons the server records for a pass cut short on purpose (`heads_down/pass.rs`). */
const STOPPED_BY_USER = "stopped by you";
const REACHED_STOP_TIME = "reached the stop time";

export function describeSleep(pass: HeadsDownPass): string | null {
  if (pass.sleepReason === STOPPED_BY_USER) return "Stopped by you";
  if (pass.sleepReason === REACHED_STOP_TIME) return "Stopped at the stop time";
  if (pass.sleepMinutes === null) return null;
  return `Then slept ${pass.sleepMinutes} min${pass.sleepReason ? ` (${pass.sleepReason})` : ""}`;
}

function describeCalls(pass: HeadsDownPass): string | null {
  if (!pass.callCount) return null;
  const failed = pass.failedCalls?.filter((c) => !c.noResult).length ?? 0;
  return callTally(pass.callCount, failed, (pass.failedCalls?.length ?? 0) - failed);
}

export function callTally(count: number, failed: number, noResult: number): string {
  return [
    `${count} tool call${count === 1 ? "" : "s"}`,
    failed > 0 ? `${failed} failed` : null,
    noResult > 0 ? `${noResult} with no result` : null,
  ]
    .filter(Boolean)
    .join(" · ");
}

/** One finished pass: what it left, how it ended, and its transcript one click away. */
function PassRow({
  pass,
  workspaceNames,
}: {
  pass: HeadsDownPass;
  workspaceNames: WorkspaceNames;
}) {
  const [isOpen, setIsOpen] = useState(false);
  const [messages, setMessages] = useState<PassMessage[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  const toggle = async () => {
    const next = !isOpen;
    setIsOpen(next);
    if (next && messages === null) {
      try {
        setMessages((await getPass(pass.id)).messages);
      } catch (e) {
        setError(e instanceof Error ? e.message : String(e));
      }
    }
  };

  // The first message is the prompt the pass started from; the rest is what it did.
  const replies = messages?.filter((m) => m.role === "assistant") ?? [];
  const sleep = describeSleep(pass);
  const calls = describeCalls(pass);
  const failedCalls = pass.failedCalls ?? [];

  return (
    <li className="rounded-lg border border-zinc-800 bg-zinc-900/40">
      <button
        type="button"
        onClick={() => void toggle()}
        aria-expanded={isOpen}
        className="w-full px-3 py-2 text-left"
      >
        <div className="flex flex-wrap items-baseline gap-x-2 text-sm text-zinc-200">
          <span>{new Date(pass.startedAt).toLocaleString()}</span>
          {pass.error && <span className="text-xs text-red-400">failed</span>}
          {calls && <span className="text-xs text-zinc-500">{calls}</span>}
          {pass.usage && (
            <span className="text-xs text-zinc-500" title={usageDetail(pass.usage)}>
              {calls && "· "}
              {describeUsage(pass.usage)}
            </span>
          )}
        </div>
        {sleep && <p className="mt-0.5 text-xs text-zinc-500">{sleep}</p>}
      </button>
      {(pass.notes || pass.error || failedCalls.length > 0) && (
        <div className="space-y-1 px-3 pb-2">
          {pass.notes && (
            <Markdown className="text-xs text-zinc-400" workspaceNames={workspaceNames}>
              {pass.notes}
            </Markdown>
          )}
          {pass.error && <p className="text-xs text-red-300/80">{pass.error}</p>}
          {failedCalls.length > 0 && (
            <ul className="space-y-0.5 text-xs text-zinc-500">
              {failedCalls.map((call, i) => (
                // biome-ignore lint/suspicious/noArrayIndexKey: the same call can fail twice, and the list never reorders
                <li key={i} className="break-words">
                  {call.noResult ? (
                    <span className="text-amber-400">?</span>
                  ) : (
                    <span className="text-red-400">✕</span>
                  )}{" "}
                  {call.server ? `${call.server}/` : ""}
                  {call.name}
                  {call.noResult ? ": no result" : call.error ? `: ${call.error}` : ""}
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
      {isOpen && (
        <div className="border-t border-zinc-800 px-3 py-2">
          {error && <p className="text-xs text-red-400">{error}</p>}
          {messages === null && !error && <p className="text-xs text-zinc-500">Loading…</p>}
          {messages !== null && replies.length === 0 && (
            <p className="text-xs text-zinc-500">Nothing recorded for this pass.</p>
          )}
          {replies.map((m) => (
            <div key={m.id}>
              <TurnActivity activity={m.toolCalls ?? []} />
              {m.content && (
                <Markdown className="text-sm text-zinc-200" workspaceNames={workspaceNames}>
                  {m.content}
                </Markdown>
              )}
            </div>
          ))}
        </div>
      )}
    </li>
  );
}

/** The latest thing the pass thought, folded to one line until opened. */
function LatestThought({ text, isThinking }: { text: string; isThinking: boolean }) {
  const firstLine = text.trim().split("\n")[0] ?? "";
  return (
    <details className="group mb-2 rounded-md border border-zinc-800 bg-zinc-900/60 text-xs">
      <summary className="flex cursor-pointer list-none items-center gap-2 px-2 py-1.5 text-zinc-400 hover:text-zinc-200">
        <span className="shrink-0 transition-transform group-open:rotate-90">›</span>
        <span
          className={`shrink-0 ${isThinking ? "animate-pulse motion-reduce:animate-none" : ""}`}
        >
          {isThinking ? "Thinking:" : "Last thought:"}
        </span>
        <span className="truncate group-open:hidden">{firstLine}</span>
      </summary>
      <pre className="max-h-64 overflow-auto whitespace-pre-wrap px-2 pb-2 text-zinc-400">
        {text}
      </pre>
    </details>
  );
}

/** Memoized so the card's other updates don't parse the reply again. */
const LiveReply = memo(Markdown);

/** The pass in flight: its calls, its latest thought and what it has written so far. */
export function LivePassCard({
  live,
  workspaceNames,
}: {
  live: LivePass;
  workspaceNames: WorkspaceNames;
}) {
  const text = useThrottledText(live.text);
  return (
    <div className="rounded-lg border border-indigo-500/40 bg-indigo-500/5 p-3">
      <div className="mb-2 flex items-center gap-2 text-xs font-medium text-indigo-300">
        <AgentMark state="working" className="h-5 w-5" />
        Working now
        {live.activity.length > 0 && (
          <span className="font-normal text-zinc-500">
            · {live.activity.length} tool call{live.activity.length === 1 ? "" : "s"}
          </span>
        )}
      </div>
      {live.error && (
        <p className="mb-2 text-xs text-amber-300">
          {live.retrying ? `${live.error} Trying again shortly.` : live.error}
        </p>
      )}
      {live.thought && <LatestThought text={live.thought} isThinking={live.isThinking} />}
      <TurnActivity activity={live.activity} running />
      {text && (
        <LiveReply className="text-sm text-zinc-200" workspaceNames={workspaceNames}>
          {text}
        </LiveReply>
      )}
    </div>
  );
}

/** What heads-down mode has been doing: the pass in flight, live, and the ones before it. */
export default function PassList({
  passes,
  live,
  loading,
  limit,
  onShowAll,
}: {
  passes: HeadsDownPass[];
  live: LivePass | null;
  /** Nothing to show yet, so the empty state would be wrong. */
  loading: boolean;
  /** Show only the latest this many finished passes. All of them when left out. */
  limit?: number;
  /** Where the "show all" link under a limited list goes. */
  onShowAll?: () => void;
}) {
  const allFinished = passes.filter((p) => p.finishedAt !== null);
  const finished = limit === undefined ? allFinished : allFinished.slice(0, limit);
  const hidden = allFinished.length - finished.length;
  const workspaceNames = useWorkspaceNames();
  return (
    <div className="space-y-2">
      {live && <LivePassCard live={live} workspaceNames={workspaceNames} />}
      {finished.length === 0 && !live ? (
        <p className="text-sm text-zinc-500">{loading ? "Loading…" : "No passes yet."}</p>
      ) : (
        <ul className="space-y-2">
          {finished.map((pass) => (
            <PassRow key={pass.id} pass={pass} workspaceNames={workspaceNames} />
          ))}
        </ul>
      )}
      {hidden > 0 && onShowAll && (
        <button
          type="button"
          onClick={onShowAll}
          className="text-sm text-zinc-400 hover:text-zinc-200"
        >
          Show {hidden} earlier pass{hidden === 1 ? "" : "es"}
        </button>
      )}
    </div>
  );
}
