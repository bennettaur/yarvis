import { useEffect, useState } from "react";
import {
  listShapingRuns,
  SHAPING_CACHE_KEYS,
  type ShapingKind,
  type ShapingRun,
  startShapingRun,
} from "../../lib/factoryShaping";
import { useCachedResource } from "../../lib/resourceCache";
import { formatRelativeTime } from "../../lib/time";
import { errorText } from "./board";

const POLL_MS = 10_000;
const NO_RUNS: ShapingRun[] = [];

const KINDS: { kind: ShapingKind; label: string; hint: string }[] = [
  { kind: "pitch", label: "Pitch an idea", hint: "Researches first, then interviews you." },
  {
    kind: "feature",
    label: "Talk through a feature",
    hint: "Interviews you first, then checks the plan against what exists.",
  },
];

const FIELD =
  "rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100 outline-none focus:border-zinc-600";

/** Starts shaping runs and lists them. They need no line or repo. */
export default function ShapingSection({ onOpen }: { onOpen: (id: string) => void }) {
  const runsRes = useCachedResource<ShapingRun[]>(SHAPING_CACHE_KEYS.runs, listShapingRuns);
  const runs = runsRes.data ?? NO_RUNS;
  const [kind, setKind] = useState<ShapingKind>("pitch");
  const [title, setTitle] = useState("");
  const [pitch, setPitch] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const { refresh } = runsRes;
  useEffect(() => {
    const timer = setInterval(() => void refresh(), POLL_MS);
    return () => clearInterval(timer);
  }, [refresh]);

  const start = async () => {
    setBusy(true);
    setError(null);
    try {
      const run = await startShapingRun({ kind, title: title.trim(), pitch: pitch.trim() });
      setTitle("");
      setPitch("");
      onOpen(run.id);
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section
      aria-label="Shape an idea"
      className="space-y-3 rounded-xl border border-zinc-800 bg-zinc-900/50 p-4"
    >
      <div>
        <h2 className="text-sm font-medium text-zinc-100">Shape an idea</h2>
        <p className="text-xs text-zinc-500">
          Work out the requirements with a Claude Code session that has your own tools. No line or
          repo needed.
        </p>
      </div>
      <form
        className="flex flex-col gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          void start();
        }}
      >
        <div className="flex flex-wrap gap-4 text-xs text-zinc-300">
          {KINDS.map((k) => (
            <label key={k.kind} className="flex items-center gap-1.5" title={k.hint}>
              <input
                type="radio"
                name="shaping-kind"
                checked={kind === k.kind}
                onChange={() => setKind(k.kind)}
              />
              {k.label}
            </label>
          ))}
        </div>
        <input
          aria-label="Title"
          className={FIELD}
          value={title}
          maxLength={200}
          onChange={(e) => setTitle(e.target.value)}
          placeholder="A short name for it"
        />
        <textarea
          aria-label="What you have in mind"
          className={FIELD}
          rows={3}
          value={pitch}
          maxLength={20_000}
          onChange={(e) => setPitch(e.target.value)}
          placeholder="What you have in mind, in your own words. Links are welcome."
        />
        <button
          type="submit"
          className="self-start rounded-lg bg-indigo-600 px-3 py-1.5 text-sm text-white hover:bg-indigo-500 disabled:opacity-50"
          disabled={busy || !title.trim() || !pitch.trim()}
        >
          {busy ? "Starting…" : "Start"}
        </button>
      </form>
      {error ? <p className="text-sm text-red-400">{error}</p> : null}
      {runsRes.error ? <p className="text-sm text-red-400">{runsRes.error}</p> : null}
      {runs.length > 0 ? (
        <ul className="divide-y divide-zinc-800">
          {runs.map((run) => (
            <li key={run.id}>
              <button
                type="button"
                className="flex w-full items-center gap-3 py-2 text-left text-sm text-zinc-200 hover:text-white"
                onClick={() => onOpen(run.id)}
              >
                <span className="min-w-0 flex-1 truncate">{run.title}</span>
                <span className="shrink-0 text-xs text-zinc-500">
                  {run.status === "done"
                    ? `finished ${formatRelativeTime(run.finishedAt)}`
                    : `started ${formatRelativeTime(run.createdAt)}`}
                </span>
              </button>
            </li>
          ))}
        </ul>
      ) : null}
    </section>
  );
}
