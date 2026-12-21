import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { resetPtyApi, stubPtyApi } from "../../../test/ptyApi";
import { mountForInteraction } from "../../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../../test/sidecarApi";
import type { Pane } from "./paneTree";
import { storageKeyFor } from "./sessionIds";
import type { SurfaceState } from "./surfaceState";

stubPtyApi({
  attachPty: async () => ({ scrollback: [], endOffset: 0 }),
  writePty: async () => {},
  resizePty: async () => {},
  killPty: async () => {},
  isPtyBusy: async () => false,
  onPtyOutput: async () => () => {},
  onPtyExit: async () => () => {},
});
afterAll(resetPtyApi);

stubSidecarApi({
  sidecarFetch: async () => new Response("[]", { headers: { "content-type": "application/json" } }),
  streamSSE: async function* () {},
});

const { default: TerminalTabs } = await import("./TerminalTabs");

const SURFACE_KEY = "ws:dimtest";

/** Class of the wash laid over an unfocused pane; see `PaneTreeView`. */
const DIM_CLASS = "bg-zinc-950/40";

const settle = () => new Promise((resolve) => setTimeout(resolve, 50));

const terminalTab = (root: Pane, focused: string | null): SurfaceState => ({
  tabs: [{ id: "t1", title: "Terminal", kind: "terminal", root }],
  activeTabId: "t1",
  focused: focused ? { t1: focused } : {},
});

const split = (first: Pane, second: Pane): Pane => ({
  kind: "split",
  direction: "vertical",
  first,
  second,
});

const pane = (id: string): Pane => ({ kind: "leaf", id });

let unmount: (() => void) | null = null;
/** Set when this file installed the IntersectionObserver stub, so it can undo it. */
let installedObserver = false;

/** xterm's accessibility manager constructs one on open, and happy-dom has none. */
class NoopIntersectionObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
  takeRecords() {
    return [];
  }
}

const globalWithObserver = globalThis as { IntersectionObserver?: unknown };

async function mountTabs(state: SurfaceState): Promise<HTMLElement> {
  localStorage.setItem(storageKeyFor(SURFACE_KEY), JSON.stringify(state));
  const mounted = await mountForInteraction(
    createElement(TerminalTabs, { storageKey: SURFACE_KEY }),
  );
  unmount = mounted.unmount;
  return mounted.host;
}

/** Pane ids whose wrapper carries the wash, in document order. */
const dimmedPaneIds = (host: HTMLElement) =>
  [...host.querySelectorAll(`[class~="${DIM_CLASS}"]`)].map(
    (wash) => wash.closest("[data-pane-id]")?.getAttribute("data-pane-id") ?? "?",
  );

beforeEach(() => {
  localStorage.clear();
  if (!globalWithObserver.IntersectionObserver) {
    globalWithObserver.IntersectionObserver = NoopIntersectionObserver;
    installedObserver = true;
  }
});

afterEach(() => {
  unmount?.();
  unmount = null;
});

afterAll(() => {
  // Another file may assert on the absence of one, which is production code's
  // own feature-detect (`useExpandOnApproach`).
  if (installedObserver) globalWithObserver.IntersectionObserver = undefined;
});

describe("split pane dimming", () => {
  it("washes every pane in a split but the one clicked into", async () => {
    const host = await mountTabs(
      terminalTab(split(pane("pA"), split(pane("pB"), pane("pC"))), "pA"),
    );

    host
      .querySelector('[data-pane-id="pB"]')
      ?.dispatchEvent(new MouseEvent("mousedown", { bubbles: true }));
    await settle();

    expect(dimmedPaneIds(host)).toEqual(["pA", "pC"]);
  });

  it("lets a click through to the pane under the wash", async () => {
    const host = await mountTabs(terminalTab(split(pane("pA"), pane("pB")), "pA"));

    const wash = host.querySelector(`[class~="${DIM_CLASS}"]`);
    // happy-dom has no hit testing, so the class is the only evidence available
    // that the wash does not swallow the mousedown that focuses the pane.
    expect(wash?.className ?? "").toContain("pointer-events-none");
  });

  it("does not wash a tab's only pane, even with no pane focused", async () => {
    const host = await mountTabs(terminalTab(pane("pA"), null));

    expect(dimmedPaneIds(host)).toEqual([]);
  });

  it("washes one pane when the persisted focus names a pane that is gone", async () => {
    const host = await mountTabs(terminalTab(split(pane("pA"), pane("pB")), "stale"));

    // Focus snaps back to the tree's first leaf, so the wash lands on the other.
    expect(dimmedPaneIds(host)).toEqual(["pB"]);
  });

  it("clears the wash when closing a pane collapses the split", async () => {
    const host = await mountTabs(terminalTab(split(pane("pA"), pane("pB")), "pA"));

    const closeButtons = host.querySelectorAll('[aria-label="Close pane"]');
    expect(closeButtons).toHaveLength(2);
    closeButtons[0]?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    await settle();

    expect(host.querySelectorAll("[data-pane-id]")).toHaveLength(1);
    expect(dimmedPaneIds(host)).toEqual([]);
  });
});

