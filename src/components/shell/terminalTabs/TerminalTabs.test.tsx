import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { getViewedScope } from "../../../lib/attentionScope";
import { fileKey } from "../../../lib/fileDrafts";
import { resetPtyApi, stubPtyApi } from "../../../test/ptyApi";
import { mountForInteraction, waitFor } from "../../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../../test/sidecarApi";
import type { Pane } from "./paneTree";
import { sessionId, storageKeyFor } from "./sessionIds";
import type { SurfaceState } from "./surfaceState";

stubPtyApi({
  attachPty: async () => ({ scrollback: [], endOffset: 0 }),
  writePty: async () => {},
  resizePty: async () => {},
  killPty: async () => {},
  isPtyBusy: async () => false,
  onPtyOutput: async () => () => {},
  onPtyExit: async () => () => {},
  onPtyGrid: () => () => {},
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

describe("closing an editor tab", () => {
  const realConfirm = window.confirm;
  afterEach(() => {
    window.confirm = realConfirm;
  });

  /** Closes the surface's one editor tab and returns the files its owner was told of. */
  const closeEditor = async (dirty: boolean, confirmed: boolean) => {
    const asked: string[] = [];
    window.confirm = (message?: string) => {
      asked.push(message ?? "");
      return confirmed;
    };
    const closed: string[] = [];
    localStorage.setItem(
      storageKeyFor(SURFACE_KEY),
      JSON.stringify({
        tabs: [{ id: "e1", title: "notes.md", kind: "editor", repoId: "r1", path: "notes.md" }],
        activeTabId: "e1",
        focused: {},
      }),
    );
    const mounted = await mountForInteraction(
      createElement(TerminalTabs, {
        storageKey: SURFACE_KEY,
        initialTab: "none",
        renderFileEditor: () => createElement("textarea"),
        dirtyEditorKeys: new Set(dirty ? [fileKey("r1", "notes.md")] : []),
        onCloseEditor: (file) => closed.push(file.path),
      }),
    );
    unmount = mounted.unmount;
    const closeButton = () =>
      mounted.host.querySelector<HTMLButtonElement>('[aria-label="Close notes.md"]');
    closeButton()?.click();
    if (confirmed) await waitFor(() => closeButton() === null, "the tab to close");
    return { asked: asked.length, closed, open: closeButton() !== null };
  };

  it("tells the owner about a tab with nothing unsaved, without asking", async () => {
    expect(await closeEditor(false, true)).toEqual({ asked: 0, closed: ["notes.md"], open: false });
  });

  it("asks before closing one with unsaved edits, and keeps it on a no", async () => {
    expect(await closeEditor(true, false)).toEqual({ asked: 1, closed: [], open: true });
  });

  it("tells the owner once the user agrees to lose the edits", async () => {
    expect(await closeEditor(true, true)).toEqual({ asked: 1, closed: ["notes.md"], open: false });
  });
});

describe("showing two tabs at once", () => {
  const AGENT = { key: "agent", title: "Agent", sessionId: "agent-session" };

  const seeded: SurfaceState = {
    tabs: [
      { id: "t1", title: "One", kind: "terminal", root: pane("p1") },
      { id: "t2", title: "Two", kind: "terminal", root: pane("p2") },
      { id: "e1", title: "notes.md", kind: "editor", repoId: "r1", path: "notes.md" },
    ],
    activeTabId: "t1",
    focused: { t1: "p1", t2: "p2" },
  };

  async function mountSurface(state: SurfaceState = seeded, pinned: (typeof AGENT)[] = []) {
    localStorage.setItem(storageKeyFor(SURFACE_KEY), JSON.stringify(state));
    const mounted = await mountForInteraction(
      createElement(TerminalTabs, {
        storageKey: SURFACE_KEY,
        initialTab: "none",
        pinnedTabs: pinned,
        onClosePinned: () => {},
        renderFileEditor: () => createElement("textarea", { "data-editor": true }),
      }),
    );
    unmount = mounted.unmount;
    return mounted.host;
  }

  const saved = (): SurfaceState =>
    JSON.parse(localStorage.getItem(storageKeyFor(SURFACE_KEY)) ?? "{}");

  const body = (host: HTMLElement, id: string) =>
    host.querySelector<HTMLElement>(`[data-tab-body="${id}"]`);

  /** The titles in each strip, left (or top) strip first. */
  const strips = (host: HTMLElement) =>
    [...host.querySelectorAll("[data-tab-strip]")].map((strip) =>
      [...strip.querySelectorAll("div[draggable] > button:first-of-type")].map((b) =>
        b.textContent?.replace(/[●✎]/g, ""),
      ),
    );

  const showsStrips = (host: HTMLElement, expected: string[][]) =>
    waitFor(
      () => JSON.stringify(strips(host)) === JSON.stringify(expected),
      `the strips ${JSON.stringify(expected)}`,
    );

  const hasKeyboard = (host: HTMLElement, id: string) =>
    waitFor(
      () => body(host, id)?.contains(document.activeElement) === true,
      `${id} to have the keyboard`,
    );

  const dropZones = (host: HTMLElement) => [
    ...host.querySelectorAll<HTMLElement>("[data-tab-drop-zone]"),
  ];

  const click = (el: Element | null | undefined) =>
    el?.dispatchEvent(new MouseEvent("click", { bubbles: true }));

  const beside = (activeTabId: string): SurfaceState => ({
    ...seeded,
    activeTabId,
    split: {
      direction: "vertical",
      ratio: 0.5,
      second: ["e1"],
      otherActiveId: activeTabId === "e1" ? "t1" : "e1",
    },
  });

  const tabNamed = (host: HTMLElement, title: string) => {
    const tab = [...host.querySelectorAll("div[draggable]")].find((t) =>
      t.textContent?.includes(title),
    );
    if (!tab) throw new Error(`no tab ${title}`);
    return tab;
  };

  interface DragAt {
    x?: number;
    y?: number;
    altKey?: boolean;
  }

  function fire(el: Element, type: string, data: Map<string, string>, at: DragAt = {}) {
    const event = new Event(type, { bubbles: true, cancelable: true });
    const dataTransfer = {
      types: [...data.keys()],
      setData: (mime: string, value: string) => data.set(mime, value),
      getData: (mime: string) => data.get(mime) ?? "",
      effectAllowed: "",
      dropEffect: "",
    };
    Object.defineProperties(event, {
      clientX: { value: at.x ?? 0 },
      clientY: { value: at.y ?? 0 },
      altKey: { value: at.altKey ?? false },
      dataTransfer: { value: dataTransfer },
    });
    el.dispatchEvent(event);
    return dataTransfer;
  }

  /** Picks up a tab and returns the body drop zones, sized 100 by 100. */
  async function pickUp(host: HTMLElement, title: string) {
    const data = new Map<string, string>();
    fire(tabNamed(host, title), "dragstart", data);
    await waitFor(() => dropZones(host).length > 0, "the drop zones");
    const zones = dropZones(host);
    for (const zone of zones) {
      zone.getBoundingClientRect = () => new DOMRect(0, 0, 100, 100);
    }
    return { data, zones };
  }

  /** Drops on a zone that takes the tab, and returns the outline it showed. */
  async function dropOn(zone: HTMLElement | undefined, data: Map<string, string>, at: DragAt) {
    if (!zone) throw new Error("no drop zone");
    fire(zone, "dragover", data, at);
    const outline = () => zone.querySelector("[data-split-hint]");
    await waitFor(() => outline() !== null, "the outline");
    const hint = outline()?.getAttribute("data-split-hint");
    fire(zone, "drop", data, at);
    await waitFor(() => !zone.isConnected, "the drop zone to go");
    return hint;
  }

  const pressBackslash = () =>
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "\\", metaKey: true, bubbles: true }));

  it("splits on the half a tab is dropped on, without remounting the terminal", async () => {
    const host = await mountSurface();
    const terminal = body(host, "t1")?.querySelector(".xterm");
    expect(terminal).toBeTruthy();

    const { data, zones } = await pickUp(host, "One");
    const hint = await dropOn(zones[0], data, { x: 90, y: 10 });

    expect(hint).toBe("vertical-1");
    expect(strips(host)).toEqual([["Two", "notes.md"], ["One"]]);
    expect(body(host, "t1")?.querySelector(".xterm")).toBe(terminal as Element);
    expect(body(host, "t2")).toBeTruthy();
    expect(saved().split).toMatchObject({ direction: "vertical", second: ["t1"] });

    // Each body sits under its own strip, with the divider between them.
    const column = (el: Element | null) => (el as HTMLElement | null)?.style.gridColumn;
    const [left, right] = [...host.querySelectorAll("[data-tab-strip]")];
    expect(column(body(host, "t2"))).toBe(column(left ?? null));
    expect(column(body(host, "t1"))).toBe(column(right ?? null));
    expect(column(body(host, "t1"))).not.toBe(column(body(host, "t2")));
  });

  it("stacks the sides when Option is held, and accepts the copy it turns the drag into", async () => {
    const host = await mountSurface();
    const { data, zones } = await pickUp(host, "notes.md");
    const zone = zones[0] as HTMLElement;

    expect(fire(zone, "dragover", data, { x: 90, y: 10, altKey: true }).dropEffect).toBe("copy");
    const hint = await dropOn(zone, data, { x: 90, y: 10, altKey: true });

    expect(hint).toBe("horizontal-0");
    expect(strips(host)).toEqual([["notes.md"], ["One", "Two"]]);
    expect(saved().split?.direction).toBe("horizontal");
  });

  it("moves an editor across and back without losing what is in it", async () => {
    const host = await mountSurface({ ...seeded, activeTabId: "e1" });
    const editor = host.querySelector<HTMLTextAreaElement>("[data-editor]");
    if (!editor) throw new Error("no editor");
    editor.value = "typed";
    editor.focus();

    pressBackslash();
    await showsStrips(host, [["One", "Two"], ["notes.md"]]);
    await waitFor(() => !!body(host, "t2")?.querySelector(".xterm"), "the terminal beside it");
    await settle();
    expect(host.querySelector("[data-editor]")).toBe(editor);
    expect(document.activeElement).toBe(editor);

    pressBackslash();
    await showsStrips(host, [["One", "Two", "notes.md"]]);
    expect(host.querySelector("[data-editor]")).toBe(editor);
    expect(editor.value).toBe("typed");
  });

  it("drags a tab from one strip into the other", async () => {
    const host = await mountSurface({
      ...seeded,
      split: { direction: "vertical", ratio: 0.5, second: ["e1"], otherActiveId: "e1" },
    });
    const data = new Map<string, string>();
    fire(tabNamed(host, "Two"), "dragstart", data);
    await waitFor(() => dropZones(host).length > 0, "the drag");
    fire(tabNamed(host, "notes.md"), "dragover", data, { x: 1000 });
    await waitFor(
      () => tabNamed(host, "notes.md").querySelector(".bg-indigo-400") !== null,
      "the insertion mark",
    );
    fire(tabNamed(host, "notes.md"), "drop", data, { x: 1000 });

    await showsStrips(host, [["One"], ["notes.md", "Two"]]);
    await hasKeyboard(host, "t2");
  });

  it("folds when a side's last tab closes, leaving the other side mounted", async () => {
    const host = await mountSurface({
      ...seeded,
      split: { direction: "vertical", ratio: 0.5, second: ["e1"], otherActiveId: "e1" },
    });
    const terminal = body(host, "t1")?.querySelector(".xterm");

    click(host.querySelector('[aria-label="Close notes.md"]'));

    await showsStrips(host, [["One", "Two"]]);
    expect(body(host, "t1")?.querySelector(".xterm")).toBe(terminal as Element);
    expect(saved().split).toBeUndefined();
  });

  it("puts the agent beside the other tabs and brings both back", async () => {
    const host = await mountSurface(seeded, [AGENT]);
    const { data, zones } = await pickUp(host, "Agent");
    await dropOn(zones[0], data, { x: 10 });
    expect(strips(host)).toEqual([["Agent"], ["One", "Two", "notes.md"]]);

    unmount?.();
    const again = await mountSurface(saved(), [AGENT]);
    expect(strips(again)).toEqual([["Agent"], ["One", "Two", "notes.md"]]);
    await hasKeyboard(again, "pinned:agent");
  });

  it("gives the keyboard to an agent whose session comes back beside a file", async () => {
    const surface = (pinned: (typeof AGENT)[]) =>
      createElement(TerminalTabs, {
        storageKey: SURFACE_KEY,
        initialTab: "none",
        pinnedTabs: pinned,
        onClosePinned: () => {},
      });
    localStorage.setItem(
      storageKeyFor(SURFACE_KEY),
      JSON.stringify({
        ...seeded,
        split: { direction: "vertical", ratio: 0.5, second: ["pinned:agent"], otherActiveId: "" },
      }),
    );
    const mounted = await mountForInteraction(surface([]));
    unmount = mounted.unmount;
    expect(strips(mounted.host)).toEqual([["One", "Two", "notes.md"]]);

    mounted.rerender(surface([AGENT]));
    await showsStrips(mounted.host, [["One", "Two", "notes.md"], ["Agent"]]);
    await hasKeyboard(mounted.host, "pinned:agent");
  });

  it("offers no split for a surface's only tab", async () => {
    const host = await mountSurface({
      ...seeded,
      tabs: seeded.tabs.slice(0, 1),
    });
    const { data, zones } = await pickUp(host, "One");
    fire(zones[0] as HTMLElement, "dragover", data, { x: 90 });
    await settle();
    expect(host.querySelector("[data-split-hint]")).toBeNull();
    fire(zones[0] as HTMLElement, "drop", data, { x: 90 });
    await waitFor(() => dropZones(host).length === 0, "the drag to end");
    expect(strips(host)).toEqual([["One"]]);
  });

  it("moves a tab dropped on the other side, and ignores one dropped on its own", async () => {
    const host = await mountSurface(beside("t1"));
    const first = await pickUp(host, "Two");
    fire(first.zones[0] as HTMLElement, "dragover", first.data);
    await settle();
    expect(host.querySelector("[data-split-hint]")).toBeNull();

    expect(await dropOn(first.zones[1], first.data, {})).toBe("side");
    expect(strips(host)).toEqual([["One"], ["Two", "notes.md"]]);
  });

  it("puts the drop zones away when a drag is cancelled", async () => {
    const host = await mountSurface();
    const { data } = await pickUp(host, "Two");
    fire(tabNamed(host, "Two"), "dragend", data);
    await waitFor(() => dropZones(host).length === 0, "the drop zones to go");
    expect(strips(host)).toEqual([["One", "Two", "notes.md"]]);
  });

  it("acts on the side last clicked or focused", async () => {
    const host = await mountSurface(beside("t1"));
    (document.activeElement as HTMLElement | null)?.blur();
    body(host, "e1")?.dispatchEvent(new Event("pointerdown", { bubbles: true }));
    await waitFor(() => saved().activeTabId === "e1", "the click to choose the file's side");

    body(host, "t1")?.querySelector("textarea")?.focus();
    await waitFor(() => saved().activeTabId === "t1", "the focus to choose the terminal's side");

    host.querySelector<HTMLElement>("[data-editor]")?.focus();
    await waitFor(() => saved().activeTabId === "e1", "the focus to choose the file's side");
    pressBackslash();
    await showsStrips(host, [["One", "Two", "notes.md"]]);
  });

  it("keeps Cmd+\\ working after it moves the tab button that had focus", async () => {
    const host = await mountSurface({ ...seeded, activeTabId: "e1" });
    tabNamed(host, "notes.md").querySelector("button")?.focus();
    pressBackslash();
    await showsStrips(host, [["One", "Two"], ["notes.md"]]);
    await waitFor(() => host.contains(document.activeElement), "the surface to keep the keyboard");
    pressBackslash();
    await showsStrips(host, [["One", "Two", "notes.md"]]);
  });

  it("gives the keyboard to an agent already showing when its tab is clicked", async () => {
    const host = await mountSurface(
      {
        ...seeded,
        split: {
          direction: "vertical",
          ratio: 0.5,
          second: ["pinned:agent"],
          otherActiveId: "pinned:agent",
        },
      },
      [AGENT],
    );
    body(host, "t1")?.querySelector("textarea")?.focus();
    await hasKeyboard(host, "t1");
    click(tabNamed(host, "Agent").querySelector("button"));
    await hasKeyboard(host, "pinned:agent");
  });

  it("opens a new terminal on the side whose + is pressed", async () => {
    const host = await mountSurface(beside("t1"));
    click(host.querySelectorAll('[aria-label="New tab"]')[1]);
    await showsStrips(host, [
      ["One", "Two"],
      ["notes.md", "Terminal 3"],
    ]);
  });

  it("counts the sessions on both sides as in view", async () => {
    const host = await mountSurface(
      {
        ...seeded,
        split: {
          direction: "vertical",
          ratio: 0.5,
          second: ["pinned:agent"],
          otherActiveId: "pinned:agent",
        },
      },
      [AGENT],
    );
    const inView = (key: string) => getViewedScope().sessionKeys.has(key);
    const shell = sessionId(SURFACE_KEY, "t1", "p1");
    await waitFor(() => inView(shell) && inView("agent-session"), "both sessions to be in view");

    click(host.querySelector('[aria-label="End Agent"]'));
    await waitFor(() => !inView("agent-session"), "the closed one to drop out");
  });

  it("resizes the sides, leaving the strips out of a stacked split", async () => {
    const drag = async (state: SurfaceState, at: { x: number; y: number }) => {
      const host = await mountSurface(state);
      const divider = host.querySelector<HTMLElement>(".cursor-col-resize, .cursor-row-resize");
      const grid = divider?.parentElement;
      if (!divider || !grid) throw new Error("no divider");
      grid.getBoundingClientRect = () => new DOMRect(0, 0, 200, 220);
      for (const strip of host.querySelectorAll("[data-tab-strip]")) {
        Object.defineProperty(strip, "offsetHeight", { value: 10 });
      }
      divider.setPointerCapture = () => {};
      divider.hasPointerCapture = () => true;
      const send = (type: string) =>
        divider.dispatchEvent(
          new PointerEvent(type, { bubbles: true, pointerId: 1, clientX: at.x, clientY: at.y }),
        );
      send("pointerdown");
      send("pointermove");
      await waitFor(() => saved().split?.ratio !== 0.5, "the new ratio");
      unmount?.();
      unmount = null;
      return saved().split?.ratio;
    };
    const split = { ratio: 0.5, second: ["e1"], otherActiveId: "e1" };
    expect(
      await drag({ ...seeded, split: { ...split, direction: "vertical" } }, { x: 60, y: 0 }),
    ).toBeCloseTo(0.3);
    expect(
      await drag({ ...seeded, split: { ...split, direction: "horizontal" } }, { x: 0, y: 70 }),
    ).toBeCloseTo(0.3);
  });
});

describe("the teammates tab", () => {
  it("opens when asked, with the body it is given", async () => {
    let opened = 0;
    const mounted = await mountForInteraction(
      createElement(TerminalTabs, {
        storageKey: SURFACE_KEY,
        openTeammates: true,
        onTeammatesOpened: () => opened++,
        renderTeammates: () => "TEAM BODY",
      }),
    );
    unmount = mounted.unmount;
    await waitFor(() => !!mounted.host.textContent?.includes("TEAM BODY"), "the tab's body");
    expect(opened).toBeGreaterThan(0);
  });
});

afterAll(resetSidecarApi);
