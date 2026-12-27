import { refDomKey } from "../../lib/pr/ref";
import type { PrRef } from "../../lib/pr/types";

export type { PrRef } from "../../lib/pr/types";

/**
 * Stable DOM id for one file's diff, so a `PrFileList` item can find the
 * matching `PrFileDiffs` entry — even when the two are separate components in
 * an Omni layout. The ref key keeps ids unique when several PRs share a page.
 *
 * Keyed by path rather than by position: the two components build their own
 * lists, so a positional id only lines up for as long as both happen to order
 * files identically, and a refetch that adds a file would repoint every id
 * after it.
 *
 * Both readers resolve these with `getElementById`, which takes the string
 * literally, so the `/` and `.` in a path are fine — and so is the whitespace
 * in a path like `docs/release notes.md`, which the HTML spec forbids in an
 * `id` but browsers still match. A `querySelector` on one of these would need
 * `CSS.escape`, and would still not reach the whitespace case.
 */
export function prFileAnchorId(ref: PrRef, path: string): string {
  return `prfile-${refDomKey(ref)}-${path}`;
}

/**
 * Dispatched on a file's diff element (found by {@link prFileAnchorId}) to ask
 * that file to open and bring itself into view. A request rather than a scroll
 * from outside: only the diff knows when its own expansion has laid out, and
 * `PrFileList` can be a separate Omni widget with no parent to pass state through.
 */
export const JUMP_TO_FILE_EVENT = "yarvis:pr-jump-to-file";

/** Dispatched the same way to mark that file viewed, or unviewed, and fold or open it. */
export const TOGGLE_FILE_VIEWED_EVENT = "yarvis:pr-toggle-file-viewed";

/** Sends one of the events above to a file's diff, if it is on the page. */
export function askFileDiff(ref: PrRef, path: string, event: string): void {
  document.getElementById(prFileAnchorId(ref, path))?.dispatchEvent(new Event(event));
}

/**
 * A place in the diff the review wants the reader's eyes on — currently the
 * step of a guided review. The file is opened, scrolled to, and the lines are
 * marked.
 *
 * `nonce` is bumped every time the reader lands on the target, including
 * landing on the one they are already on. Without it, clicking a step's own
 * location to get back to it would change nothing to react to, and the jump
 * would silently do nothing.
 */
export interface DiffFocus {
  path: string;
  startLine: number | null;
  endLine: number | null;
  nonce: number;
}

/** The line range to mark within a file, or null when the focus names no lines. */
export function focusRange(focus: DiffFocus | null): { start: number; end: number } | null {
  if (!focus || focus.startLine == null) return null;
  return { start: focus.startLine, end: focus.endLine ?? focus.startLine };
}

/** Marks the first row of a focused range, so a scroll can find it in the DOM. */
export const FOCUS_ATTR = "data-pr-focus";

/**
 * Inline rather than a class: the row already carries a background from
 * `rowClass`, and two Tailwind utilities setting the same property leave which
 * one wins down to stylesheet order.
 */
export const FOCUS_STYLE = { boxShadow: "inset 3px 0 0 0 #38bdf8" } as const;
