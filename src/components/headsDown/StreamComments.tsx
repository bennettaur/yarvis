import { useLayoutEffect, useState } from "react";
import {
  addStreamComment,
  deleteStreamComment,
  type HeadsDownMessage,
  type ListedWorkStream,
} from "../../lib/headsDown";

/** Where a comment stands: read by a pass, or what it is still waiting for. */
function readState(comment: HeadsDownMessage, paused: boolean): string {
  if (comment.seenAt) return "read";
  return paused ? "waits until you resume this" : "not read yet";
}

/** What the user told heads-down mode about one work stream, and a box to add to it. */
export default function StreamComments({
  stream,
  armed,
  onChanged,
  onDetail,
  onDraft,
}: {
  stream: ListedWorkStream;
  armed: boolean;
  onChanged: () => void;
  /** Told what resizes this card beyond the stream itself: the open comment box, or an error. */
  onDetail: (id: string, detail: string | null) => void;
  /** Told whether a comment is typed but not sent, for a host that can close the box. */
  onDraft?: (typed: boolean) => void;
}) {
  const [writing, setWriting] = useState(false);
  const [body, setBody] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const disabled = busy || !armed;

  const detail = writing || error ? JSON.stringify([writing, error]) : null;
  useLayoutEffect(() => onDetail(`comment:${stream.id}`, detail), [onDetail, stream.id, detail]);

  const typed = body.trim() !== "";
  useLayoutEffect(() => {
    onDraft?.(typed);
    return () => onDraft?.(false);
  }, [onDraft, typed]);

  const runWrite = async (write: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await write();
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const close = () => {
    setWriting(false);
    setBody("");
    setError(null);
  };
  const send = () =>
    runWrite(async () => {
      await addStreamComment(stream.id, body.trim());
      close();
    });

  return (
    <div className="mt-2 space-y-1 text-xs">
      {stream.comments.length > 0 && (
        <ul className="space-y-1" aria-label={`Comments on ${stream.title}`}>
          {stream.comments.map((comment) => (
            <li key={comment.id} className="border-l-2 border-zinc-700 pl-2">
              <span className="text-zinc-500">
                {new Date(comment.createdAt).toLocaleString()} ·{" "}
                {readState(comment, stream.pausedAt !== null)}
              </span>
              {!comment.seenAt && (
                <button
                  type="button"
                  disabled={disabled}
                  onClick={() => void runWrite(() => deleteStreamComment(comment.id))}
                  aria-label={`Delete comment: ${comment.body}`}
                  className="ml-2 text-zinc-500 hover:text-zinc-200 disabled:opacity-50"
                >
                  Delete
                </button>
              )}
              <p className="whitespace-pre-wrap text-zinc-300">{comment.body}</p>
            </li>
          ))}
        </ul>
      )}
      {writing ? (
        <form
          className="space-y-1"
          onSubmit={(e) => {
            e.preventDefault();
            if (!disabled && body.trim()) void send();
          }}
        >
          <textarea
            value={body}
            onChange={(e) => setBody(e.target.value)}
            rows={2}
            placeholder="e.g. Ask Sam to review this one"
            aria-label={`Comment on ${stream.title}`}
            className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
          />
          <div className="flex gap-2">
            <button
              type="submit"
              disabled={disabled || !body.trim()}
              className="rounded-md bg-indigo-600 px-2 py-1 font-medium hover:bg-indigo-500 disabled:opacity-50"
            >
              Send comment
            </button>
            <button
              type="button"
              onClick={close}
              className="text-zinc-500 hover:text-zinc-200 disabled:opacity-50"
              disabled={busy}
            >
              Cancel
            </button>
          </div>
        </form>
      ) : (
        <button
          type="button"
          onClick={() => setWriting(true)}
          aria-label={`Add a comment on ${stream.title}`}
          className="text-zinc-500 hover:text-zinc-200"
        >
          Add a comment
        </button>
      )}
      {error && <p className="text-red-400">{error}</p>}
    </div>
  );
}
