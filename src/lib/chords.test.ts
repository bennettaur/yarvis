import { describe, expect, it } from "bun:test";
import { chordKey, holdsAppModifier } from "./chords";

const ev = (over: Partial<Parameters<typeof holdsAppModifier>[0]>) => ({
  key: "",
  code: "",
  metaKey: false,
  ctrlKey: false,
  altKey: false,
  ...over,
});

describe("holdsAppModifier", () => {
  it("wants Cmd alone on the desktop", () => {
    expect(holdsAppModifier(ev({ metaKey: true }), "desktop")).toBe(true);
    expect(holdsAppModifier(ev({ metaKey: true, altKey: true }), "desktop")).toBe(false);
    expect(holdsAppModifier(ev({ ctrlKey: true, altKey: true }), "desktop")).toBe(false);
  });

  it("wants Ctrl+Option in a browser, leaving Cmd chords to Chrome", () => {
    expect(holdsAppModifier(ev({ ctrlKey: true, altKey: true }), "browser")).toBe(true);
    expect(holdsAppModifier(ev({ metaKey: true }), "browser")).toBe(false);
    expect(holdsAppModifier(ev({ ctrlKey: true }), "browser")).toBe(false);
  });
});

describe("chordKey", () => {
  it("reads the physical key in a browser, whatever character Option makes", () => {
    expect(chordKey({ key: "†", code: "KeyT" }, "browser")).toBe("t");
    expect(chordKey({ key: "¡", code: "Digit1" }, "browser")).toBe("1");
    expect(chordKey({ key: "≠", code: "Equal" }, "browser")).toBe("=");
    expect(chordKey({ key: "“", code: "BracketLeft" }, "browser")).toBe("[");
    expect(chordKey({ key: "ArrowLeft", code: "ArrowLeft" }, "browser")).toBe("arrowleft");
  });

  it("reads the typed key on the desktop", () => {
    expect(chordKey({ key: "T", code: "KeyT" }, "desktop")).toBe("t");
    expect(chordKey({ key: "+", code: "Equal" }, "desktop")).toBe("+");
  });
});

describe("holdsAppModifier with AltGr", () => {
  const altGr = (onMacUa: boolean) => {
    const original = navigator.userAgent;
    Object.defineProperty(navigator, "userAgent", {
      value: onMacUa ? "Mozilla/5.0 (Macintosh)" : "Mozilla/5.0 (Windows NT 10.0)",
      configurable: true,
    });
    try {
      return holdsAppModifier(
        { ...ev({ ctrlKey: true, altKey: true }), getModifierState: (k) => k === "AltGraph" },
        "browser",
      );
    } finally {
      Object.defineProperty(navigator, "userAgent", { value: original, configurable: true });
    }
  };

  it("leaves AltGr off a Mac to typing, since it types characters like { there", () => {
    expect(altGr(false)).toBe(false);
  });

  it("still takes Ctrl+Option on a Mac", () => {
    expect(altGr(true)).toBe(true);
  });
});
