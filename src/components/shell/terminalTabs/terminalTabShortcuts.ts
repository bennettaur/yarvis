import { type ChordStyle, chordKey, holdsAppModifier } from "../../../lib/chords";
import type { ShortcutEvent } from "../useTabShortcuts";

export type TerminalTabShortcut =
  | "new-tab"
  | "close-tab"
  | "split-right"
  | "split-below"
  | "other-side";

/**
 * Maps a key press in a terminal surface to a tab or pane action. Never plain
 * Ctrl: Ctrl+D/T/W are the shell's (EOF, transpose-chars, kill-word-back) and
 * must reach the terminal. The desktop app uses Cmd; in a browser Chrome keeps
 * Cmd+T/W, so these use Ctrl+Option there.
 */
export function resolveTerminalTabShortcut(
  e: ShortcutEvent,
  style: ChordStyle,
): TerminalTabShortcut | null {
  // Cmd in a browser too, where Chrome leaves it alone, as in Review.
  if (e.key === "\\" && e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey) return "other-side";
  if (!holdsAppModifier(e, style)) return null;
  const key = chordKey(e, style);
  if (key === "t" && !e.shiftKey) return "new-tab";
  if (key === "w" && !e.shiftKey) return "close-tab";
  // iTerm semantics: Cmd+D is a vertical divider (new pane right), Cmd+Shift+D
  // a horizontal one (new pane below).
  if (key === "d") return e.shiftKey ? "split-below" : "split-right";
  return null;
}
