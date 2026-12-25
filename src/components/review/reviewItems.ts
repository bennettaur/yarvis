import { draftsByLine, inlineDrafts, type ReviewDraft } from "../../lib/reviewWorkspaces/drafts";

/**
 * What the review shortcuts step through and press. They work on the page
 * itself: an item is marked `data-review-item` (a draft's id, or "finding" on
 * a report item) and the buttons a key may press `data-review-control`, so a
 * key does only what a button on screen would.
 * Nothing that posts or submits may carry `data-review-control`.
 */
export type ReviewControl = "accept" | "drop" | "edit" | "viewed-next";

/** The item holding the keyboard focus, if any. */
export function focusedItem(): HTMLElement | null {
  return document.activeElement?.closest<HTMLElement>("[data-review-item]") ?? null;
}

export function pressControl(scope: Element | null, control: ReviewControl): void {
  scope?.querySelector<HTMLElement>(`[data-review-control="${control}"]`)?.click();
}

/** The drafts shown in the PR's diffs, in the order the files are listed, then by line. */
export function draftsInFileOrder(
  drafts: readonly ReviewDraft[],
  paths: readonly string[],
  headSha: string | null,
): ReviewDraft[] {
  return paths.flatMap((path) =>
    draftsByLine(inlineDrafts(drafts, path, headSha)).flatMap(([, onLine]) => onLine),
  );
}

/** The draft last stepped to, and the order at that time, which places it once it is dropped. */
export interface DraftCursor {
  id: string;
  path: string;
  order: readonly string[];
}

/**
 * The draft after (1) or before (-1) the cursor, wrapping round. With no
 * cursor it starts at the file on screen, or the PR's first or last draft.
 */
export function stepDraft(
  drafts: readonly ReviewDraft[],
  cursor: DraftCursor | null,
  paths: readonly string[],
  path: string | null,
  dir: 1 | -1,
): ReviewDraft | null {
  if (cursor) {
    const { order } = cursor;
    const at = order.indexOf(cursor.id);
    for (let i = 1; at >= 0 && i <= order.length; i++) {
      const id = order[(at + dir * i + order.length) % order.length];
      const draft = drafts.find((d) => d.id === id);
      if (draft) return draft;
    }
  }
  const ordered = dir === 1 ? drafts : [...drafts].reverse();
  const file = path === null ? -1 : paths.indexOf(path);
  const fromFile = (d: ReviewDraft) => (paths.indexOf(d.path) - file) * dir >= 0;
  return (file < 0 ? undefined : ordered.find(fromFile)) ?? ordered[0] ?? null;
}

/** The report items on screen, in reading order, leaving out those folded away. */
const shownFindings = (panel: Element) =>
  [...panel.querySelectorAll<HTMLElement>("[data-review-item]")].filter(
    (item) => !item.closest("details:not([open])"),
  );

/** An item's place among those shown, kept to go on from once it has moved or gone. */
export const findingPlace = (panel: Element, item: HTMLElement) =>
  shownFindings(panel).indexOf(item);

/**
 * The report item after (1) or before (-1) `from`, skipping those folded away.
 * When `from` isn't shown any more, as when a rejection folds it, it goes on
 * from `place`, where `from` was.
 */
export function stepFinding(
  panel: Element,
  from: Element | null,
  dir: 1 | -1,
  place = -1,
): HTMLElement | null {
  const items = shownFindings(panel);
  const at = from ? items.indexOf(from as HTMLElement) : -1;
  if (at >= 0) return items[(at + dir + items.length) % items.length] ?? null;
  if (from && place >= 0 && items.length > 0) {
    const next = dir === 1 ? place : Math.min(place, items.length) - 1;
    return items[(next + items.length) % items.length] ?? null;
  }
  return items[dir === 1 ? 0 : items.length - 1] ?? null;
}

/** A draft's card, or null after opening the row it is folded into. */
export function openDraftCard(panel: Element | null, id: string): HTMLElement | null {
  const card = panel?.querySelector<HTMLElement>(`[data-review-item="${id}"]`);
  if (card) return card;
  panel
    ?.querySelector<HTMLElement>(`[data-review-drafts~="${id}"][aria-expanded="false"]`)
    ?.click();
  return null;
}

/** How long a tab gets to load what a shortcut wants to focus. */
const SHOW_TIMEOUT_MS = 5_000;
/** How often to ask again for a target that is there but hidden. */
const ASK_AGAIN_MS = 500;

/**
 * Focuses what `find` returns and scrolls it into view, trying each frame
 * until it is there: its tab may still be loading, and Monaco keeps a draft
 * hidden until its line has scrolled into view. Gives up once the reader puts
 * the focus somewhere else. Returns a cancel.
 *
 * `askAgain` is called now and then while the target can't take the focus: a
 * diff folds its unchanged lines, and a draft on one, only once it is computed.
 */
export function focusWhenShown(
  find: () => HTMLElement | null,
  askAgain: () => void = () => {},
): () => void {
  const from = document.activeElement;
  const deadline = Date.now() + SHOW_TIMEOUT_MS;
  let frame = 0;
  let asked = Date.now();
  const attempt = () => {
    const active = document.activeElement;
    if (active !== from && active !== document.body) return;
    const target = find();
    target?.focus({ preventScroll: true });
    if (target && document.activeElement === target) {
      // A frame later, once a card that just opened has its full height.
      frame = requestAnimationFrame(() => scrollToItem(target));
    } else if (Date.now() < deadline) {
      if (target && Date.now() - asked >= ASK_AGAIN_MS) {
        asked = Date.now();
        askAgain();
      }
      frame = requestAnimationFrame(attempt);
    }
  };
  attempt();
  return () => cancelAnimationFrame(frame);
}

/** An item with its text, which for a report item is in the element around its buttons. */
const withText = (item: HTMLElement) =>
  (item.dataset.reviewItem === "finding" && item.parentElement) || item;

export function scrollToItem(item: HTMLElement): void {
  withText(item).scrollIntoView({ block: "nearest" });
}

/** Whether any of an item shows in its tab. */
export function inView(item: HTMLElement, panel: Element): boolean {
  const shown = withText(item).getBoundingClientRect();
  const tab = panel.getBoundingClientRect();
  // The Decision bar takes the bottom of the Verification tab.
  const bar = panel.querySelector("[data-review-decision]")?.getBoundingClientRect();
  return shown.bottom >= tab.top && shown.top <= (bar?.top ?? tab.bottom);
}
