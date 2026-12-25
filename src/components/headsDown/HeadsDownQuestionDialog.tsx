import { useCallback, useEffect, useRef, useState } from "react";
import { type AttentionItem, headsDownQuestionId } from "../../lib/attention";
import {
  HEADS_DOWN_CACHE_PREFIX,
  type HeadsDownQuestion,
  listOpenQuestions,
} from "../../lib/headsDown";
import { CARD_ARMING_MS } from "../../lib/headsDownArming";
import { invalidatePrefix } from "../../lib/resourceCache";
import { useArmed } from "../../lib/useArmed";
import { useWorkspaceNames } from "../../lib/workspaceMentions";
import AnswerDialogFrame from "../attention/AnswerDialogFrame";
import LoadingIndicator from "../LoadingIndicator";
import QuestionCard, { type AllowError } from "./QuestionCard";

/** What a load came back with. `stale` means a newer load, or closing the dialog, replaced it. */
type LoadResult = { ok: true; questions: HeadsDownQuestion[] } | { ok: false; stale: boolean };

/**
 * Answers heads-down mode's questions and approvals without leaving the
 * current page. Opened from a heads-down item in the attention panel. It starts
 * with that item's question, walks through every other open one, and closes
 * once none are left.
 */
export default function HeadsDownQuestionDialog({
  item,
  onClose,
  onOpenPage,
  armingMs,
  embedded = false,
  onSending,
}: {
  /** The attention row that was opened; null keeps the dialog closed. */
  item: AttentionItem | null;
  onClose: () => void;
  /** Opens the Heads down page, for a question that needs more context. */
  onOpenPage: () => void;
  /**
   * How long each question ignores clicks after it is shown or its card
   * changes. The dialog also ignores being closed for this long after it
   * opens. Set when it opens without a click on it; otherwise only the answers wait, briefly, and closing works at once.
   */
  armingMs?: number;
  /**
   * Shown as a card on a page that holds several, rather than as a modal. It
   * covers only the item's own question, since the others have their own cards.
   */
  embedded?: boolean;
  /**
   * Told true as an answer is sent and false once it is delivered, so a card
   * can stay up to say that one wasn't.
   */
  onSending?: (sending: boolean) => void;
}) {
  const [questions, setQuestions] = useState<HeadsDownQuestion[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  // Why an allowed tool still asks. Its question is gone by then, so the dialog says it.
  const [allowError, setAllowError] = useState<AllowError | null>(null);
  // While the list reloads after an answer, the answered card is still on screen.
  const [reloading, setReloading] = useState(false);
  const [cardDetail, setCardDetail] = useState<string | null>(null);
  const noteCardDetail = useCallback((_id: string, detail: string) => setCardDetail(detail), []);
  const firstId = item ? headsDownQuestionId(item) : null;
  // Only the newest load may land, and none after the dialog closes or moves to another item.
  const loadSeq = useRef(0);

  const load = useCallback(async (): Promise<LoadResult> => {
    const seq = ++loadSeq.current;
    try {
      const open = await listOpenQuestions();
      if (seq !== loadSeq.current) return { ok: false, stale: true };
      // The one the user clicked goes first; the rest go oldest first.
      const oldestFirst = [...open].sort((a, b) => a.createdAt.localeCompare(b.createdAt));
      const ordered = [
        ...oldestFirst.filter((q) => q.id === firstId),
        ...oldestFirst.filter((q) => q.id !== firstId && !embedded),
      ];
      setQuestions(ordered);
      setError(null);
      return { ok: true, questions: ordered };
    } catch (e) {
      if (seq !== loadSeq.current) return { ok: false, stale: true };
      setError(e instanceof Error ? e.message : String(e));
      return { ok: false, stale: false };
    }
  }, [firstId, embedded]);

  useEffect(() => {
    setQuestions(null);
    setError(null);
    setAllowError(null);
    setReloading(false);
    if (item) void load();
    return () => {
      loadSeq.current++;
    };
  }, [item, load]);

  const currentId = questions?.[0]?.id ?? null;
  const questionArmed = useArmed(currentId, armingMs ?? CARD_ARMING_MS);
  const workspaceNames = useWorkspaceNames();
  // Not only its id: a card whose words or place change waits again too. Its
  // buttons wait on this rather than the whole card, which would drop the
  // focus from an answer being typed.
  const contentArmed = useArmed(
    currentId &&
      JSON.stringify([questions?.[0], error, allowError, cardDetail, [...workspaceNames]]),
    armingMs ?? CARD_ARMING_MS,
  );
  const canDismiss = useArmed(item?.id ?? null, armingMs ?? 0);

  // A card with nothing left to answer only takes up room.
  const nothingWaiting = questions?.length === 0 && !error && !allowError;
  useEffect(() => {
    if (embedded && nothingWaiting) onClose();
  }, [embedded, nothingWaiting, onClose]);

  if (!item) return null;

  const current = questions?.[0];
  const armed = questionArmed && !reloading;

  const close = () => {
    // Held until the user has seen why the tool still asks.
    if (allowError) onSending?.(false);
    onClose();
  };

  const showNextQuestion = async (allowError: AllowError | null) => {
    setReloading(true);
    setAllowError(allowError);
    invalidatePrefix(HEADS_DOWN_CACHE_PREFIX);
    const result = await load();
    if (!result.ok && result.stale) return;
    setReloading(false);
    if (!result.ok) {
      // The reload failed: at least stop offering the question just answered.
      setQuestions((prev) => prev?.slice(1) ?? null);
      return;
    }
    if (result.questions.length === 0 && !allowError) onClose();
  };

  return (
    <AnswerDialogFrame
      label={item.title}
      closeLabel="Close heads-down question"
      onClose={close}
      canDismiss={canDismiss}
      focusKey={armingMs ? item.id : null}
      embedded={embedded}
      panelClass="w-[560px] border-zinc-800"
    >
      <header className="flex shrink-0 items-start justify-between gap-3 border-b border-zinc-800 px-4 py-3">
        <div className="truncate text-sm font-medium text-zinc-200">Heads down</div>
        <div className="flex shrink-0 items-center gap-2">
          {questions && questions.length > 1 && (
            <span className="text-[11px] text-zinc-500">{questions.length} waiting</span>
          )}
          <button
            type="button"
            onClick={close}
            disabled={!canDismiss}
            aria-label="Close"
            className="text-zinc-500 hover:text-zinc-200 disabled:opacity-50"
          >
            ✕
          </button>
        </div>
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-4">
        {error && (
          <p role="alert" className="mb-3 text-xs text-red-400">
            {error}
          </p>
        )}
        {allowError && (
          <p role="alert" className="mb-3 text-xs text-red-400">
            {allowError.message}
          </p>
        )}
        {!questions && !error && <LoadingIndicator className="text-xs text-zinc-500" />}
        {questions && !current && (
          <p className="text-xs text-zinc-500">Heads-down mode isn't waiting on you any more.</p>
        )}
        {current && (
          // Inert until armed, so a click aimed at the last prompt can't answer this one.
          <div data-testid="heads-down-card" inert={!armed} aria-busy={!armed}>
            <QuestionCard
              // A fresh card per question, so a typed answer never carries over.
              key={current.id}
              question={current}
              armed={contentArmed}
              onSending={() => onSending?.(true)}
              onAnswered={(allowError) => {
                if (!allowError) onSending?.(false);
                void showNextQuestion(allowError);
              }}
              onDetail={noteCardDetail}
            />
          </div>
        )}
      </div>

      <footer className="flex shrink-0 items-center border-t border-zinc-800 px-4 py-3">
        <button
          type="button"
          onClick={onOpenPage}
          disabled={!canDismiss}
          className="text-xs text-zinc-400 hover:text-zinc-100 disabled:opacity-50"
        >
          Open Heads down
        </button>
      </footer>
    </AnswerDialogFrame>
  );
}
