import { beforeEach, describe, expect, it } from "bun:test";
import { storageKeyFor } from "./sessionIds";
import {
  defaultState,
  loadState,
  pinnedTabId,
  type SurfaceState,
  stateAfterCloseTab,
  stateAfterOpenEditor,
  stateAfterOpenTeammates,
} from "./surfaceState";

/** A surface holding `count` terminal tabs, with the first one active. */
function withTabs(count: number): SurfaceState {
  const tabs = Array.from({ length: count }, (_, i) => ({
    id: `t${i}`,
    title: `Terminal ${i}`,
    kind: "terminal" as const,
    root: { kind: "leaf" as const, id: `p${i}` },
  }));
  return {
    tabs,
    activeTabId: tabs[0]?.id ?? "",
    focused: Object.fromEntries(tabs.map((t, i) => [t.id, `p${i}`])),
  };
}

describe("defaultState", () => {
  it('opens a shell tab for "terminal"', () => {
    const state = defaultState("terminal");
    expect(state.tabs).toHaveLength(1);
    expect(state.activeTabId).toBe(state.tabs[0]?.id ?? "");
  });

  it('opens nothing for "none"', () => {
    // A workspace's agent tab is supplied by its owner, so spawning a shell here
    // would be the extra tab the user has to close.
    expect(defaultState("none").tabs).toHaveLength(0);
  });
});

describe("loadState", () => {
  beforeEach(() => localStorage.clear());

  it('starts empty with nothing persisted, for "none"', () => {
    expect(loadState("ws:ws1", "none").tabs).toHaveLength(0);
  });

  it('starts with a shell with nothing persisted, for "terminal"', () => {
    expect(loadState("tab:terminal", "terminal").tabs).toHaveLength(1);
  });

  it("keeps tabs the user already had", () => {
    localStorage.setItem(storageKeyFor("ws:ws1"), JSON.stringify(withTabs(2)));
    expect(loadState("ws:ws1", "none").tabs).toHaveLength(2);
  });

  it('honours a persisted empty surface rather than reopening a shell, for "none"', () => {
    localStorage.setItem(storageKeyFor("ws:ws1"), JSON.stringify(withTabs(0)));
    expect(loadState("ws:ws1", "none").tabs).toHaveLength(0);
  });

  it("falls back to the default on malformed storage", () => {
    localStorage.setItem(storageKeyFor("ws:ws1"), "not json");
    expect(loadState("ws:ws1", "none").tabs).toHaveLength(0);
    expect(loadState("tab:terminal", "terminal").tabs).toHaveLength(1);
  });
});

describe("loadState order", () => {
  beforeEach(() => localStorage.clear());

  it("keeps a saved strip order and discards a malformed one", () => {
    const key = storageKeyFor("ws:ord");
    localStorage.setItem(key, JSON.stringify({ ...withTabs(1), order: ["pinned:a", "t0"] }));
    expect(loadState("ws:ord", "none").order).toEqual(["pinned:a", "t0"]);
    localStorage.setItem(key, JSON.stringify({ ...withTabs(1), order: "oops" }));
    expect(loadState("ws:ord", "none").order).toBeUndefined();
  });
});

describe("stateAfterCloseTab", () => {
  it("drops the tab and its focus entry", () => {
    const next = stateAfterCloseTab(withTabs(2), "t1", "none", []);
    expect(next.tabs.map((t) => t.id)).toEqual(["t0"]);
    expect(next.focused.t1).toBeUndefined();
  });

  it("keeps the saved strip order", () => {
    const prev = { ...withTabs(2), order: ["t1", "pinned:a", "t0"] };
    expect(stateAfterCloseTab(prev, "t0", "none", []).order).toEqual(prev.order);
  });

  it("moves the selection off a closed active tab", () => {
    const next = stateAfterCloseTab(withTabs(2), "t0", "none", []);
    expect(next.activeTabId).toBe("t1");
  });

  it("leaves the selection alone when a background tab closes", () => {
    const next = stateAfterCloseTab(withTabs(2), "t1", "none", []);
    expect(next.activeTabId).toBe("t0");
  });

  it('reopens a shell when the last tab closes, for "terminal"', () => {
    const next = stateAfterCloseTab(withTabs(1), "t0", "terminal", []);
    expect(next.tabs).toHaveLength(1);
  });

  it('leaves the surface empty when the last tab closes, for "none"', () => {
    // The bug this guards: respawning here made the extra terminal tab
    // unclosable — closing it just produced another one.
    const next = stateAfterCloseTab(withTabs(1), "t0", "none", [pinnedTabId("agent")]);
    expect(next.tabs).toHaveLength(0);
    expect(next.activeTabId).toBe(pinnedTabId("agent"));
  });

  it("leaves nothing selected when the last tab closes with no pinned tab", () => {
    const next = stateAfterCloseTab(withTabs(1), "t0", "none", []);
    expect(next.tabs).toHaveLength(0);
    expect(next.activeTabId).toBe("");
  });
});

