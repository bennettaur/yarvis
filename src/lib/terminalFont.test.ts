import { beforeEach, describe, expect, it, mock } from "bun:test";
import { nativeInvoke } from "../test/nativeInvoke";

const saved: unknown[] = [];

mock.module("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args: { value?: unknown }) => {
    if (command === "set_terminal_font_size") {
      saved.push(args.value);
      return;
    }
    return nativeInvoke(command);
  },
}));

const {
  DEFAULT_TERMINAL_FONT_SIZE,
  fontSizeToFit,
  getTerminalFontSize,
  loadTerminalFontSize,
  MAX_TERMINAL_FONT_SIZE,
  MIN_TERMINAL_FONT_SIZE,
  onTerminalFontSize,
  resolveFontSizeKey,
  setTerminalFontSize,
  stepTerminalFontSize,
} = await import("./terminalFont");

/** Lets the chained saves run. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

const key = (
  overrides: Partial<Pick<KeyboardEvent, "key" | "code" | "metaKey" | "ctrlKey" | "altKey">>,
) => ({
  key: "=",
  code: "",
  metaKey: true,
  ctrlKey: false,
  altKey: false,
  ...overrides,
});

describe("resolveFontSizeKey", () => {
  it("maps Cmd+= / Cmd+- / Cmd+0 to a step", () => {
    expect(resolveFontSizeKey(key({ key: "=" }), "desktop")).toBe("increase");
    expect(resolveFontSizeKey(key({ key: "+" }), "desktop")).toBe("increase");
    expect(resolveFontSizeKey(key({ key: "-" }), "desktop")).toBe("decrease");
    expect(resolveFontSizeKey(key({ key: "0" }), "desktop")).toBe("reset");
  });

  it("leaves Ctrl+- to the shell, where it is Claude Code's undo", () => {
    expect(
      resolveFontSizeKey(key({ key: "-", metaKey: false, ctrlKey: true }), "desktop"),
    ).toBeNull();
    expect(resolveFontSizeKey(key({ key: "-", ctrlKey: true }), "desktop")).toBeNull();
  });

  it("ignores the keys without Cmd, and with Alt held", () => {
    expect(resolveFontSizeKey(key({ key: "=", metaKey: false }), "desktop")).toBeNull();
    expect(resolveFontSizeKey(key({ key: "=", altKey: true }), "desktop")).toBeNull();
    expect(resolveFontSizeKey(key({ key: "1" }), "desktop")).toBeNull();
  });
});

describe("terminal font size", () => {
  beforeEach(async () => {
    setTerminalFontSize(DEFAULT_TERMINAL_FONT_SIZE);
    await settle();
    saved.length = 0;
  });

  it("scales text so the columns fill the width, up to the user's size", () => {
    // happy-dom has no canvas, so a cell counts as 0.6 of the font size.
    expect(fontSizeToFit(600, 100)).toBe(10);
    expect(fontSizeToFit(605, 100)).toBe(10);
    expect(fontSizeToFit(5000, 100)).toBe(DEFAULT_TERMINAL_FONT_SIZE);
    expect(fontSizeToFit(100, 100)).toBe(6);
    setTerminalFontSize(12);
    expect(fontSizeToFit(5000, 100)).toBe(12);
  });

  it("steps by one and resets to the default", () => {
    stepTerminalFontSize("increase");
    stepTerminalFontSize("increase");
    expect(getTerminalFontSize()).toBe(DEFAULT_TERMINAL_FONT_SIZE + 2);
    stepTerminalFontSize("decrease");
    expect(getTerminalFontSize()).toBe(DEFAULT_TERMINAL_FONT_SIZE + 1);
    stepTerminalFontSize("reset");
    expect(getTerminalFontSize()).toBe(DEFAULT_TERMINAL_FONT_SIZE);
  });

  it("stays within the bounds", () => {
    setTerminalFontSize(1000);
    expect(getTerminalFontSize()).toBe(MAX_TERMINAL_FONT_SIZE);
    setTerminalFontSize(1);
    expect(getTerminalFontSize()).toBe(MIN_TERMINAL_FONT_SIZE);
  });

  it("saves each size in order and tells every subscriber", async () => {
    const seen: number[] = [];
    const off = onTerminalFontSize((size) => seen.push(size));
    setTerminalFontSize(20);
    off();
    setTerminalFontSize(21);
    stepTerminalFontSize("reset");
    await settle();
    expect(seen).toEqual([20]);
    expect(saved).toEqual([20, 21, null]);
  });

  it("clamps a stored size and ignores one that isn't a size", () => {
    loadTerminalFontSize(18);
    expect(getTerminalFontSize()).toBe(18);
    loadTerminalFontSize(500);
    expect(getTerminalFontSize()).toBe(MAX_TERMINAL_FONT_SIZE);
    loadTerminalFontSize("big");
    expect(getTerminalFontSize()).toBe(DEFAULT_TERMINAL_FONT_SIZE);
    loadTerminalFontSize(null);
    expect(getTerminalFontSize()).toBe(DEFAULT_TERMINAL_FONT_SIZE);
  });

  it("tells open terminals about a stored size that loads after them, without saving it", async () => {
    const seen: number[] = [];
    const off = onTerminalFontSize((size) => seen.push(size));
    loadTerminalFontSize(12);
    off();
    await settle();
    expect(seen).toEqual([12]);
    expect(saved).toEqual([]);
  });

  it("does not notify when the size is unchanged", () => {
    const seen: number[] = [];
    const off = onTerminalFontSize((size) => seen.push(size));
    setTerminalFontSize(DEFAULT_TERMINAL_FONT_SIZE);
    off();
    expect(seen).toEqual([]);
  });
});

describe("resolveFontSizeKey in a browser", () => {
  it("leaves Cmd+= / Cmd+- / Cmd+0 to Chrome's page zoom", () => {
    expect(resolveFontSizeKey(key({ key: "=" }), "browser")).toBeNull();
    expect(resolveFontSizeKey(key({ key: "-" }), "browser")).toBeNull();
  });

  it("still leaves plain Ctrl+- to the shell", () => {
    expect(
      resolveFontSizeKey(
        key({ key: "-", code: "Minus", metaKey: false, ctrlKey: true }),
        "browser",
      ),
    ).toBeNull();
  });

  it("steps on Ctrl+Option, read by key position", () => {
    const mods = { metaKey: false, ctrlKey: true, altKey: true };
    expect(resolveFontSizeKey(key({ ...mods, key: "≠", code: "Equal" }), "browser")).toBe(
      "increase",
    );
    expect(resolveFontSizeKey(key({ ...mods, key: "–", code: "Minus" }), "browser")).toBe(
      "decrease",
    );
    expect(resolveFontSizeKey(key({ ...mods, key: "º", code: "Digit0" }), "browser")).toBe("reset");
  });
});
