import { useState } from "react";
import type { AttentionNavTarget } from "../../lib/attention";
import { dismissImprovement } from "../../lib/improvements";
import {
  type ReportSuggestions,
  retrySuggestions,
  startSuggestionSession,
} from "../../lib/verificationReports";
import LoadingIndicator from "../LoadingIndicator";
import { Button } from "../ui/button";

/** Why some aren't shown, and what asking cost. */
function runText({ leftOut, costUsd }: ReportSuggestions): string {
  const { named, repeated, unsupported, overLimit } = leftOut;
  return [
    named > 0 && `${named} left out: they named something from your PRs.`,
    repeated > 0 && `${repeated} left out: they were suggested before.`,
    unsupported > 0 && `${unsupported} left out: nothing in the report supports them.`,
    overLimit > 0 && `${overLimit} left out: a report shows at most 10.`,
    costUsd !== null && `Asking cost $${costUsd.toFixed(2)}.`,
  ]
    .filter(Boolean)
    .join(" ");
}

/** The changes a report suggests, to tick and hand to a session. */
export default function Suggestions({
  reportId,
  suggestions,
  onChanged,
  onOpen,
}: {
  reportId: string;
  suggestions: ReportSuggestions;
  onChanged: () => Promise<void>;
  onOpen: (target: AttentionNavTarget) => void;
}) {
  const { state, error, items } = suggestions;
  const about = runText(suggestions);
  const [ticked, setTicked] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);

  const waiting = items.filter((s) => !s.started);
  // One the user dismissed or started since doesn't count.
  const picked = waiting.filter((s) => ticked.includes(s.id)).map((s) => s.id);

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setFailure(null);
    try {
      await action();
    } catch (e) {
      setFailure(e instanceof Error ? e.message : String(e));
    }
    await onChanged();
    setBusy(false);
  };

  const toggle = (id: string) =>
    setTicked((ids) => (ids.includes(id) ? ids.filter((i) => i !== id) : [...ids, id]));

  return (
    <div className="space-y-2">
      {state === "running" && <LoadingIndicator label="Looking for improvements…" />}
      {state === "tooFewAnswers" && (
        <p className="text-zinc-500">
          Not enough to suggest anything. It takes 10 answers or comments from reviewers on your
          PRs.
        </p>
      )}
      {state === "done" && items.length === 0 && (
        <p className="text-zinc-500">Nothing new to suggest.</p>
      )}
      {state === "failed" && (
        <div className="flex items-center gap-2">
          <p className="text-zinc-400">Couldn't get suggestions{error ? `: ${error}` : ""}</p>
          <Button
            variant="outline"
            size="xs"
            disabled={busy}
            onClick={() => void run(() => retrySuggestions(reportId))}
          >
            Try again
          </Button>
        </div>
      )}
      {about && <p className="text-xs text-zinc-500">{about}</p>}
      <ul className="max-w-3xl space-y-2">
        {items.map((s) => (
          <li key={s.id} className="flex items-start gap-2">
            <label className="flex min-w-0 flex-1 items-start gap-2">
              <input
                type="checkbox"
                className="mt-1"
                checked={s.started || ticked.includes(s.id)}
                disabled={s.started || busy}
                onChange={() => toggle(s.id)}
              />
              <span>
                <span className="text-zinc-100">{s.title}.</span> {s.change}
                {s.evidence && <span className="block text-xs text-zinc-500">{s.evidence}</span>}
              </span>
            </label>
            {!s.started && (
              <Button
                variant="ghost"
                size="xs"
                disabled={busy}
                aria-label={`Dismiss ${s.title}`}
                onClick={() => void run(() => dismissImprovement(s.id))}
              >
                Dismiss
              </Button>
            )}
            {s.workspaceId && (
              <Button
                variant="ghost"
                size="xs"
                onClick={() => onOpen({ type: "workspace", workspaceId: s.workspaceId as string })}
              >
                Open workspace
              </Button>
            )}
          </li>
        ))}
      </ul>
      {waiting.length > 0 && (
        <div className="flex items-center gap-3">
          <Button
            size="sm"
            disabled={busy || picked.length === 0}
            onClick={() =>
              void run(async () => {
                await startSuggestionSession(reportId, picked);
              })
            }
          >
            {picked.length > 0 ? `Start a session with ${picked.length}` : "Start a session"}
          </Button>
          <p className="text-xs text-zinc-500">
            Yarvis is a public repo: tick only text you'd share.
          </p>
        </div>
      )}
      {failure && (
        <p role="alert" className="text-red-400">
          {failure}
        </p>
      )}
    </div>
  );
}