describe("stateAfterOpenTeammates", () => {
  it("opens one tab, and goes back to it when asked again", () => {
    const opened = stateAfterOpenTeammates(withTabs(1));
    const tab = opened.tabs[1];
    expect(tab?.kind).toBe("teammates");
    expect(opened.activeTabId).toBe(tab?.id ?? "");
    const elsewhere = { ...opened, activeTabId: opened.tabs[0]?.id ?? "" };
    const again = stateAfterOpenTeammates(elsewhere);
    expect(again.tabs).toEqual(opened.tabs);
    expect(again.activeTabId).toBe(tab?.id ?? "");
  });
});

describe("stateAfterOpenEditor", () => {
  const FILE = { repoId: "wr-1", path: "src/a.ts" };

  // The same path in another of the repo's worktrees is a different file, so it
  // gets a tab of its own — and asking again finds that tab, not the primary's.
  it("gives a file in another worktree its own tab", () => {
    const primary = stateAfterOpenEditor(withTabs(1), FILE, "a.ts");
    const stacked = stateAfterOpenEditor(
      primary,
      { ...FILE, worktree: "/ws/web-api" },
      "a.ts · stack/api",
    );
    expect(stacked.tabs).toHaveLength(3);
    expect(stacked.tabs[2]).toMatchObject({ worktree: "/ws/web-api", title: "a.ts · stack/api" });

    const again = stateAfterOpenEditor(
      { ...stacked, activeTabId: "t0" },
      { ...FILE, worktree: "/ws/web-api" },
      "a.ts · stack/api",
    );
    expect(again.tabs).toHaveLength(3);
    expect(again.activeTabId).toBe(stacked.tabs[2]?.id);
  });

  it("opens a tab for a file nothing is editing yet, and selects it", () => {
    const next = stateAfterOpenEditor(withTabs(1), FILE, "a.ts");
    expect(next.tabs).toHaveLength(2);
    expect(next.tabs[1]).toMatchObject({ kind: "editor", ...FILE, title: "a.ts" });
    expect(next.activeTabId).toBe(next.tabs[1]?.id);
  });

  it("re-selects the tab already editing that file instead of opening a second", () => {
    const opened = stateAfterOpenEditor(withTabs(2), FILE, "a.ts");
    const elsewhere = { ...opened, activeTabId: "t0" };

    const next = stateAfterOpenEditor(elsewhere, FILE, "a.ts");

    expect(next.tabs).toHaveLength(3);
    expect(next.activeTabId).toBe(opened.activeTabId);
  });

  it("opens its own tab beside a diff tab for the same file", () => {
    // The diff and the editor answer different questions; both stay open.
    const withDiff: SurfaceState = {
      ...withTabs(1),
      tabs: [...withTabs(1).tabs, { id: "d0", title: "a.ts", kind: "diff", ...FILE }],
    };

    const next = stateAfterOpenEditor(withDiff, FILE, "a.ts");

    expect(next.tabs).toHaveLength(3);
    expect(next.activeTabId).not.toBe("d0");
  });

  it("returns the same state when that file's tab is already active", () => {
    const opened = stateAfterOpenEditor(withTabs(1), FILE, "a.ts");
    // Identity, not equality: a new object here re-fires the request effect that
    // asked for the tab, which asks for it again.
    expect(stateAfterOpenEditor(opened, FILE, "a.ts")).toBe(opened);
  });
});
