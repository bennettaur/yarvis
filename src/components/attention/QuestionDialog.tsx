import { useCallback, useEffect, useRef, useState } from "react";
import type { AttentionItem } from "../../lib/attention";
import { type DisplayError, formatError } from "../../lib/errors";
import {
  type AgentQuestion,
  answerQuestion,
  declineQuestion,
  type QuestionAnswer,
  questionsForItem,
} from "../../lib/questions";
import { useArmed, useFocusOnShow } from "../../lib/useArmed";
import ErrorNotice from "../ErrorNotice";
import LoadingIndicator from "../LoadingIndicator";
import { type Draft, EMPTY_DRAFT, emptyDrafts, isAnswered, QuestionField } from "./QuestionField";

/**
 * Answers a coding agent's `ask_user` questions without leaving the current
 * page. Opened from a `question` row in the attention panel; it loads every
 * question set the row's session has waiting and walks through them in the
 * order they were asked. Each reply goes straight back to the blocked agent.
 */

function toAnswers(drafts: Draft[]): QuestionAnswer[] {
  return drafts.map((d) => ({
    selected: d.selected,
    ...(d.text.trim() ? { text: d.text.trim() } : {}),
  }));
}

export default function QuestionDialog({
  item,
  onClose,
  onDone = onClose,
  onOpenSession,
  armingMs = 0,
}: {
  /** The attention row that was opened; null keeps the dialog closed. */
  item: AttentionItem | null;
  onClose: () => void;
  /** Called instead of `onClose` once a reply leaves nothing waiting. */
  onDone?: () => void;
  /** Jumps to the asking session, for a question that needs more than a reply. */
  onOpenSession: (item: AttentionItem) => void;
  /**
   * How long each question set ignores clicks after it is shown, and the
   * dialog ignores being closed. Set when it opens without a click on it,
   * while the user's input may still be meant for something else.
   */
  armingMs?: number;
}) {
  const [questionSets, setQuestionSets] = useState<AgentQuestion[] | null>(null);
  const [drafts, setDrafts] = useState<Draft[]>([]);
  const [error, setError] = useState<DisplayError | null>(null);
  const [sending, setSending] = useState(false);
  const dialogRef = useRef<HTMLDivElement>(null);
  const canDismiss = useArmed(item?.id ?? null, armingMs);
  useFocusOnShow(dialogRef, armingMs > 0 ? (item?.id ?? null) : null);

  /**
   * Shows what the session has waiting now. Drafts reset only when the set on
   * screen changes, so a failed send keeps what the user typed.
   */
  const shownId = useRef<string | undefined>(undefined);
  const show = useCallback((loaded: AgentQuestion[]) => {
    if (shownId.current !== loaded[0]?.id) {
      shownId.current = loaded[0]?.id;
      setDrafts(loaded[0] ? emptyDrafts(loaded[0].questions) : []);
    }
    setQuestionSets(loaded);
  }, []);

  useEffect(() => {
    if (!item) return;
    let cancelled = false;
    setQuestionSets(null);
    setError(null);
    shownId.current = undefined;
    questionsForItem(item)
      .then((loaded) => {
        if (!cancelled) show(loaded);
      })
      .catch((e) => {
        if (!cancelled) setError(formatError(e));
      });
    return () => {
      cancelled = true;
    };
  }, [item, show]);

  const currentId = questionSets?.[0]?.id ?? null;
  // Nothing counts as shown while closed, so reopening on the same set waits again.
  const questionArmed = useArmed(item ? currentId : null, armingMs);

  useEffect(() => {
    if (!item) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        if (canDismiss) onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [item, onClose, canDismiss]);

  if (!item) return null;

  const current = questionSets?.[0];
  const armed = !current || questionArmed;

  /**
   * Sends the reply, then reloads the session's questions: that picks up a set
   * asked while the dialog was open, and drops one answered elsewhere after a
   * failed send. Finishes once nothing is left.
   */
  const reply = async (send: (id: string) => Promise<void>) => {
    if (!current) return;
    setSending(true);
    setError(null);
    let sent = false;
    try {
      await send(current.id);
      sent = true;
    } catch (e) {
      setError(formatError(e));
    }
    try {
      const remaining = await questionsForItem(item);
      if (sent && remaining.length === 0) {
        onDone();
        return;
      }
      show(remaining);
    } catch (e) {
      if (sent) setError(formatError(e));
    } finally {
      setSending(false);
    }
  };

  const canSend = drafts.length > 0 && drafts.every(isAnswered);

  return (
    <div className="fixed inset-0 z-[60] flex items-center justify-center p-4">
      <button
        type="button"
        aria-label="Close question"
        onClick={onClose}
        disabled={!canDismiss}
        className="absolute inset-0 h-full w-full cursor-default bg-black/50"
      />
      <div
        ref={dialogRef}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-label={`Question from ${item.title}`}
        className="relative flex max-h-[85vh] w-[560px] max-w-full flex-col rounded-lg border border-zinc-800 bg-zinc-900 shadow-2xl outline-none"
      >
        <header className="flex shrink-0 items-start justify-between gap-3 border-b border-zinc-800 px-4 py-3">
          <div className="min-w-0">
            <div className="truncate text-sm font-medium text-zinc-200">{item.title}</div>
            {current && <div className="mt-0.5 text-xs text-zinc-400">{current.context.task}</div>}
          </div>
          <div className="flex shrink-0 items-center gap-2">
            {questionSets && questionSets.length > 1 && (
              <span className="text-[11px] text-zinc-500">{questionSets.length} waiting</span>
            )}
            <button
              type="button"
              onClick={onClose}
              disabled={!canDismiss}
              aria-label="Close"
              className="text-zinc-500 hover:text-zinc-200 disabled:opacity-50"
            >
              ✕
            </button>
          </div>
        </header>

        <div inert={!armed} className="min-h-0 flex-1 space-y-5 overflow-y-auto px-4 py-4">
          {current?.context.reason && (
            <p className="whitespace-pre-wrap text-xs text-zinc-400">{current.context.reason}</p>
          )}
          {error && <ErrorNotice error={error} onDismiss={() => setError(null)} />}
          {current && (
            <p className="rounded-md border border-amber-900/60 bg-amber-950/30 px-3 py-2 text-xs text-amber-200">
              The agent wrote these questions, and your answers go back to it. Don't type passwords,
              tokens or other secrets.
            </p>
          )}
          {!questionSets && !error && <LoadingIndicator className="text-xs text-zinc-500" />}
          {questionSets && !current && (
            <p className="text-xs text-zinc-500">This question has already been answered.</p>
          )}
          {current?.questions.map((question, i) => (
            <QuestionField
              // Questions in a set are fixed once asked, so the index is stable.
              // biome-ignore lint/suspicious/noArrayIndexKey: see above
              key={i}
              index={i}
              question={question}
              draft={drafts[i] ?? EMPTY_DRAFT}
              onChange={(draft) => setDrafts((prev) => prev.map((d, j) => (j === i ? draft : d)))}
            />
          ))}
        </div>

        <footer className="flex shrink-0 items-center justify-between gap-2 border-t border-zinc-800 px-4 py-3">
          <button
            type="button"
            onClick={() => onOpenSession(item)}
            disabled={!canDismiss}
            className="text-xs text-zinc-400 hover:text-zinc-100 disabled:opacity-50"
          >
            Go to session
          </button>
          {current && (
            <div inert={!armed} className="flex items-center gap-2">
              <button
                type="button"
                disabled={sending}
                onClick={() => void reply(declineQuestion)}
                title="Tell the agent you won't answer, so it carries on without you"
                className="rounded-md px-3 py-1.5 text-xs text-zinc-400 hover:text-zinc-100 disabled:opacity-50"
              >
                Skip
              </button>
              <button
                type="button"
                disabled={sending || !canSend}
                onClick={() => void reply((id) => answerQuestion(id, toAnswers(drafts)))}
                className="rounded-md bg-sky-600 px-3 py-1.5 text-xs font-medium text-white hover:bg-sky-500 disabled:opacity-50"
              >
                Send answers
              </button>
            </div>
          )}
        </footer>
      </div>
    </div>
  );
}
