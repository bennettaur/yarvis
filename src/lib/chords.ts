/**
 * Which modifier the app's own chords use, so they don't take keys away from
 * the browser.
 *
 * The desktop app uses ⌘ like any Mac app. In a browser tab, Chrome keeps many
 * ⌘ chords for itself: ⌘T and ⌘W never reach the page, and taking ⌘1–9, ⌘= or
 * ⌘D would stop them switching tabs, zooming or bookmarking. So in a browser
 * those chords use ⌃⌥ (Control+Option) instead, which Chrome leaves alone.
 */

import { inTauri } from "./server";

export type ChordStyle = "desktop" | "browser";

/** The desktop app is the Tauri window; anywhere else is a browser tab. */
export function currentChordStyle(): ChordStyle {
  return inTauri() ? "desktop" : "browser";
}

/** The parts of a `KeyboardEvent` the modifier check depends on. */
type ModifierEvent = Pick<KeyboardEvent, "metaKey" | "ctrlKey" | "altKey"> &
  Partial<Pick<KeyboardEvent, "getModifierState">>;

const onMac = (): boolean =>
  typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.userAgent);

/**
 * True when `e` holds exactly the app modifier for `style`: ⌘ alone on the
 * desktop, ⌃⌥ together in a browser. Shift is left to the caller.
 *
 * Off a Mac, AltGr reports as Ctrl+Alt, and on many layouts it types
 * characters like `{` or `@`, so a chord pressed with AltGr is left to typing.
 */
export function holdsAppModifier(e: ModifierEvent, style: ChordStyle): boolean {
  if (style === "desktop") return e.metaKey && !e.ctrlKey && !e.altKey;
  if (!onMac() && e.getModifierState?.("AltGraph")) return false;
  return e.ctrlKey && e.altKey && !e.metaKey;
}

/** Punctuation the browser chords use, by the physical key's `code`. */
const PUNCTUATION_BY_CODE: Record<string, string> = {
  Equal: "=",
  Minus: "-",
  BracketLeft: "[",
  BracketRight: "]",
  Backslash: "\\",
  Slash: "/",
};

/**
 * The key a chord was pressed with, lowercased. The browser chords hold
 * Option, which turns ⌥T into "†" on a Mac keyboard, so they read the
 * physical key from `code` instead of `key`.
 */
export function chordKey(e: Pick<KeyboardEvent, "key" | "code">, style: ChordStyle): string {
  if (style === "browser") {
    if (/^Key[A-Z]$/.test(e.code)) return e.code.slice(3).toLowerCase();
    if (/^Digit\d$/.test(e.code)) return e.code.slice(5);
    const mapped = PUNCTUATION_BY_CODE[e.code];
    if (mapped) return mapped;
  }
  return e.key.toLowerCase();
}
