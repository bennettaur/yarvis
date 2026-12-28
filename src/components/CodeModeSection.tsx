import { useEffect, useState } from "react";
import { getSettings, setCodeMode } from "../lib/settings";

/** The experimental switch for `run_code`. The server refuses to turn it on while Monty is missing. */
export default function CodeModeSection() {
  const [enabled, setEnabled] = useState<boolean | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    getSettings()
      .then((s) => setEnabled(s.codeMode === true))
      .catch((e) => setError(e instanceof Error ? e.message : String(e)));
  }, []);

  const toggle = async () => {
    setSaving(true);
    setError(null);
    try {
      setEnabled((await setCodeMode(!enabled)).codeMode === true);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
      <h2 className="mb-3 text-sm font-medium uppercase tracking-wide text-zinc-500">Code mode</h2>
      {error && <p className="mb-3 text-sm text-red-400">{error}</p>}
      <label className="flex items-center gap-2 text-sm text-zinc-300">
        <input
          type="checkbox"
          checked={enabled === true}
          disabled={enabled === null || saving}
          onChange={() => void toggle()}
        />
        Let the assistant run short programs (experimental)
      </label>
      <p className="mt-2 text-xs text-zinc-500">
        In a chat you type, the assistant can write a small Python program that reads your tasks,
        todos, projects and similar lists, and get back only the answer. The program runs in a
        sandbox with no files and no network. It works only when the server runs on a Mac, and it
        needs Monty 1.7.0. To install it, run{" "}
        <code>uv tool install pydantic-monty-runtime==1.7.0</code> on that Mac.
      </p>
    </section>
  );
}
