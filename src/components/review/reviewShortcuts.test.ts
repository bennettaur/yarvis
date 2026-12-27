import { describe, expect, it } from "bun:test";
import { resolveTabShortcut } from "../shell/useTabShortcuts";
import { isTextEntry, resolveReviewShortcut } from "./reviewShortcuts";

const press = (
  key: string,
  mods: Partial<Record<"meta" | "ctrl" | "shift" | "alt", boolean>> = {},
  code = "",
) => ({
  key,
  code,
  metaKey: mods.meta ?? false,
  ctrlKey: mods.ctrl ?? false,
  shiftKey: mods.shift ?? false,
  altKey: mods.alt ?? false,
});

describe("resolveReviewShortcut", () => {
  it("cycles tabs on Ctrl+Tab and Cmd+Option+arrows", () => {
    expect(resolveReviewShortcut(press("Tab", { ctrl: true }), "desktop")).toBe("next-tab");
    expect(resolveReviewShortcut(press("Tab", { ctrl: true, shift: true }), "desktop")).toBe(
      "prev-tab",
    );
    expect(resolveReviewShortcut(press("ArrowRight", { meta: true, alt: true }), "desktop")).toBe(
      "next-tab",
    );
    expect(resolveReviewShortcut(press("ArrowLeft", { meta: true, alt: true }), "desktop")).toBe(
      "prev-tab",
    );
  });

  it("closes on Cmd+W and moves sides on Cmd+\\", () => {
    expect(resolveReviewShortcut(press("w", { meta: true }), "desktop")).toBe("close-tab");
    expect(resolveReviewShortcut(press("\\", { meta: true }), "desktop")).toBe("other-group");
  });

  it("steps files on Option+J/K by key position, whatever character Option makes", () => {
    expect(resolveReviewShortcut(press("∆", { alt: true }, "KeyJ"), "desktop")).toBe("next-file");
    expect(resolveReviewShortcut(press("˚", { alt: true }, "KeyK"), "desktop")).toBe("prev-file");
  });

  it("works through findings and drafts on Option with a letter, the same in both apps", () => {
    const actions = {
      KeyN: "next-item",
      KeyP: "prev-item",
      KeyA: "accept",
      KeyX: "drop",
      KeyR: "edit",
      KeyV: "viewed-next",
      KeyO: "decision",
    } as const;
    for (const [code, action] of Object.entries(actions)) {
      for (const style of ["desktop", "browser"] as const) {
        expect(resolveReviewShortcut(press("å", { alt: true }, code), style)).toBe(action);
        expect(resolveReviewShortcut(press("a", {}, code), style)).toBeNull();
        expect(
          resolveReviewShortcut(press("a", { alt: true, shift: true }, code), style),
        ).toBeNull();
        expect(
          resolveReviewShortcut(press("a", { alt: true, ctrl: true }, code), style),
        ).toBeNull();
      }
    }
  });

  it("leaves plain typing and the app's own view shortcuts alone", () => {
    expect(resolveReviewShortcut(press("j", {}, "KeyJ"), "desktop")).toBeNull();
    expect(resolveReviewShortcut(press("w"), "desktop")).toBeNull();
    for (const e of [press("1", { meta: true }), press("]", { meta: true, shift: true })]) {
      expect(resolveReviewShortcut(e, "desktop")).toBeNull();
      expect(resolveTabShortcut(e, "review", "desktop")).not.toBeNull();
    }
  });
});

describe("isTextEntry", () => {
  const input = (type: string) => Object.assign(document.createElement("input"), { type });

  it("counts a text box, but not a checkbox left focused by a click", () => {
    expect(isTextEntry(input("text"))).toBe(true);
    expect(isTextEntry(document.createElement("textarea"))).toBe(true);
    expect(isTextEntry(input("checkbox"))).toBe(false);
  });
});

describe("resolveReviewShortcut in a browser", () => {
  it("leaves Cmd+Option+arrows and Cmd+W to Chrome", () => {
    expect(
      resolveReviewShortcut(press("ArrowRight", { meta: true, alt: true }), "browser"),
    ).toBeNull();
    expect(resolveReviewShortcut(press("w", { meta: true }, "KeyW"), "browser")).toBeNull();
  });

  it("cycles on Ctrl+Option+arrows and closes on Ctrl+Option+W", () => {
    const mods = { ctrl: true, alt: true };
    expect(resolveReviewShortcut(press("ArrowRight", mods), "browser")).toBe("next-tab");
    expect(resolveReviewShortcut(press("ArrowLeft", mods), "browser")).toBe("prev-tab");
    expect(resolveReviewShortcut(press("∑", mods, "KeyW"), "browser")).toBe("close-tab");
  });

  it("keeps Cmd+\\ and Option+J, which Chrome doesn't use", () => {
    expect(resolveReviewShortcut(press("\\", { meta: true }), "browser")).toBe("other-group");
    expect(resolveReviewShortcut(press("∆", { alt: true }, "KeyJ"), "browser")).toBe("next-file");
  });
});
