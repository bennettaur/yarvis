import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import type { KeepAwakeStatus } from "../../lib/keepAwake";
import { actAsDesktopApp } from "../../test/desktopApp";
import { mountForInteraction, renderToHtml, textOf, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import NavRail from "./NavRail";
import type { Tab } from "./nav";

const noop = () => {};

const UNSUPPORTED: KeepAwakeStatus = {
  supported: false,
  on: false,
  forHeadsDown: false,
  active: false,
};

/** Answers the Keep awake button's requests with `status`, after applying any PUT's switch. */
function serveKeepAwake(start: KeepAwakeStatus) {
  let status = start;
  const puts: unknown[] = [];
  const answered = { count: 0 };
  stubSidecarApi({
    sidecarFetch: async (_path: string, init?: RequestInit) => {
      answered.count += 1;
      if (init?.method === "PUT") {
        const body = JSON.parse(String(init.body)) as { on: boolean };
        puts.push(body);
        status = { ...status, on: body.on, active: body.on || status.forHeadsDown };
      }
      return new Response(JSON.stringify(status));
    },
  });
  return { puts, answered };
}

// The rail's Keep awake button asks the server on mount, so every test answers it.
beforeEach(() => {
  serveKeepAwake(UNSUPPORTED);
});
afterAll(resetSidecarApi);

const rail = (showHints: boolean) => (
  <NavRail
    tab="chat"
    onTabChange={noop}
    onOpenOmniChat={noop}
    onOpenClipboard={noop}
    onOpenShortcuts={noop}
    onOpenSetupGuide={noop}
    onStartTour={noop}
    attentionPending={false}
    showHints={showHints}
  />
);

describe("NavRail", () => {
  it("labels each shortcut-bearing button while the modifier is held", async () => {
    const text = textOf(await renderToHtml(rail(true), 0));
    // The nine digit targets plus the cheat sheet's slash.
    expect(text).toBe("123456789/");
  });

  it("shows no labels otherwise", async () => {
    expect(textOf(await renderToHtml(rail(false), 0))).toBe("");
  });

  it("names the chord in every button's tooltip, held or not", async () => {
    const restore = actAsDesktopApp();
    try {
      const html = await renderToHtml(rail(false), 0);
      expect(html).toContain('title="Chat (⌘1)"');
      expect(html).toContain('title="Keyboard shortcuts (⌘/)"');
      // The pinned-bottom tabs have no digit, so their tooltip stays bare.
      expect(html).toContain('title="Settings"');
    } finally {
      restore();
    }
  });

  it("names the Ctrl+Option view chords in a browser, where Chrome keeps Cmd+digit", async () => {
    const html = await renderToHtml(rail(false), 0);
    expect(html).toContain('title="Chat (⌃⌥1)"');
    expect(html).toContain('title="Keyboard shortcuts (⌘/)"');
  });
});

describe("NavRail attention dots", () => {
  const button = async (waiting: Partial<Record<Tab, number>>, id: Tab) => {
    const { host, unmount } = await mountForInteraction(
      <NavRail
        tab="chat"
        onTabChange={noop}
        onOpenOmniChat={noop}
        onOpenClipboard={noop}
        onOpenShortcuts={noop}
        onOpenSetupGuide={noop}
        onStartTour={noop}
        attentionPending={false}
        waiting={waiting}
      />,
      0,
    );
    const found = host.querySelector(`[data-tour="${id}"]`);
    const read = {
      name: found?.getAttribute("aria-label"),
      dot: found?.querySelector(".bg-amber-400") !== null,
    };
    unmount();
    return read;
  };

  it("marks a page with something waiting, in words as well as a dot", async () => {
    expect(await button({ "heads-down": 1 }, "heads-down")).toEqual({
      name: "Heads down — 1 item needs your attention",
      dot: true,
    });
    expect((await button({ "heads-down": 2 }, "heads-down")).name).toBe(
      "Heads down — 2 items need your attention",
    );
  });

  it("leaves every other page unmarked", async () => {
    expect(await button({ "heads-down": 1 }, "chat")).toEqual({ name: "Chat", dot: false });
    expect(await button({}, "heads-down")).toEqual({ name: "Heads down", dot: false });
  });
});

describe("NavRail Help", () => {
  let cleanup: (() => void) | null = null;
  afterEach(() => {
    cleanup?.();
    cleanup = null;
  });

  async function mountRail() {
    const calls: string[] = [];
    const { host, unmount } = await mountForInteraction(
      <NavRail
        tab="chat"
        onTabChange={noop}
        onOpenOmniChat={() => calls.push("omnichat")}
        onOpenClipboard={noop}
        onOpenShortcuts={noop}
        onOpenSetupGuide={() => calls.push("setup")}
        onStartTour={() => calls.push("tour")}
        attentionPending={false}
      />,
      0,
    );
    cleanup = unmount;
    const help = host.querySelector<HTMLButtonElement>('[data-tour="help"]');
    if (!help) throw new Error("no Help button");
    const item = (label: string) =>
      [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith(label));
    return { host, help, item, calls };
  }

  const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

  it("opens a panel of three choices without claiming to be the current page", async () => {
    const { help, item } = await mountRail();
    expect(help.getAttribute("aria-expanded")).toBe("false");
    help.click();
    await flush();
    expect(help.getAttribute("aria-expanded")).toBe("true");
    expect(help.getAttribute("aria-current")).toBeNull();
    expect(item("Setup guide")).toBeDefined();
    expect(item("Tour the app")).toBeDefined();
    expect(item("Ask Yarvis")).toBeDefined();
  });

  it("runs the picked choice and closes", async () => {
    const { help, item, calls } = await mountRail();
    for (const [label, call] of [
      ["Setup guide", "setup"],
      ["Tour the app", "tour"],
      ["Ask Yarvis", "omnichat"],
    ]) {
      help.click();
      await flush();
      item(label)?.click();
      await flush();
      expect(calls[calls.length - 1]).toBe(call);
      expect(help.getAttribute("aria-expanded")).toBe("false");
    }
  });

  it("closes on Esc and on a click elsewhere", async () => {
    const { help } = await mountRail();
    help.click();
    await flush();
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await flush();
    expect(help.getAttribute("aria-expanded")).toBe("false");

    help.click();
    await flush();
    document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    await flush();
    expect(help.getAttribute("aria-expanded")).toBe("false");
  });
});

describe("NavRail Keep awake", () => {
  let cleanup: (() => void) | null = null;
  afterEach(() => {
    cleanup?.();
    cleanup = null;
  });

  async function mountRail() {
    const { host, unmount } = await mountForInteraction(rail(false), 0);
    cleanup = unmount;
    const button = () => host.querySelector<HTMLButtonElement>('[data-tour="keep-awake"]');
    return { button };
  }

  it("is hidden on a server that can't keep its machine awake", async () => {
    const { answered } = serveKeepAwake(UNSUPPORTED);
    const { button } = await mountRail();
    await waitFor(() => answered.count > 0, "the status request");
    // One more turn, for the answer to render.
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(button()).toBeNull();
  });

  it("switches the server's keep-awake on and off, and shows where it stands", async () => {
    const { puts } = serveKeepAwake({ ...UNSUPPORTED, supported: true });
    const { button } = await mountRail();
    await waitFor(() => button() !== null, "the Keep awake button");
    expect(button()?.getAttribute("aria-pressed")).toBe("false");
    expect(button()?.title).toBe("Keep awake: off");

    button()?.click();
    await waitFor(() => button()?.getAttribute("aria-pressed") === "true", "the switch to turn on");
    expect(button()?.title).toBe("Keep awake: on: this Mac won't sleep while idle");

    button()?.click();
    await waitFor(
      () => button()?.getAttribute("aria-pressed") === "false",
      "the switch to turn off",
    );
    expect(puts).toEqual([{ on: true }, { on: false }]);
  });

  it("lights up while heads-down mode keeps the Mac awake with the switch off", async () => {
    serveKeepAwake({ supported: true, on: false, forHeadsDown: true, active: true });
    const { button } = await mountRail();
    await waitFor(() => button() !== null, "the Keep awake button");
    expect(button()?.getAttribute("aria-pressed")).toBe("true");
    expect(button()?.title).toBe("Keep awake: on while heads-down mode runs");
  });
});
