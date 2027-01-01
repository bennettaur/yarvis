import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { AttentionItem, AttentionNavTarget } from "../../lib/attention";
import { markAttention, useAttentionItems } from "../../lib/attentionStore";
import { type MergeRisk, mergeAnnouncementOf, mergeReviewOf } from "../../lib/headsDown";
import { AUTO_OPEN_ARMING_MS, useArmed, useFocusOnShow } from "../../lib/useArmed";
import MergeReviewDialog from "./MergeReviewDialog";

const RISK_STYLE: Record<MergeRisk, string> = {
  high: "border-red-500/60 bg-red-500/15 text-red-200",
  medium: "border-amber-500/60 bg-amber-500/15 text-amber-200",
  low: "border-emerald-500/60 bg-emerald-500/15 text-emerald-200",
  unknown: "border-zinc-500/60 bg-zinc-500/15 text-zinc-200",
};

/** The pass's own judgment, so the badge says whose it is. */
const RISK_LABEL: Record<MergeRisk, string> = {
  high: "Heads down rates it high risk",
  medium: "Heads down rates it medium risk",
  low: "Heads down rates it low risk",
  unknown: "Risk not assessed",
};

/**
 * Pops up over any page when heads-down mode merges a PR, or sends a
 * workspace's session an instruction that mentions merging, which may not ask
 * for one. Neither waits on the user; this makes sure they notice it. Dismissing it clears the
 * attention item behind it. The newest merge shows first.
 *
 * A merge held back for open review feedback shows ahead of those, since it
 * waits on the user's answer (`MergeReviewDialog`).
 */
export default function MergeAlert({
  onOpen,
  onNavigate,
  armingMs,
}: {
  /** Opens a merge announcement's PR. */
  onOpen: (item: AttentionItem) => void;
  /** Goes to a held merge's PR once the user has answered it. */
  onNavigate: (target: AttentionNavTarget, title: string) => void;
  /** How long the alert, or a held merge's question, ignores input after it pops up. */
  armingMs?: number;
}) {
  const items = useAttentionItems();
  // Held merges put away with Later or Escape this session; they still wait under Needs you.
  const [deferred, setDeferred] = useState<ReadonlySet<string>>(new Set());
  const reviews = useMemo(
    () =>
      items.flatMap((item) => {
        const review = deferred.has(item.id) ? null : mergeReviewOf(item);
        return review ? [{ item, review }] : [];
      }),
    [items, deferred],
  );
  const currentReview = reviews[0];
  const deferReview = useCallback(() => {
    const id = currentReview?.item.id;
    if (id) setDeferred((prev) => new Set(prev).add(id));
  }, [currentReview?.item.id]);
  const merges = useMemo(
    () =>
      items.flatMap((item) => {
        const merge = mergeAnnouncementOf(item);
        return merge ? [{ item, merge }] : [];
      }),
    [items],
  );
  const current = merges[0];
  const currentId = current?.item.id;
  const dialogRef = useRef<HTMLDivElement>(null);

  // While a review is up, it owns focus and Escape.
  const announcementId = currentReview ? undefined : currentId;
  // It pops up over whatever the user is doing, so a keypress or click already
  // on its way mustn't dismiss it before it's been seen.
  // Keyed on all it shows, so one that changes under the pointer waits again.
  const announcementShown =
    announcementId && current
      ? JSON.stringify([announcementId, current.merge, current.item.navTarget, merges.length])
      : null;
  const armed = useArmed(announcementShown, armingMs ?? AUTO_OPEN_ARMING_MS);
  // Keyed on the id, so an unrelated bell update doesn't move focus.
  useFocusOnShow(dialogRef, announcementId ?? null);

  useEffect(() => {
    if (!announcementId) return;
    // Captured and stopped here, so Escape doesn't also close a dialog underneath.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopImmediatePropagation();
      if (armed) void markAttention(announcementId, "dismissed");
    };
    window.addEventListener("keydown", onKey, { capture: true });
    return () => window.removeEventListener("keydown", onKey, { capture: true });
  }, [announcementId, armed]);

  if (currentReview) {
    return (
      <MergeReviewDialog
        key={currentReview.item.id}
        item={currentReview.item}
        review={currentReview.review}
        more={reviews.length - 1}
        onNavigate={onNavigate}
        onDefer={deferReview}
        armingMs={armingMs}
      />
    );
  }
  if (!current) return null;
  const { item, merge } = current;
  const label =
    merge.number === null
      ? "A workspace's session"
      : merge.repo
        ? `${merge.repo}#${merge.number}`
        : `#${merge.number}`;
  const heading =
    merge.number === null
      ? "Heads down is sending an instruction that mentions merging"
      : "Heads down is merging a PR";

  return (
    <div className="fixed inset-0 z-[60] flex items-center justify-center p-4">
      <div className="absolute inset-0 bg-black/60" />
      <div
        ref={dialogRef}
        tabIndex={-1}
        role="alertdialog"
        aria-modal="true"
        aria-label={merge.number === null ? heading : `Heads down is merging ${label}`}
        className="relative flex max-h-[85vh] w-[520px] max-w-full flex-col rounded-lg border-2 border-amber-500/70 bg-zinc-900 shadow-2xl outline-none"
      >
        <div className="space-y-3 overflow-y-auto px-5 py-4">
          <div className="flex items-start justify-between gap-3">
            <div className="min-w-0">
              <div className="text-xs font-semibold uppercase tracking-wide text-amber-300">
                {heading}
              </div>
              <div className="mt-1 text-lg font-semibold text-zinc-100">{label}</div>
              {merge.title && (
                <div className="text-sm text-zinc-300">
                  <span className="text-zinc-500">PR title: </span>
                  {merge.title}
                </div>
              )}
            </div>
            <span
              className={`shrink-0 rounded-full border px-2 py-0.5 text-xs font-medium ${RISK_STYLE[merge.risk]}`}
            >
              {RISK_LABEL[merge.risk]}
            </span>
          </div>
          <p className="whitespace-pre-wrap text-sm text-zinc-300 [overflow-wrap:anywhere]">
            {merge.why}
          </p>
          {merges.length > 1 && (
            <p className="text-xs text-zinc-500">
              {merges.length - 1} more alert{merges.length > 2 ? "s" : ""} to look at.
            </p>
          )}
        </div>
        <footer className="flex items-center justify-end gap-2 border-t border-zinc-800 px-5 py-3">
          <button
            type="button"
            onClick={() => onOpen(item)}
            disabled={!armed}
            className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
          >
            {item.navTarget?.type === "pr"
              ? "Open PR"
              : item.navTarget?.type === "workspace"
                ? "Open workspace"
                : "Open Heads down"}
          </button>
          <button
            type="button"
            onClick={() => void markAttention(item.id, "dismissed")}
            disabled={!armed}
            className="rounded-md bg-amber-600 px-3 py-1.5 text-sm font-medium text-white hover:bg-amber-500 disabled:opacity-50"
          >
            Got it
          </button>
        </footer>
      </div>
    </div>
  );
}
