import { useEffect, useState } from "react";
import { COMPLEXITY_TIERS, type ComplexityTier } from "../lib/complexityModels";
import { type DisplayError, formatError } from "../lib/errors";
import {
  BUILTIN_HARNESS_ID,
  getOffloadConfig,
  getOffloadHarnesses,
  MAX_CONCURRENT_LIMIT,
  MAX_TIMEOUT_MINUTES,
  type OffloadConfig,
  type OffloadHarness,
  saveOffloadConfig,
} from "../lib/offload";
import ErrorNotice from "./ErrorNotice";

const FIELD =
  "w-32 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-sm outline-none focus:border-zinc-500";

/**
 * How Yarvis runs the tasks Claude Code sessions hand it with the MCP
 * endpoint's offload tools. The limit matters most with a local model, which
 * slows down for everyone once it serves more than a request or two.
 */
export default function OffloadSection() {
  const [config, setConfig] = useState<OffloadConfig | null>(null);
  const [harnesses, setHarnesses] = useState<OffloadHarness[]>([]);
  const [error, setError] = useState<DisplayError | null>(null);
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);

  useEffect(() => {
    getOffloadConfig()
      .then(setConfig)
      .catch((e) => setError(formatError(e)));
    getOffloadHarnesses()
      .then(setHarnesses)
      .catch((e) => setError(formatError(e)));
  }, []);

  // An edit after a save makes "Saved" stale.
  const update = (patch: Partial<OffloadConfig>) => {
    if (!config) return;
    setConfig({ ...config, ...patch });
    setSaved(false);
  };

  const save = async () => {
    if (!config) return;
    setSaving(true);
    setSaved(false);
    try {
      setConfig(await saveOffloadConfig(config));
      setError(null);
      setSaved(true);
    } catch (e) {
      setError(formatError(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-1 text-sm font-medium uppercase tracking-wide text-zinc-500">
        Offloaded tasks
      </h2>
      <p className="mb-4 text-xs text-zinc-500">
        Claude Code sessions can hand Yarvis lookups, summaries and small coding jobs with the
        offload tools, so the work doesn't fill their context. Tasks wait in one queue and run in
        order.
      </p>

      {error && <ErrorNotice error={error} onDismiss={() => setError(null)} className="mb-3" />}

      {config && (
        <div className="space-y-4">
          <label className="block">
            <span className="block text-sm text-zinc-100">Tasks at once</span>
            <span className="mb-1 block text-xs text-zinc-500">
              Keep this at 1 or 2 for a local model.
            </span>
            <input
              type="number"
              min={1}
              max={MAX_CONCURRENT_LIMIT}
              value={config.maxConcurrent}
              onChange={(e) => update({ maxConcurrent: Number(e.target.value) })}
              className={FIELD}
            />
          </label>

          <label className="block">
            <span className="block text-sm text-zinc-100">Time limit per task (minutes)</span>
            <span className="mb-1 block text-xs text-zinc-500">
              A task still running after this fails and frees its place.
            </span>
            <input
              type="number"
              min={1}
              max={MAX_TIMEOUT_MINUTES}
              value={config.timeoutMinutes}
              onChange={(e) => update({ timeoutMinutes: Number(e.target.value) })}
              className={FIELD}
            />
          </label>

          <label className="block">
            <span className="block text-sm text-zinc-100">Yarvis agent model</span>
            <span className="mb-1 block text-xs text-zinc-500">
              The complexity tier whose model does the work. Set the tiers' models under Complexity
              tiers above.
            </span>
            <select
              value={config.yarvisTier}
              onChange={(e) => update({ yarvisTier: e.target.value as ComplexityTier })}
              className={FIELD}
            >
              {COMPLEXITY_TIERS.map((tier) => (
                <option key={tier} value={tier}>
                  {tier}
                </option>
              ))}
            </select>
          </label>

          <label className="block">
            <span className="block text-sm text-zinc-100">Coding harness</span>
            <span className="mb-1 block text-xs text-zinc-500">
              Runs coding tasks in a worktree of the session's repo, on a branch of its own, where
              it can edit, commit and push. Add harnesses under Agent harnesses.
            </span>
            <select
              value={config.harness ?? BUILTIN_HARNESS_ID}
              onChange={(e) =>
                update({
                  harness: e.target.value === BUILTIN_HARNESS_ID ? undefined : e.target.value,
                })
              }
              className={FIELD}
            >
              {harnesses.map((h) => (
                <option key={h.id} value={h.id}>
                  {h.name}
                </option>
              ))}
              {config.harness && !harnesses.some((h) => h.id === config.harness) && (
                <option value={config.harness}>{config.harness} (unavailable)</option>
              )}
            </select>
          </label>

          <div className="flex items-center gap-3">
            <button
              type="button"
              onClick={() => void save()}
              disabled={saving}
              className="rounded-md bg-indigo-600 px-3 py-1.5 text-sm hover:bg-indigo-500 disabled:opacity-50"
            >
              {saving ? "Saving…" : "Save"}
            </button>
            {saved && <span className="text-xs text-zinc-500">Saved</span>}
          </div>
        </div>
      )}
    </section>
  );
}
