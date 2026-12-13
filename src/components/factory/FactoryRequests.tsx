import { useEffect, useState } from "react";
import {
  answerFactoryRequest,
  FACTORY_CACHE_KEYS,
  type FactoryRequest,
  listFactoryRequests,
} from "../../lib/factory";
import { useCachedResource } from "../../lib/resourceCache";

const NO_REQUESTS: FactoryRequest[] = [];

/** Builders ask in the background, so the list re-reads on its own. */
const POLL_MS = 10_000;

function errorText(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

function RequestCard({
  request,
  onAnswered,
}: {
  request: FactoryRequest;
  onAnswered: () => Promise<unknown>;
}) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const isQuestion = request.kind === "question";

  const send = async (choice?: string) => {
    setBusy(true);
    setError(null);
    try {
      const answer = text.trim();
      await answerFactoryRequest(request.id, {
        ...(choice ? { choice } : {}),
        ...(answer ? { answer } : {}),
      });
      setText("");
      await onAnswered();
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <li className="space-y-2 rounded-xl border border-amber-900/60 bg-amber-950/20 px-4 py-3">
      <p className="text-sm font-medium text-zinc-100">{request.title}</p>
      <p className="text-xs text-zinc-500">{request.sourceTitle}</p>
      {request.body ? (
        <div className="space-y-1">
          {request.bodySource === "builder" ? (
            <p className="text-xs text-zinc-500">
              {isQuestion ? "The builder asks:" : "The builder says:"}
            </p>
          ) : null}
          <p className="whitespace-pre-wrap text-sm text-zinc-300">{request.body}</p>
        </div>
      ) : null}
      {request.options.length > 0 ? (
        <div className="flex flex-wrap gap-2">
          {request.options.map((option) => (
            <button
              key={option.label}
              type="button"
              disabled={busy}
              className={`rounded-lg border px-2 py-1 text-xs disabled:opacity-50 ${
                option.recommended
                  ? "border-indigo-700 text-indigo-200 hover:border-indigo-500"
                  : "border-zinc-700 text-zinc-300 hover:border-zinc-500"
              }`}
              onClick={() => void send(option.label)}
            >
              {option.label}
              {option.recommended ? " (recommended)" : ""}
            </button>
          ))}
        </div>
      ) : null}
      <form
        className="flex gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          // An escalation is answered by picking an option; Enter in its note
          // field would send a note with no choice, which the server refuses.
          if (isQuestion && text.trim()) void send();
        }}
      >
        <input
          aria-label={isQuestion ? "Your answer" : "A note for the builder"}
          className="min-w-0 flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-sm text-zinc-100"
          placeholder={
            isQuestion ? "Write your own answer" : "Optional note, sent with your choice"
          }
          value={text}
          onChange={(e) => setText(e.target.value)}
        />
        {isQuestion ? (
          <button
            type="submit"
            className="rounded-lg bg-indigo-600 px-3 py-1.5 text-sm text-white hover:bg-indigo-500 disabled:opacity-50"
            disabled={busy || !text.trim()}
          >
            Send
          </button>
        ) : null}
      </form>
      {error ? <p className="text-xs text-red-400">{error}</p> : null}
    </li>
  );
}

/**
 * What the factory is waiting on the user for: a builder's question, or an
 * escalation. The title is the app's; a body the builder wrote is labelled as
 * the builder's words.
 */
export default function FactoryRequests({ onAnswered }: { onAnswered: () => Promise<unknown> }) {
  const res = useCachedResource<FactoryRequest[]>(FACTORY_CACHE_KEYS.requests, listFactoryRequests);
  const requests = res.data ?? NO_REQUESTS;
  const { refresh } = res;
  useEffect(() => {
    const timer = setInterval(() => void refresh(), POLL_MS);
    return () => clearInterval(timer);
  }, [refresh]);
  if (requests.length === 0) {
    return res.error ? <p className="text-sm text-red-400">{res.error}</p> : null;
  }
  const answered = async () => {
    await Promise.all([refresh(), onAnswered()]);
  };
  return (
    <section className="space-y-2">
      <h2 className="text-sm font-semibold text-zinc-200">Waiting on you ({requests.length})</h2>
      <ul className="space-y-2">
        {requests.map((request) => (
          <RequestCard key={request.id} request={request} onAnswered={answered} />
        ))}
      </ul>
    </section>
  );
}
