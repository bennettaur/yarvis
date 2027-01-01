/**
 * The font every terminal renders with, and the one size they all share. The
 * Terminal tab and each workspace's agent session are the same `TerminalPanel`,
 * so a size change applies to every open terminal at once. It is kept in
 * `settings.json`, so it survives a restart. A terminal whose columns the server
 * decides scales its text to fit, and the shared size is its upper limit.
 */

import { useSyncExternalStore } from "react";
import { type ChordStyle, chordKey, holdsAppModifier } from "./chords";
import { saveTerminalFontSize } from "./settings";

/**
 * Menlo rather than SF Mono: rounder and more open at reading sizes, which
 * matters because an agent session is mostly prose. It stays monospace because
 * xterm.js lays text out on a fixed cell grid — a proportional font is squeezed
 * into equal-width cells, which letter-spaces every word and breaks the TUI's
 * boxes and columns.
 */
export const TERMINAL_FONT_FAMILY = "Menlo, ui-monospace, SFMono-Regular, Monaco, monospace";

export const DEFAULT_TERMINAL_FONT_SIZE = 16;
export const MIN_TERMINAL_FONT_SIZE = 10;
export const MAX_TERMINAL_FONT_SIZE = 32;

const clamp = (size: number) =>
  Math.min(MAX_TERMINAL_FONT_SIZE, Math.max(MIN_TERMINAL_FONT_SIZE, Math.round(size)));

let current = DEFAULT_TERMINAL_FONT_SIZE;
const listeners = new Set<(size: number) => void>();
// Cmd+= held down steps faster than a save completes; chaining the saves keeps
// the file on the last size rather than whichever write happened to land last.
let saving: Promise<unknown> = Promise.resolve();

export function getTerminalFontSize(): number {
  return current;
}

/**
 * Takes the stored size at launch, from `settings.json`'s `terminalFontSize`.
 * Clamped here rather than trusted, since the file is hand-editable. After a
 * sign-in it can arrive once terminals are open, so they are told about it.
 */
export function loadTerminalFontSize(raw: unknown): void {
  apply(
    typeof raw === "number" && Number.isFinite(raw) && raw > 0
      ? clamp(raw)
      : DEFAULT_TERMINAL_FONT_SIZE,
  );
}

function apply(next: number): void {
  if (next === current) return;
  current = next;
  for (const listener of listeners) listener(next);
}

/**
 * Applies the size to every terminal and saves it. Rejects only when the save
 * failed, in which case the size still holds until the app restarts.
 */
export function setTerminalFontSize(size: number): Promise<void> {
  const next = clamp(size);
  if (next === current) return Promise.resolve();
  apply(next);
  const save = saving.then(() =>
    saveTerminalFontSize(next === DEFAULT_TERMINAL_FONT_SIZE ? null : next),
  );
  saving = save.catch(() => {});
  return save.then(() => {});
}

/** Calls `listener` with each new size; returns the unsubscribe. */
export function onTerminalFontSize(listener: (size: number) => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function useTerminalFontSize(): number {
  return useSyncExternalStore(onTerminalFontSize, getTerminalFontSize);
}

/** Below this, text scaled to fit a card can't be read, so the card scrolls instead. */
const MIN_SCALED_FONT_SIZE = 6;

/** How wide a cell of the terminal font is at size 1. */
let cellWidth: number | null = null;
function measureCellWidth(): number {
  const ctx = document.createElement("canvas").getContext("2d");
  // About right for most monospace fonts.
  if (!ctx) return 0.6;
  ctx.font = `100px ${TERMINAL_FONT_FAMILY}`;
  return ctx.measureText("W").width / 100;
}

/** The size at which `cols` columns fill `width`, up to the size the user reads at. */
export function fontSizeToFit(width: number, cols: number): number {
  cellWidth ??= measureCellWidth();
  // Rounded down, so the last column is never cut off.
  const size = Math.floor((width / (cols * cellWidth)) * 10) / 10;
  return Math.min(current, Math.max(MIN_SCALED_FONT_SIZE, size));
}

export type FontSizeStep = "increase" | "decrease" | "reset";

/** The parts of a `KeyboardEvent` the decision depends on. */
type FontSizeKeyEvent = Pick<KeyboardEvent, "key" | "code" | "metaKey" | "ctrlKey" | "altKey">;

/**
 * Cmd+= / Cmd+- / Cmd+0, the macOS zoom chords. Cmd only, like the other
 * terminal shortcuts: Ctrl+- reaches the PTY as the same byte as Ctrl+_, which
 * is undo in Claude Code and readline. `+` and `_` are accepted for a Shift
 * held by accident, since some layouts report the shifted glyph. In a browser
 * the Cmd chords stay Chrome's page zoom and the terminal uses Ctrl+Option.
 */
export function resolveFontSizeKey(
  event: FontSizeKeyEvent,
  style: ChordStyle,
): FontSizeStep | null {
  if (!holdsAppModifier(event, style)) return null;
  const key = chordKey(event, style);
  if (key === "=" || key === "+") return "increase";
  if (key === "-" || key === "_") return "decrease";
  if (key === "0") return "reset";
  return null;
}

/** Steps the size from a key chord, which has nowhere to show a failed save. */
export function stepTerminalFontSize(step: FontSizeStep): void {
  const next =
    step === "reset"
      ? DEFAULT_TERMINAL_FONT_SIZE
      : getTerminalFontSize() + (step === "increase" ? 1 : -1);
  setTerminalFontSize(next).catch((e) =>
    console.error("[terminal] saving the font size failed:", e),
  );
}
