/**
 * The single catalogue of keyboard shortcuts the app answers to, and the
 * formatting rules for showing them. The cheat sheet renders this list, so a
 * shortcut added to a handler has to be added here too or it stays invisible.
 */

import type { ChordStyle } from "../../lib/chords";

/**
 * A key in a chord. `Mod` is always Cmd. `App` is for the app's chords whose
 * Cmd form a browser keeps for itself: Cmd in the desktop app, Ctrl+Option in
 * a browser (see `lib/chords.ts`). `Ctrl` is the literal Control key, which the
 * machine-wide hotkeys use so they stay clear of the app's own Cmd combos.
 */
export type KeyToken = string;

const GLYPHS: Record<string, string> = {
  Mod: "⌘",
  Ctrl: "⌃",
  Shift: "⇧",
  Alt: "⌥",
};

/** The modifier that, held on its own, reveals the nav rail's shortcut hints. */
export const HINT_MODIFIER_KEY = "Meta";

export interface Shortcut {
  keys: KeyToken[];
  /**
   * What to show in a browser instead of `keys`, when the browser chord isn't
   * just `App` swapped. `null` hides the shortcut there, for chords Chrome
   * never hands to the page or that only the desktop app registers.
   */
  browserKeys?: KeyToken[] | null;
  description: string;
}

export interface ShortcutGroup {
  title: string;
  shortcuts: Shortcut[];
}

export const SHORTCUT_GROUPS: ShortcutGroup[] = [
  {
    title: "Navigation",
    shortcuts: [
      { keys: ["App", "1"], description: "Jump to the first view in the rail (2…9 for the rest)" },
      { keys: ["App", "Shift", "]"], description: "Next view" },
      { keys: ["App", "Shift", "["], description: "Previous view" },
      {
        keys: ["Mod", "K"],
        description:
          "Quick switcher: find a workspace, review or view (Enter right away goes back)",
      },
      { keys: ["Mod", "/"], description: "Show this cheat sheet" },
      { keys: ["Mod"], description: "Hold to label the rail with its shortcuts" },
    ],
  },
  {
    title: "Find on page",
    shortcuts: [
      { keys: ["Mod", "F"], description: "Find in the current view" },
      { keys: ["Mod", "G"], description: "Next match" },
      { keys: ["Mod", "Shift", "G"], description: "Previous match" },
    ],
  },
  {
    title: "Terminal",
    shortcuts: [
      { keys: ["App", "T"], description: "New terminal tab" },
      { keys: ["App", "W"], description: "Close the terminal tab" },
      { keys: ["App", "D"], description: "Split the pane to the right" },
      { keys: ["App", "Shift", "D"], description: "Split the pane below" },
      { keys: ["Mod", "\\"], description: "Show the tab beside the others, or on the other side" },
      { keys: ["App", "="], description: "Larger terminal text" },
      { keys: ["App", "-"], description: "Smaller terminal text" },
      { keys: ["App", "0"], description: "Reset terminal text size" },
    ],
  },
  {
    title: "Review",
    shortcuts: [
      {
        keys: ["Ctrl", "Tab"],
        browserKeys: null,
        description: "Next tab (⌃⇧Tab for the previous one)",
      },
      {
        keys: ["Mod", "Alt", "→"],
        browserKeys: ["Ctrl", "Alt", "→"],
        description: "Next tab (← for the previous one)",
      },
      { keys: ["App", "W"], description: "Close the tab" },
      { keys: ["Mod", "\\"], description: "Move the tab to the other side" },
      { keys: ["Alt", "J"], description: "Next changed file (⌥K for the previous one)" },
      { keys: ["Alt", "N"], description: "Next finding or draft (⌥P for the previous one)" },
      { keys: ["Alt", "A"], description: "Accept the draft, or agree with the finding" },
      { keys: ["Alt", "X"], description: "Drop the draft, or reject the finding" },
      { keys: ["Alt", "R"], description: "Reword the draft, or change the finding's rating" },
      { keys: ["Alt", "V"], description: "Mark the file viewed and open the next one" },
      { keys: ["Alt", "O"], description: "Open the Decision" },
    ],
  },
  {
    title: "PRs",
    shortcuts: [
      { keys: ["↓"], description: "Pick the next PR in the list (↑ for the previous one)" },
      { keys: ["Enter"], description: "Open the picked PR" },
      { keys: ["J"], description: "Next changed file (K for the previous one)" },
      { keys: ["N"], description: "Next file not yet viewed" },
      { keys: ["V"], description: "Mark the picked file viewed, or unviewed" },
      { keys: ["Esc"], description: "Back to the list" },
    ],
  },
  {
    title: "Anywhere on the machine",
    shortcuts: [
      { keys: ["Ctrl", "Shift", "Space"], browserKeys: null, description: "Summon Omni Chat" },
      {
        keys: ["Ctrl", "Shift", "V"],
        browserKeys: null,
        description: "Summon the clipboard palette",
      },
    ],
  },
  {
    title: "Overlays",
    shortcuts: [{ keys: ["Esc"], description: "Close the overlay you are in" }],
  },
];

/** The groups as they apply in `style`, leaving out shortcuts that don't exist there. */
export function shortcutGroupsFor(style: ChordStyle): ShortcutGroup[] {
  return SHORTCUT_GROUPS.map((group) => ({
    ...group,
    shortcuts: group.shortcuts.flatMap((shortcut) => {
      if (style === "desktop" || shortcut.browserKeys === undefined) return [shortcut];
      if (shortcut.browserKeys === null) return [];
      return [{ ...shortcut, keys: shortcut.browserKeys }];
    }),
  })).filter((group) => group.shortcuts.length > 0);
}

/** The chord as it should read on screen, e.g. `["Mod", "Shift", "]"]` → "⌘⇧]". */
export function formatChord(keys: KeyToken[], style: ChordStyle): string {
  return keys
    .map((key) => {
      if (key === "App") return style === "desktop" ? GLYPHS.Mod : `${GLYPHS.Ctrl}${GLYPHS.Alt}`;
      return GLYPHS[key] ?? key;
    })
    .join("");
}

/** Opens the cheat sheet: Cmd+/ (the key the "?" lives on). */
export function isCheatSheetShortcut(e: KeyboardEvent): boolean {
  return (e.metaKey || e.ctrlKey) && !e.altKey && e.key === "/";
}

/**
 * Opens the quick switcher: Cmd+K, in the desktop app and a browser alike.
 * Cmd only, never Ctrl, since Ctrl+K is the shell's kill-to-end-of-line in a
 * terminal.
 */
export function isQuickSwitchShortcut(e: KeyboardEvent): boolean {
  return e.metaKey && !e.ctrlKey && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "k";
}
