import { useState } from "react";
import { createQuickTask } from "../../lib/headsDown";

const FIELD =
  "block w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm text-zinc-100";

/** A condition to be told about once, saved the way Omni Chat saves one. */
export default function WatchForm({
  onCreated,
  onCancel,
}: {
  onCreated: () => void;
  onCancel: () => void;
}) {
  const [title, setTitle] = useState("");
  const [condition, setCondition] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      await createQuickTask({
        kind: "watch",
        title: title.trim(),
        focus: condition.trim(),
        priority: "medium",
        links: [],
      });
      onCreated();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
    }
  };

  return (
    <form
      className="space-y-3"
      onSubmit={(e) => {
        e.preventDefault();
        void submit();
      }}
    >
      <label className="block space-y-1 text-xs text-zinc-400">
        Name
        <input
          value={title}
          onChange={(e) => setTitle(e.target.value)}
          placeholder="Release 2.4 is out"
          className={FIELD}
        />
      </label>
      <label className="block space-y-1 text-xs text-zinc-400">
        Tell me when
        <textarea
          value={condition}
          onChange={(e) => setCondition(e.target.value)}
          rows={3}
          placeholder="acme/web has a published release tagged v2.4.0"
          className={FIELD}
        />
      </label>
      <p className="text-xs text-zinc-500">
        Heads down checks it every hour for 7 days. For another pace, ask the assistant in a chat.
      </p>
      <div className="flex items-center gap-3">
        <button
          type="submit"
          disabled={busy || !title.trim() || !condition.trim()}
          className="rounded-md bg-indigo-600 px-3 py-1.5 text-sm font-medium hover:bg-indigo-500 disabled:opacity-50"
        >
          Start watching
        </button>
        <button
          type="button"
          onClick={onCancel}
          className="text-sm text-zinc-400 hover:text-zinc-200"
        >
          Cancel
        </button>
        {error && <span className="text-xs text-red-400">{error}</span>}
      </div>
    </form>
  );
}
