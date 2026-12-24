import { useEffect, useState } from "react";
import {
  type BrowserHistoryStatus,
  deleteBrowserHistory,
  describeStored,
  getBrowserHistory,
  MAX_RETENTION_DAYS,
  saveBrowserHistoryRetention,
} from "../lib/browserHistory";

const button =
  "rounded-md border border-zinc-700 px-2.5 py-1 text-xs text-zinc-300 hover:bg-zinc-800 disabled:opacity-50";

/** How long recorded Chrome pages are kept, and the button that deletes them all. */
export default function BrowserHistorySection() {
  const [status, setStatus] = useState<BrowserHistoryStatus | null>(null);
  const [days, setDays] = useState("");
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const run = async (action: () => Promise<BrowserHistoryStatus>, done: string | null) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await action();
      setStatus(next);
      setDays(String(next.retentionDays));
      setNotice(done);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  // biome-ignore lint/correctness/useExhaustiveDependencies: loads once, when the section opens
  useEffect(() => {
    void run(getBrowserHistory, null);
  }, []);

  const save = () => {
    const value = Number(days);
    if (!Number.isInteger(value) || value < 1 || value > MAX_RETENTION_DAYS) {
      setNotice(null);
      setError(`Enter a whole number of days from 1 to ${MAX_RETENTION_DAYS}.`);
      return;
    }
    void run(() => saveBrowserHistoryRetention(value), "Saved.");
  };

  const deleteAll = () => {
    if (!window.confirm("Delete every page visit Yarvis has recorded? This can't be undone.")) {
      return;
    }
    void run(deleteBrowserHistory, "Deleted.");
  };

  return (
    <section className="space-y-3">
      <h2 className="text-sm font-medium uppercase tracking-wide text-zinc-500">
        Browsing history
      </h2>
      <p className="text-xs text-zinc-500">
        Yarvis can remember which pages you view in Chrome, so you can ask it what you were doing.
        It's off until you turn it on in the Yarvis extension's popup, in each Chrome profile. The
        popup also pauses it and lists the sites to leave out.
      </p>
      {status && (
        <>
          <p className="text-sm text-zinc-300">{describeStored(status)}</p>
          <div className="flex flex-wrap items-end gap-2">
            <label className="text-xs text-zinc-400">
              <span className="mb-1 block">Delete pages after (days)</span>
              <input
                type="number"
                min={1}
                max={MAX_RETENTION_DAYS}
                value={days}
                onChange={(e) => setDays(e.target.value)}
                className="w-24 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1 text-sm outline-none focus:border-zinc-500"
              />
            </label>
            <button type="button" onClick={save} disabled={busy} className={button}>
              Save
            </button>
            <button type="button" onClick={deleteAll} disabled={busy} className={button}>
              Delete everything
            </button>
          </div>
        </>
      )}
      {notice && <p className="text-xs text-emerald-400">{notice}</p>}
      {error && <p className="text-xs text-red-400">{error}</p>}
    </section>
  );
}
