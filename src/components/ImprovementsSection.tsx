import { useState } from "react";
import {
  acceptImprovement,
  dismissImprovement,
  IMPROVEMENTS_KEY,
  type ImprovementSuggestion,
  listImprovements,
} from "../lib/improvements";
import { SIDECAR_FRESHNESS, useCachedResource } from "../lib/resourceCache";
import { Button } from "./ui/button";

const KIND_LABELS: Record<ImprovementSuggestion["kind"], string> = {
  specialist: "new specialist",
  improvement: "improvement",
  tool: "missing tool",
};

/**
 * What Yarvis suggested would help it, to accept or dismiss. Accepting a
 * specialist saves the file shown here; accepting anything else only keeps the
 * idea, so the hint and the buttons say which one a click does.
 */
export default function ImprovementsSection({ onCreated }: { onCreated?: () => void }) {
  const { data, error, refresh } = useCachedResource(
    IMPROVEMENTS_KEY,
    listImprovements,
    SIDECAR_FRESHNESS,
  );
  const [busy, setBusy] = useState<string | null>(null);
  const [failure, setFailure] = useState<string | null>(null);

  const run = async (suggestion: ImprovementSuggestion, action: () => Promise<void>) => {
    setBusy(suggestion.id);
    setFailure(null);
    try {
      await action();
    } catch (e) {
      setFailure(e instanceof Error ? e.message : String(e));
    }
    setBusy(null);
    // After a failure too: another window may have answered it.
    refresh();
  };

  const accept = (suggestion: ImprovementSuggestion) =>
    run(suggestion, async () => {
      await acceptImprovement(suggestion);
      if (suggestion.file) onCreated?.();
    });
  const dismiss = (suggestion: ImprovementSuggestion) =>
    run(suggestion, () => dismissImprovement(suggestion.id));

  const pending = data?.filter((s) => s.status === "pending") ?? [];
  const kept = data?.filter((s) => s.status === "accepted") ?? [];

  return (
    <section>
      <h2 className="mb-2 text-sm font-medium uppercase tracking-wide text-zinc-500">
        Suggestions from Yarvis
      </h2>
      <p className="mb-3 text-sm text-zinc-500">
        Things Yarvis noticed would help it work for you, at most one a day. Creating a specialist
        saves the file shown. Keeping any other idea only keeps it on this list; nothing is built.
        One you dismiss isn't suggested again.
      </p>

      {data && pending.length === 0 && (
        <p className="text-sm text-zinc-600">No suggestions waiting.</p>
      )}
      {pending.length > 0 && (
        <ul className="divide-y divide-zinc-800 rounded-xl border border-zinc-800 bg-zinc-900/50">
          {pending.map((suggestion) => (
            <li key={suggestion.id} className="space-y-2 px-4 py-3">
              <div className="flex flex-wrap items-baseline gap-2">
                <span className="text-sm text-zinc-200">{suggestion.title}</span>
                <span className="rounded bg-zinc-800 px-1 text-[10px] text-zinc-500">
                  {KIND_LABELS[suggestion.kind]}
                </span>
                {suggestion.suggestedBy === "heads-down" && (
                  <span className="text-xs text-zinc-600">from heads-down mode</span>
                )}
              </div>
              <p className="text-sm text-zinc-400">{suggestion.reason}</p>
              {suggestion.fromOutsideContent && (
                <p className="text-xs text-amber-300">
                  Yarvis had read text other people wrote when it suggested this. Check that it is
                  something you want.
                </p>
              )}
              {suggestion.file && (
                <div>
                  <p className="font-mono text-[11px] text-zinc-600">{suggestion.file.path}</p>
                  <pre className="mt-1 max-h-96 overflow-y-auto whitespace-pre-wrap break-words rounded-md border border-zinc-800 bg-zinc-950 p-2 text-xs text-zinc-300">
                    {suggestion.file.content}
                  </pre>
                </div>
              )}
              <div className="flex justify-between gap-2">
                <Button
                  variant="outline"
                  size="xs"
                  disabled={busy !== null}
                  onClick={() => void dismiss(suggestion)}
                >
                  Dismiss
                </Button>
                <Button size="xs" disabled={busy !== null} onClick={() => void accept(suggestion)}>
                  {suggestion.file ? "Create specialist" : "Keep idea"}
                </Button>
              </div>
            </li>
          ))}
        </ul>
      )}

      {kept.length > 0 && (
        <>
          <h3 className="mb-1 mt-3 text-xs text-zinc-500">Ideas you kept</h3>
          <ul className="space-y-1">
            {kept.map((suggestion) => (
              <li key={suggestion.id} className="flex items-baseline gap-2 text-sm text-zinc-400">
                <span>
                  {suggestion.title}
                  <span className="text-zinc-600"> — {suggestion.reason}</span>
                </span>
                <Button
                  variant="ghost"
                  size="xs"
                  className="ml-auto"
                  disabled={busy !== null}
                  onClick={() => void dismiss(suggestion)}
                >
                  Remove
                </Button>
              </li>
            ))}
          </ul>
        </>
      )}
      {(failure ?? error) && <p className="mt-2 text-sm text-red-400">{failure ?? error}</p>}
    </section>
  );
}
