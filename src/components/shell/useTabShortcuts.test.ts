import { describe, expect, it } from "bun:test";
import { resolveTabShortcut, type ShortcutEvent, tabShortcutDigit } from "./useTabShortcuts";

const ev = (over: Partial<ShortcutEvent>): ShortcutEvent => ({
  key: "1",
  code: "",
  metaKey: false,
  ctrlKey: false,
  shiftKey: false,
  altKey: false,
  ...over,
});

describe("resolveTabShortcut", () => {
  it("jumps to the Nth top-level tab on Cmd/Ctrl+digit", () => {
    expect(resolveTabShortcut(ev({ metaKey: true, key: "1" }), "settings", "desktop")).toBe("chat");
    expect(resolveTabShortcut(ev({ metaKey: true, key: "5" }), "chat", "desktop")).toBe("tasks");
    expect(resolveTabShortcut(ev({ ctrlKey: true, key: "3" }), "chat", "desktop")).toBe("terminal");
  });

  it("cycles forward and wraps with Cmd/Ctrl+Shift+]", () => {
    expect(
      resolveTabShortcut(ev({ metaKey: true, shiftKey: true, key: "]" }), "chat", "desktop"),
    ).toBe("omni");
    // settings is the last tab → wraps to the first.
    expect(
      resolveTabShortcut(ev({ metaKey: true, shiftKey: true, key: "}" }), "settings", "desktop"),
    ).toBe("chat");
  });

  it("cycles backward and wraps with Cmd/Ctrl+Shift+[", () => {
    expect(
      resolveTabShortcut(ev({ metaKey: true, shiftKey: true, key: "[" }), "chat", "desktop"),
    ).toBe("settings");
    expect(
      resolveTabShortcut(ev({ metaKey: true, shiftKey: true, key: "{" }), "omni", "desktop"),
    ).toBe("chat");
  });

  it("ignores keys that aren't tab shortcuts", () => {
    expect(resolveTabShortcut(ev({ key: "1" }), "chat", "desktop")).toBeNull(); // no modifier
    expect(
      resolveTabShortcut(ev({ metaKey: true, altKey: true, key: "1" }), "chat", "desktop"),
    ).toBeNull();
    expect(resolveTabShortcut(ev({ metaKey: true, key: "0" }), "chat", "desktop")).toBeNull();
    expect(resolveTabShortcut(ev({ metaKey: true, key: "a" }), "chat", "desktop")).toBeNull();
  });
});

describe("tabShortcutDigit", () => {
  it("gives the digit that jumps to a top-level tab", () => {
    expect(tabShortcutDigit("chat")).toBe("1");
    expect(tabShortcutDigit("tasks")).toBe("5");
  });

  it("gives nothing for the pinned-bottom tabs, which have no digit", () => {
    expect(tabShortcutDigit("dashboard")).toBeNull();
    expect(tabShortcutDigit("settings")).toBeNull();
  });

  it("skips Review, so the tabs after it keep their digits", () => {
    expect(tabShortcutDigit("review")).toBeNull();
    expect(tabShortcutDigit("issues")).toBe("7");
    expect(tabShortcutDigit("calendar")).toBe("9");
  });
});

describe("resolveTabShortcut in a browser", () => {
  it("leaves Cmd+digit and Cmd+Shift+] to Chrome's own tabs", () => {
    expect(resolveTabShortcut(ev({ metaKey: true, key: "1" }), "chat", "browser")).toBeNull();
    expect(
      resolveTabShortcut(ev({ metaKey: true, shiftKey: true, key: "]" }), "chat", "browser"),
    ).toBeNull();
  });

  it("jumps and cycles on Ctrl+Option, read by key position", () => {
    const mods = { ctrlKey: true, altKey: true };
    expect(resolveTabShortcut(ev({ ...mods, key: "™", code: "Digit3" }), "chat", "browser")).toBe(
      "terminal",
    );
    expect(
      resolveTabShortcut(
        ev({ ...mods, shiftKey: true, key: "’", code: "BracketRight" }),
        "chat",
        "browser",
      ),
    ).toBe("omni");
  });
});
