import { type RefObject, useLayoutEffect, useRef } from "react";

/** Inputs a letter key does nothing in, such as a file's viewed checkbox. */
const NON_TEXT_INPUTS = new Set(["checkbox", "button", "submit", "reset"]);

function isTyping(target: Element): boolean {
  if (target instanceof HTMLInputElement) return !NON_TEXT_INPUTS.has(target.type);
  return (
    target instanceof HTMLTextAreaElement ||
    // A select jumps to an option by its first letter.
    target instanceof HTMLSelectElement ||
    (target instanceof HTMLElement && target.isContentEditable)
  );
}

/** `data-page-keys-off` marks an open panel that is neither a dialog nor an ARIA menu. */
const OVERLAY = '[role="dialog"], [role="alertdialog"], [role="menu"], [data-page-keys-off]';
/**
 * `data-page-keys-on` marks a dialog that stays up beside the page, as the
 * attention bar's answer panel does. Only keys pressed inside it are its own.
 */
const BLOCKING_OVERLAY = OVERLAY.replace(
  '[role="dialog"]',
  '[role="dialog"]:not([data-page-keys-on])',
);

/** Whether a key press belongs to the page rather than to a field, a dialog or a menu. */
export function isPageKey(e: KeyboardEvent): boolean {
  if (e.defaultPrevented || e.isComposing) return false;
  if (e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) return false;
  const target = e.target instanceof Element ? e.target : null;
  if (target && (isTyping(target) || target.closest(OVERLAY))) return false;
  return document.querySelector(BLOCKING_OVERLAY) === null;
}

/**
 * Whether `root` holds a comment the user is writing: a text box with text in
 * it, or the one they are in.
 */
export function isWriting(root: Element | null): boolean {
  if (!root) return false;
  return [...root.querySelectorAll("textarea")].some(
    (box) => box === document.activeElement || box.value.trim() !== "",
  );
}

/**
 * Plain-key shortcuts for a page. `onKey` returns whether it used the key.
 *
 * With `wholePage` the keys work wherever focus is. Without it, as in an Omni
 * widget that shares the screen with others, only while focus is inside `root`.
 */
export function usePageKeys(
  root: RefObject<HTMLElement | null>,
  wholePage: boolean,
  onKey: (e: KeyboardEvent) => boolean,
): void {
  const handler = useRef(onKey);
  handler.current = onKey;

  // A layout effect, so a key pressed as soon as the page shows isn't lost.
  useLayoutEffect(() => {
    const listener = (e: KeyboardEvent) => {
      if (!root.current) return;
      if (!wholePage && !root.current.contains(e.target as Node | null)) return;
      if (isPageKey(e) && handler.current(e)) e.preventDefault();
    };
    // Capture, so the Esc that closes a popover is seen while it is still open.
    window.addEventListener("keydown", listener, true);
    return () => window.removeEventListener("keydown", listener, true);
  }, [root, wholePage]);
}
