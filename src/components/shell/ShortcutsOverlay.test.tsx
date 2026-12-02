import { describe, expect, it } from "bun:test";
import { actAsDesktopApp } from "../../test/desktopApp";
import { renderToHtml, textOf } from "../../test/render";
import ShortcutsOverlay from "./ShortcutsOverlay";
import { SHORTCUT_GROUPS } from "./shortcuts";

describe("ShortcutsOverlay", () => {
  it("renders nothing while closed", async () => {
    const html = await renderToHtml(<ShortcutsOverlay open={false} onClose={() => {}} />, 0);
    expect(html).toBe("");
  });

  it("lists every catalogued shortcut in the desktop app", async () => {
    const restore = actAsDesktopApp();
    try {
      const text = textOf(await renderToHtml(<ShortcutsOverlay open onClose={() => {}} />, 0));
      for (const group of SHORTCUT_GROUPS) {
        expect(text).toContain(group.title);
        for (const shortcut of group.shortcuts) {
          expect(text).toContain(shortcut.description);
        }
      }
      expect(text).toContain("⌘1");
    } finally {
      restore();
    }
  });

  it("shows the browser chords in a browser, and leaves out the desktop-only ones", async () => {
    const text = textOf(await renderToHtml(<ShortcutsOverlay open onClose={() => {}} />, 0));
    expect(text).toContain("⌃⌥1");
    expect(text).toContain("⌃⌥=");
    expect(text).not.toContain("⌘1");
    expect(text).not.toContain("Summon Omni Chat");
  });
});
