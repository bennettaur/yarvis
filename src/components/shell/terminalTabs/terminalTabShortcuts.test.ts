import { describe, expect, it } from "bun:test";
import type { ShortcutEvent } from "../useTabShortcuts";
import { resolveTerminalTabShortcut } from "./terminalTabShortcuts";

const press = (over: Partial<ShortcutEvent>): ShortcutEvent => ({
  key: "",
  code: "",
  metaKey: false,
  ctrlKey: false,
  shiftKey: false,
  altKey: false,
  ...over,
});

describe("resolveTerminalTabShortcut on the desktop", () => {
  it("opens, closes and splits on Cmd", () => {
    expect(resolveTerminalTabShortcut(press({ metaKey: true, key: "t" }), "desktop")).toBe(
      "new-tab",
    );
    expect(resolveTerminalTabShortcut(press({ metaKey: true, key: "w" }), "desktop")).toBe(
      "close-tab",
    );
    expect(resolveTerminalTabShortcut(press({ metaKey: true, key: "d" }), "desktop")).toBe(
      "split-right",
    );
    expect(
      resolveTerminalTabShortcut(press({ metaKey: true, shiftKey: true, key: "D" }), "desktop"),
    ).toBe("split-below");
  });

  it("leaves Ctrl+T/W/D to the shell", () => {
    for (const key of ["t", "w", "d"]) {
      expect(resolveTerminalTabShortcut(press({ ctrlKey: true, key }), "desktop")).toBeNull();
    }
  });
});

describe("resolveTerminalTabShortcut in a browser", () => {
  const mods = { ctrlKey: true, altKey: true };

  it("leaves Cmd+T/W/D to Chrome", () => {
    for (const key of ["t", "w", "d"]) {
      expect(resolveTerminalTabShortcut(press({ metaKey: true, key }), "browser")).toBeNull();
    }
  });

  it("opens, closes and splits on Ctrl+Option, read by key position", () => {
    expect(resolveTerminalTabShortcut(press({ ...mods, key: "†", code: "KeyT" }), "browser")).toBe(
      "new-tab",
    );
    expect(resolveTerminalTabShortcut(press({ ...mods, key: "∑", code: "KeyW" }), "browser")).toBe(
      "close-tab",
    );
    expect(
      resolveTerminalTabShortcut(
        press({ ...mods, shiftKey: true, key: "Î", code: "KeyD" }),
        "browser",
      ),
    ).toBe("split-below");
  });

  it("still leaves plain Ctrl+T/W/D to the shell", () => {
    for (const code of ["KeyT", "KeyW", "KeyD"]) {
      expect(resolveTerminalTabShortcut(press({ ctrlKey: true, code }), "browser")).toBeNull();
    }
  });
});
