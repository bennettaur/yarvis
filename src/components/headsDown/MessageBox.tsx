import { useState } from "react";
import { type HeadsDownMessage, sendHeadsDownMessage } from "../../lib/headsDown";

/** A message the next pass reads: direction, new work, a standing instruction. */
export default function MessageBox({
  messages = [],
  placeholder = "e.g. When Alex asks if the billing PR is ready, send him the link",
  onSent,
}: {
  /** Messages sent before, listed under the box. */
  messages?: HeadsDownMessage[];
  placeholder?: string;
  onSent: () => void;
}) {
  const [body, setBody] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const send = async () => {
    if (!body.trim()) return;
    setBusy(true);
    setError(null);
    try {
      await sendHeadsDownMessage(body.trim());
      setBody("");
      onSent();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-2">
      <textarea
        value={body}
        onChange={(e) => setBody(e.target.value)}
        rows={3}
        placeholder={placeholder}
        aria-label="Message for heads-down mode"
        className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
      />
      <div className="flex items-center gap-3">
        <button
          type="button"
          disabled={busy || !body.trim()}
          onClick={() => void send()}
          className="rounded-md bg-indigo-600 px-3 py-1 text-sm font-medium hover:bg-indigo-500 disabled:opacity-50"
        >
          Send
        </button>
        {error && <span className="text-xs text-red-400">{error}</span>}
      </div>
      {messages.length > 0 && (
        <ul className="space-y-1">
          {messages.slice(0, 10).map((m) => (
            <li key={m.id} className="text-xs text-zinc-400">
              <span className="text-zinc-500">
                {new Date(m.createdAt).toLocaleString()} · {m.seenAt ? "read" : "not read yet"}
              </span>
              <p className="whitespace-pre-wrap text-zinc-300">{m.body}</p>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
