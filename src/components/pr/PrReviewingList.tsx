import { useMemo } from "react";
import { filterPrs } from "../../lib/pr/pageNav";
import type { PrInvolvement, PrSummary, ReviewingList } from "../../lib/pr/types";
import PrGroupedList, { type PrListProps, type PrRowNote } from "./PrGroupedList";

/**
 * Reviews the user has started: PRs they've opened in yarvis, commented on, or
 * reviewed on GitHub. Split so the work still owed is what they see, and the
 * finished half — merged, closed, or approved by them — starts collapsed.
 */

/** Explains why a PR counts as done, or what the user last said on it. */
function involvementNote(item: PrInvolvement): string | null {
  if (item.merged) return "merged";
  if (item.summary.state === "closed") return "closed";
  const last = item.myReviewStates[item.myReviewStates.length - 1];
  if (last === "approved") return "you approved";
  if (last === "changes_requested") return "you requested changes";
  if (last === "commented") return "you commented";
  return null;
}

/** Indexes notes by PR url so the grouped list can annotate rows by summary. */
function noteLookup(items: PrInvolvement[]): PrRowNote {
  const byUrl = new Map(items.map((item) => [item.summary.url, involvementNote(item)]));
  return (pr: PrSummary) => byUrl.get(pr.url) ?? null;
}

/** The PRs one half lists once the page's filter is applied. */
export const filteredInvolvements = (items: PrInvolvement[], filter: string): PrSummary[] =>
  filterPrs(
    items.map((item) => item.summary),
    filter,
  );

/** Which halves are unfolded. Held by the host, whose arrow keys skip a folded one. */
export interface ReviewingOpen {
  inProgress: boolean;
  complete: boolean;
}

function Half({
  title,
  items,
  filter,
  open,
  onOpenChange,
  listProps,
}: {
  title: string;
  items: PrInvolvement[];
  filter: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  listProps: PrListProps;
}) {
  const summaries = useMemo(() => filteredInvolvements(items, filter), [items, filter]);
  const note = useMemo(() => noteLookup(items), [items]);
  return (
    <details open={open} onToggle={(e) => onOpenChange(e.currentTarget.open)} className="group">
      <summary className="mb-3 flex cursor-pointer items-center gap-2 text-sm font-medium uppercase tracking-wide text-zinc-500">
        <span className="text-zinc-600 transition-transform group-open:rotate-90">▶</span>
        {title}
        <span className="font-normal text-zinc-600">({items.length})</span>
      </summary>
      <PrGroupedList prs={summaries} note={note} {...listProps} />
    </details>
  );
}

export default function PrReviewingList({
  list,
  filter,
  open,
  onOpenChange,
  listProps,
}: {
  list: ReviewingList;
  /** The page's filter box; see `filterPrs`. */
  filter: string;
  open: ReviewingOpen;
  onOpenChange: (change: Partial<ReviewingOpen>) => void;
  listProps: PrListProps;
}) {
  return (
    <div className="space-y-5">
      <Half
        title="In progress"
        items={list.inProgress}
        filter={filter}
        open={open.inProgress}
        onOpenChange={(inProgress) => onOpenChange({ inProgress })}
        listProps={listProps}
      />
      <Half
        title="Complete"
        items={list.complete}
        filter={filter}
        open={open.complete}
        onOpenChange={(complete) => onOpenChange({ complete })}
        listProps={listProps}
      />
    </div>
  );
}
