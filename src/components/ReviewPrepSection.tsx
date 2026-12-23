import { useCallback, useEffect, useState } from "react";
import { invalidate } from "../lib/resourceCache";
import {
  getReviewPrepConfig,
  MAX_READY_LIMIT,
  REVIEW_STREAM_CACHE_KEY,
  saveReviewPrepConfig,
} from "../lib/reviewPrep";

const LABEL = "PRs ready at once";

/** How many PRs review prep keeps ready for the user before the rest wait. */
export default function ReviewPrepSection() {
  const [saved, setSaved] = useState<number | null>(null);
  // Edited as text and saved on blur, so a half-typed number isn't sent.
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<string | null>(null);

  const show = useCallback((maxReady: number) => {
    setSaved(maxReady);
    setDraft(String(maxReady));
  }, []);

  useEffect(() => {
    getReviewPrepConfig()
      .then((config) => show(config.maxReady))
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, [show]);

  const commit = async () => {
    if (saved === null) return;
    const value = Number(draft);
    if (value === saved) return;
    if (!Number.isInteger(value) || value < 1 || value > MAX_READY_LIMIT) {
      setDraft(String(saved));
      setError(`${LABEL} must be a whole number from 1 to ${MAX_READY_LIMIT}.`);
      return;
    }
    try {
      show((await saveReviewPrepConfig({ maxReady: value })).maxReady);
      setError(null);
      // The Heads down page's review stream shows this number.
      invalidate(REVIEW_STREAM_CACHE_KEY);
    } catch (e) {
      setDraft(String(saved));
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <section>
      <h2 className="mb-2 text-sm font-medium uppercase tracking-wide text-zinc-500">
        Review prep
      </h2>
      <p className="mb-3 text-sm text-zinc-500">
        Review prep checks out and verifies pull requests before you review them. Past this many
        ready or being prepared, further PRs wait in a backlog. A stack is prepared whole even past
        it.
      </p>
      <div className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-3">
        <label className="grid grid-cols-[180px_1fr] items-center gap-2">
          <span className="text-sm text-zinc-300">{LABEL}</span>
          <input
            className="w-20 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm outline-none focus:border-zinc-500"
            type="number"
            min={1}
            max={MAX_READY_LIMIT}
            value={draft}
            disabled={saved === null}
            onChange={(e) => setDraft(e.target.value)}
            onBlur={() => void commit()}
          />
        </label>
      </div>
      {error && <p className="mt-2 text-sm text-red-400">{error}</p>}
    </section>
  );
}