describe("tab reordering", () => {
  const regularTab = (id: string, title: string): SurfaceState["tabs"][number] => ({
    id,
    title,
    kind: "terminal",
    root: pane(`p-${id}`),
  });

  /** Fires one drag event carrying a dataTransfer, which happy-dom doesn't build. */
  function fireDrag(el: Element, type: string, data: Map<string, string>, clientX = 0) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    Object.defineProperty(event, "clientX", { value: clientX });
    Object.defineProperty(event, "dataTransfer", {
      value: {
        types: [...data.keys()],
        setData: (mime: string, value: string) => data.set(mime, value),
        getData: (mime: string) => data.get(mime) ?? "",
        effectAllowed: "",
        dropEffect: "",
      },
    });
    el.dispatchEvent(event);
  }

  const stripTitles = (host: HTMLElement) =>
    [...host.querySelectorAll<HTMLElement>("div[draggable] > button:first-of-type")].map((b) =>
      b.textContent?.replace("●", ""),
    );

  it("lets a pinned tab be dragged past regular tabs and remembers it", async () => {
    localStorage.setItem(
      storageKeyFor(SURFACE_KEY),
      JSON.stringify({
        tabs: [regularTab("t1", "One"), regularTab("t2", "Two")],
        activeTabId: "t1",
        focused: {},
      } satisfies SurfaceState),
    );
    const mounted = await mountForInteraction(
      createElement(TerminalTabs, {
        storageKey: SURFACE_KEY,
        pinnedTabs: [{ key: "agent", title: "Agent", sessionId: "agent-session" }],
        onClosePinned: () => {},
      }),
    );
    unmount = mounted.unmount;
    const host = mounted.host;
    expect(stripTitles(host)).toEqual(["Agent", "One", "Two"]);

    const [agent, , two] = [...host.querySelectorAll("div[draggable]")];
    if (!agent || !two) throw new Error("tabs not rendered");
    const data = new Map<string, string>();
    fireDrag(agent, "dragstart", data);
    fireDrag(two, "dragover", data, 1000);
    // A browser renders between dragover and drop; the drop reads that state.
    await settle();
    fireDrag(two, "drop", data, 1000);
    await settle();

    expect(stripTitles(host)).toEqual(["One", "Two", "Agent"]);
    const saved = JSON.parse(localStorage.getItem(storageKeyFor(SURFACE_KEY)) ?? "{}");
    expect(saved.order).toEqual(["t1", "t2", "pinned:agent"]);
    expect(saved.tabs.map((t: { id: string }) => t.id)).toEqual(["t1", "t2"]);
  });
});

describe("tab reordering across changes", () => {
  const regularTab = (id: string, title: string): SurfaceState["tabs"][number] => ({
    id,
    title,
    kind: "terminal",
    root: pane(`p-${id}`),
  });
  const agentTab = { key: "agent", title: "Agent", sessionId: "agent-session" };

  function fireDrag(el: Element, type: string, data: Map<string, string>, clientX = 0) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    Object.defineProperty(event, "clientX", { value: clientX });
    Object.defineProperty(event, "dataTransfer", {
      value: {
        types: [...data.keys()],
        setData: (mime: string, value: string) => data.set(mime, value),
        getData: (mime: string) => data.get(mime) ?? "",
        effectAllowed: "",
        dropEffect: "",
      },
    });
    el.dispatchEvent(event);
  }

  const stripTitles = (host: HTMLElement) =>
    [...host.querySelectorAll<HTMLElement>("div[draggable] > button:first-of-type")].map((b) =>
      b.textContent?.replace("●", ""),
    );

  const savedOrder = () =>
    JSON.parse(localStorage.getItem(storageKeyFor(SURFACE_KEY)) ?? "{}").order;

  async function drag(host: HTMLElement, from: number, to: number) {
    const tabs = [...host.querySelectorAll("div[draggable]")];
    const source = tabs[from];
    const target = tabs[to];
    if (!source || !target) throw new Error("tabs not rendered");
    const data = new Map<string, string>();
    fireDrag(source, "dragstart", data);
    fireDrag(target, "dragover", data, 1000);
    await settle();
    fireDrag(target, "drop", data, 1000);
    await settle();
  }

  const seed = () =>
    localStorage.setItem(
      storageKeyFor(SURFACE_KEY),
      JSON.stringify({
        tabs: [regularTab("t1", "One"), regularTab("t2", "Two")],
        activeTabId: "t1",
        focused: {},
      } satisfies SurfaceState),
    );

  it("keeps the saved order when a new tab is opened", async () => {
    seed();
    const mounted = await mountForInteraction(
      createElement(TerminalTabs, {
        storageKey: SURFACE_KEY,
        pinnedTabs: [agentTab],
        onClosePinned: () => {},
      }),
    );
    unmount = mounted.unmount;
    await drag(mounted.host, 0, 2);
    expect(stripTitles(mounted.host)).toEqual(["One", "Two", "Agent"]);

    mounted.host
      .querySelector<HTMLElement>('button[aria-label="New tab"]')
      ?.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    await settle();

    expect(stripTitles(mounted.host)).toEqual(["One", "Two", "Agent", "Terminal 3"]);
    expect(savedOrder()).toEqual(["t1", "t2", "pinned:agent"]);
  });

  it("returns a pinned tab to its saved place after it was absent during a drag", async () => {
    seed();
    const withAgent = (pinned: (typeof agentTab)[]) =>
      createElement(TerminalTabs, {
        storageKey: SURFACE_KEY,
        pinnedTabs: pinned,
        onClosePinned: () => {},
      });
    const mounted = await mountForInteraction(withAgent([agentTab]));
    unmount = mounted.unmount;
    await drag(mounted.host, 0, 2);
    expect(savedOrder()).toEqual(["t1", "t2", "pinned:agent"]);

    mounted.rerender(withAgent([]));
    await settle();
    expect(stripTitles(mounted.host)).toEqual(["One", "Two"]);
    await drag(mounted.host, 0, 1);
    expect(stripTitles(mounted.host)).toEqual(["Two", "One"]);

    mounted.rerender(withAgent([agentTab]));
    await settle();
    expect(stripTitles(mounted.host)).toEqual(["Two", "One", "Agent"]);
    expect(savedOrder()).toEqual(["t2", "t1", "pinned:agent"]);
  });
});

afterAll(resetSidecarApi);
