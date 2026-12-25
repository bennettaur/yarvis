import { describe, expect, it } from "bun:test";
import {
  formatChord,
  isCheatSheetShortcut,
  isQuickSwitchShortcut,
  SHORTCUT_GROUPS,
  shortcutGroupsFor,
} from "./shortcuts";

const key = (init: KeyboardEventInit) => new KeyboardEvent("keydown", init);

describe("formatChord", () => {
  it("renders modifiers as their mac glyphs and leaves other keys alone", () => {
    expect(formatChord(["Mod", "1"], "desktop")).toBe("⌘1");
    expect(formatChord(["Mod", "Shift", "]"], "desktop")).toBe("⌘⇧]");
    expect(formatChord(["Ctrl", "Shift", "Space"], "desktop")).toBe("⌃⇧Space");
    expect(formatChord(["Esc"], "desktop")).toBe("Esc");
  });

  it("shows the app modifier as Cmd on the desktop and Ctrl+Option in a browser", () => {
    expect(formatChord(["App", "T"], "desktop")).toBe("⌘T");
    expect(formatChord(["App", "Shift", "]"], "browser")).toBe("⌃⌥⇧]");
    expect(formatChord(["Mod", "/"], "browser")).toBe("⌘/");
  });
});

describe("shortcutGroupsFor", () => {
  const all = (style: "desktop" | "browser") =>
    shortcutGroupsFor(style).flatMap((g) => g.shortcuts.map((s) => formatChord(s.keys, style)));

  it("lists every shortcut on the desktop", () => {
    expect(all("desktop")).toContain("⌃Tab");
    expect(all("desktop")).toContain("⌃⇧Space");
    expect(all("desktop")).toContain("⌘⌥→");
  });

  it("lists the PRs page's plain keys in both", () => {
    for (const style of ["desktop", "browser"] as const) {
      const prs = shortcutGroupsFor(style).find((g) => g.title === "PRs");
      expect(prs?.shortcuts.map((s) => formatChord(s.keys, style))).toEqual([
        "↓",
        "Enter",
        "J",
        "N",
        "V",
        "Esc",
      ]);
    }
  });

  it("leaves out what a browser never hands the page, and swaps in the browser chords", () => {
    const browser = all("browser");
    expect(browser).not.toContain("⌃Tab");
    expect(browser).not.toContain("⌃⇧Space");
    expect(browser).toContain("⌃⌥→");
    expect(browser).toContain("⌃⌥=");
    expect(shortcutGroupsFor("browser").map((g) => g.title)).not.toContain(
      "Anywhere on the machine",
    );
  });
});

describe("isCheatSheetShortcut", () => {
  it("matches Cmd+/ and Ctrl+/", () => {
    expect(isCheatSheetShortcut(key({ key: "/", metaKey: true }))).toBe(true);
    expect(isCheatSheetShortcut(key({ key: "/", ctrlKey: true }))).toBe(true);
  });

  it("ignores a bare slash, and the combo with Alt held", () => {
    expect(isCheatSheetShortcut(key({ key: "/" }))).toBe(false);
    expect(isCheatSheetShortcut(key({ key: "/", metaKey: true, altKey: true }))).toBe(false);
    expect(isCheatSheetShortcut(key({ key: "f", metaKey: true }))).toBe(false);
  });
});

describe("isQuickSwitchShortcut", () => {
  it("matches Cmd+K", () => {
    expect(isQuickSwitchShortcut(key({ key: "k", metaKey: true }))).toBe(true);
    expect(isQuickSwitchShortcut(key({ key: "K", metaKey: true }))).toBe(true);
  });

  it("leaves Ctrl+K to the shell, and ignores other modifiers", () => {
    expect(isQuickSwitchShortcut(key({ key: "k", ctrlKey: true }))).toBe(false);
    expect(isQuickSwitchShortcut(key({ key: "k", metaKey: true, shiftKey: true }))).toBe(false);
    expect(isQuickSwitchShortcut(key({ key: "k", metaKey: true, altKey: true }))).toBe(false);
    expect(isQuickSwitchShortcut(key({ key: "k" }))).toBe(false);
  });
});

describe("SHORTCUT_GROUPS", () => {
  it("describes every shortcut exactly once", () => {
    const descriptions = SHORTCUT_GROUPS.flatMap((g) => g.shortcuts).map((s) => s.description);
    expect(new Set(descriptions).size).toBe(descriptions.length);
  });
});
