import { useCallback, useEffect, useState } from "react";
import { type AttentionItem, hasAnswerDialog, headsDownQuestionId } from "../../lib/attention";
import {
  getViewedScope,
  isInView,
  shouldAutoOpen,
  useViewedScope,
  type ViewedScope,
} from "../../lib/attentionScope";
import {
  getAttentionSnapshot,
  markAttention,
  onAttentionArrived,
  useAttentionItems,
} from "../../lib/attentionStore";
import { mergeAnnouncementOf } from "../../lib/headsDown";
import { AUTO_OPEN_ARMING_MS, useArmed } from "../../lib/useArmed";
import { KIND_DOT, KIND_HINT } from "./attentionKinds";

/** Long enough to read a short note and reach for its button. */
const TOAST_MS = 10_000;

/** More than this would cover the page; the rest wait in the attention bar. */
const MAX_TOASTS = 3;

/**
 * Whether a new item gets a toast. Heads-down approvals and merges have their
 * own pop-ups, an answer dialog may open by itself, and an item the user is
 * already looking at is about to be marked read.
 */
export function wantsToast(scope: ViewedScope, item: AttentionItem): boolean {
  if (item.kind === "permission" && headsDownQuestionId(item)) return false;
  if (mergeAnnouncementOf(item)) return false;
  if (shouldAutoOpen(scope, item)) return false;
  return !isInView(scope, item) || hasAnswerDialog(item);
}

/**
 * Shows each new attention item for a short time while the attention bar is
 * collapsed. A toast that times out or is hidden leaves its item pending in the
 * bar, and one whose item is dealt with elsewhere goes away.
 */
export default function AttentionToasts({
  barOpen,
  onOpen,
  durationMs = TOAST_MS,
  armingMs = AUTO_OPEN_ARMING_MS,
}: {
  /** The open bar already shows new items, so no toasts appear. */
  barOpen: boolean;
  onOpen: (item: AttentionItem) => void;
  durationMs?: number;
  /** How long a toast ignores clicks after it appears. */
  armingMs?: number;
}) {
  const items = useAttentionItems();
  const [ids, setIds] = useState<string[]>([]);

  useEffect(() => {
    if (barOpen) {
      setIds([]);
      return;
    }
    return onAttentionArrived((item) => {
      if (!wantsToast(getViewedScope(), item)) return;
      const pending = new Set(getAttentionSnapshot().map((i) => i.id));
      setIds((prev) => [...prev.filter((id) => pending.has(id)), item.id].slice(-MAX_TOASTS));
    });
  }, [barOpen]);

  // Stable, so a re-render doesn't restart a toast's countdown.
  const hide = useCallback(
    (id: string) => setIds((prev) => prev.filter((other) => other !== id)),
    [],
  );
  const shown = barOpen
    ? []
    : ids
        .map((id) => items.find((item) => item.id === id))
        .filter((item): item is AttentionItem => item !== undefined);

  // The live region stays mounted while empty: screen readers only announce
  // what is added to a region they already know about.
  return (
    <div role="status" className="flex flex-col gap-2">
      {shown.map((item) => (
        <Toast
          key={item.id}
          item={item}
          durationMs={durationMs}
          armingMs={armingMs}
          onHide={hide}
          onOpen={() => {
            hide(item.id);
            onOpen(item);
          }}
        />
      ))}
    </div>
  );
}

function Toast({
  item,
  durationMs,
  armingMs,
  onHide,
  onOpen,
}: {
  item: AttentionItem;
  durationMs: number;
  armingMs: number;
  onHide: (id: string) => void;
  onOpen: () => void;
}) {
  const { focused } = useViewedScope();
  const [held, setHeld] = useState(false);
  const armed = useArmed(item.id, armingMs);

  // The countdown only runs while the user could be reading: not with the
  // window in the background, nor with the pointer or keyboard on the toast.
  const counting = focused && !held;
  useEffect(() => {
    if (!counting) return;
    const timer = setTimeout(() => onHide(item.id), durationMs);
    return () => clearTimeout(timer);
  }, [counting, durationMs, item.id, onHide]);

  const whenArmed = (action: () => void) => () => {
    if (armed) action();
  };

  return (
    <section
      aria-label={item.title}
      onMouseEnter={() => setHeld(true)}
      onMouseLeave={() => setHeld(false)}
      onFocus={() => setHeld(true)}
      onBlur={() => setHeld(false)}
      className="flex items-start gap-3 rounded-xl border border-zinc-700 bg-zinc-900 px-3 py-2 text-sm shadow-lg"
    >
      <span
        title={KIND_HINT[item.kind]}
        className={`mt-1.5 h-2 w-2 shrink-0 rounded-full ${KIND_DOT[item.kind]}`}
      />
      <button type="button" onClick={whenArmed(onOpen)} className="min-w-0 flex-1 text-left">
        <span className="block truncate text-zinc-100">{item.title}</span>
        {item.body && (
          <span className="line-clamp-3 whitespace-pre-wrap break-words text-xs text-zinc-400">
            {item.body}
          </span>
        )}
      </button>
      {item.kind === "message" && (
        <button
          type="button"
          onClick={whenArmed(() => void markAttention(item.id, "read"))}
          className="shrink-0 rounded px-1 text-xs text-zinc-400 hover:text-zinc-100"
        >
          Mark read
        </button>
      )}
      <button
        type="button"
        aria-label="Hide notification"
        title="Hide; it stays in the attention bar"
        onClick={whenArmed(() => onHide(item.id))}
        className="shrink-0 rounded px-1 text-zinc-500 hover:text-zinc-200"
      >
        ✕
      </button>
    </section>
  );
}
