import { type ChordStyle, chordKey, holdsAppModifier } from "../../lib/chords";
import type { ShortcutEvent } from "../shell/useTabShortcuts";

export type ReviewShortcut =
  | "next-tab"
  | "prev-tab"
  | "close-tab"
  | "other-group"
  | "next-file"
  | "prev-file"
  | ReviewItemShortcut;

/** The shortcuts for working through findings and draft comments. */
export type ReviewItemShortcut =
  | "next-item"
  | "prev-item"
  | "accept"
  | "drop"
  | "edit"
  | "viewed-next"
  | "decision";

/**
 * Option with these physical keys. D, E and F are left out: off a Mac, Chrome
 * uses Alt with them for its address bar and menu.
 */
const ITEM_SHORTCUTS: Record<string, ReviewItemShortcut> = {
  KeyN: "next-item",
  KeyP: "prev-item",
  KeyA: "accept",
  KeyX: "drop",
  KeyR: "edit",
  KeyV: "viewed-next",
  KeyO: "decision",
};

export function isItemShortcut(shortcut: ReviewShortcut): shortcut is ReviewItemShortcut {
  return Object.values<ReviewShortcut>(ITEM_SHORTCUTS).includes(shortcut);
}

/** Inputs that take clicks rather than text, so a shortcut typed on one is still a shortcut. */
const CLICKED_INPUTS = new Set(["checkbox", "radio", "button", "submit"]);

/**
 * Whether a key press is going into something the user types in, where Option
 * makes characters and Cmd+W shouldn't throw away what they wrote. The review
 * editor is read-only, so the element Monaco takes keys through doesn't count;
 * a comment box inside the editor's view zones does.
 */
export function isTextEntry(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.matches(".monaco-editor .inputarea, .monaco-editor .native-edit-context")) {
    return false;
  }
  if (target instanceof HTMLInputElement) return !CLICKED_INPUTS.has(target.type);
  return target.isContentEditable || target.tagName === "TEXTAREA";
}

/**
 * Maps a key press on the Review tab to what it does there. Cmd+1…9 and
 * Cmd+Shift+[ / ] already move between the app's views, so tabs cycle on
 * Ctrl+Tab and Cmd+Option+arrows (an editor's habits) instead. Files step on
 * Option+J / K, read from `code` because Option turns the letter into a symbol
 * on a Mac keyboard. Findings and drafts take Option with a letter the same way.
 *
 * In a browser Chrome never hands Ctrl+Tab or Cmd+W to the page, and
 * Cmd+Option+arrows switch its tabs, so there tabs cycle on Ctrl+Option+arrows
 * and close on Ctrl+Option+W.
 */
export function resolveReviewShortcut(e: ShortcutEvent, style: ChordStyle): ReviewShortcut | null {
  const mod = e.metaKey || e.ctrlKey;
  if (e.ctrlKey && !e.metaKey && !e.altKey && e.key === "Tab") {
    return e.shiftKey ? "prev-tab" : "next-tab";
  }
  // The desktop app takes Cmd or Ctrl with Option; a browser only Ctrl, since
  // Cmd+Option+arrows are Chrome's.
  const holdsCycleModifier = style === "desktop" ? mod : e.ctrlKey && !e.metaKey;
  if (holdsCycleModifier && e.altKey && !e.shiftKey) {
    if (e.key === "ArrowRight") return "next-tab";
    if (e.key === "ArrowLeft") return "prev-tab";
  }
  if (holdsAppModifier(e, style) && !e.shiftKey && chordKey(e, style) === "w") {
    return "close-tab";
  }
  if (e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey) {
    if (e.key === "\\") return "other-group";
    return null;
  }
  if (e.altKey && !mod && !e.shiftKey) {
    if (e.code === "KeyJ") return "next-file";
    if (e.code === "KeyK") return "prev-file";
    return ITEM_SHORTCUTS[e.code] ?? null;
  }
  return null;
}
