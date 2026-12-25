import { beforeEach, describe, expect, it } from "bun:test";
import { storageKeyFor } from "./sessionIds";
import {
  loadState,
  type SurfaceState,
  stateAfterCloseTab,
  stateAfterOpenEditor,
} from "./surfaceState";
import {
  closeInSplit,
  dropOnTab,
  moveActiveToOtherSide,
  moveToSide,
  parseSplit,
  selectTab,
  setSplitRatio,
  viewOf,
} from "./tabSplit";

const AGENT = "pinned:agent";

function surface(ids: string[], activeTabId = ids[0] ?? ""): SurfaceState {
  return {
    tabs: ids.map((id) => ({
      id,
      title: id,
      kind: "terminal" as const,
      root: { kind: "leaf" as const, id: `p-${id}` },
    })),
    activeTabId,
    focused: {},
  };
}

/** Each side as "tabs, the one showing in brackets", the focused side starred. */
function shape(state: SurfaceState, pinned: string[] = []): string[] {
  const view = viewOf(state, pinned);
  return view.sides.map(
    (side, i) =>
      `${view.split && view.focusedSide === i ? "*" : ""}${side.ids
        .map((id) => (id === side.activeId ? `[${id}]` : id))
        .join(" ")}`,
  );
}

describe("splitting", () => {
  it("puts the tab on the side asked for and keeps the one that was showing", () => {
    expect(shape(moveToSide(surface(["a", "b", "c"]), "c", 1, []))).toEqual(["[a] b", "*[c]"]);
    expect(shape(moveToSide(surface(["a", "b", "c"]), "c", 0, []))).toEqual(["*[c]", "[a] b"]);
  });

  it("shows a neighbour when the tab showing is the one moved", () => {
    expect(shape(moveToSide(surface(["a", "b", "c"], "b"), "b", 1, []))).toEqual(["a [c]", "*[b]"]);
  });

  it("stacks the sides when asked to", () => {
    const split = moveToSide(surface(["a", "b"]), "b", 1, [], "horizontal");
    expect(viewOf(split, []).split?.direction).toBe("horizontal");
  });

  it("leaves a lone tab alone", () => {
    const one = surface(["a"]);
    expect(moveToSide(one, "a", 1, [])).toBe(one);
    expect(moveActiveToOtherSide(one, [])).toBe(one);
  });

  it("splits a pinned tab from the rest", () => {
    expect(shape(moveToSide(surface(["a", "b"]), AGENT, 1, [AGENT]), [AGENT])).toEqual([
      "[a] b",
      `*[${AGENT}]`,
    ]);
  });
});

describe("moving between sides", () => {
  const split = () => moveToSide(surface(["a", "b", "c"]), "c", 1, []);

  it("moves the focused tab back and forth, folding when a side empties", () => {
    const back = moveActiveToOtherSide(split(), []);
    expect(shape(back)).toEqual(["a b [c]"]);
    expect(back.split).toBeUndefined();
  });

  it("keeps the direction when a tab joins an existing side", () => {
    const stacked = moveToSide(surface(["a", "b", "c"]), "c", 1, [], "horizontal");
    const joined = moveToSide(stacked, "a", 1, [], "vertical");
    expect(joined.split?.direction).toBe("horizontal");
    expect(shape(joined)).toEqual(["[b]", "*[a] c"]);
  });

  it("drops a tab in place in the other strip", () => {
    const moved = dropOnTab(split(), "a", "c", "after", []);
    expect(shape(moved)).toEqual(["[b]", "*c [a]"]);
    expect(moved.order).toEqual(["b", "c", "a"]);
  });

  it("moves a tab across even when the overall order stays the same", () => {
    expect(shape(dropOnTab(split(), "b", "c", "before", []))).toEqual(["[a]", "*[b] c"]);
  });

  it("folds when a side's last tab is dropped into the other strip", () => {
    expect(shape(dropOnTab(split(), "c", "a", "before", []))).toEqual(["[c] a b"]);
  });

  it("reorders within a side without changing what shows", () => {
    expect(shape(dropOnTab(split(), "a", "b", "after", []))).toEqual(["b [a]", "*[c]"]);
  });

  it("ignores a tab this surface doesn't have", () => {
    const state = split();
    expect(moveToSide(state, "elsewhere", 0, [])).toBe(state);
    expect(dropOnTab(state, "elsewhere", "a", "before", [])).toBe(state);
  });
});

describe("selecting and opening", () => {
  it("shows a tab on its own side and leaves the other side as it was", () => {
    const split = moveToSide(surface(["a", "b", "c"]), "c", 1, []);
    expect(shape(selectTab(split, "b"))).toEqual(["*a [b]", "[c]"]);
  });

  it("opens a file on the focused side", () => {
    const split = moveToSide(surface(["a", "b"]), "b", 1, []);
    const opened = stateAfterOpenEditor(split, { repoId: "r", path: "x.ts" }, "x.ts");
    const id = opened.activeTabId;
    expect(shape(opened)).toEqual(["[a]", `*b [${id}]`]);
  });
});

describe("closing", () => {
  const close = (state: SurfaceState, id: string, pinned: string[] = []) =>
    stateAfterCloseTab(state, id, "none", pinned);

  it("shows another tab of the same side", () => {
    let state = moveToSide(surface(["a", "b", "c"]), "c", 1, []);
    state = moveToSide(state, "b", 1, []);
    expect(shape(close(state, "b"))).toEqual(["[a]", "*[c]"]);
  });

  it("shows the side's first tab when several are left", () => {
    let state = moveToSide(surface(["a", "b", "c", "d"]), "b", 1, []);
    state = moveToSide(moveToSide(state, "c", 1, []), "d", 1, []);
    expect(shape(close(state, "d"))).toEqual(["[a]", "*[b] c"]);
  });

  it("keeps the agent's side when the agent closes beside another tab there", () => {
    let state = moveToSide(surface(["a", "b"]), "b", 1, [AGENT]);
    state = moveToSide(state, AGENT, 1, [AGENT]);
    expect(shape(closeInSplit(state, AGENT, [AGENT]))).toEqual(["[a]", "*[b]"]);
  });

  it("folds when a side's last tab closes, showing what the other side had", () => {
    const state = close(moveToSide(surface(["a", "b", "c"], "b"), "c", 1, []), "c");
    expect(state.split).toBeUndefined();
    expect(shape(state)).toEqual(["a [b]"]);
  });

  it("falls back to the agent when the last file beside it closes", () => {
    const state = close(moveToSide(surface(["a"]), "a", 1, [AGENT]), "a", [AGENT]);
    expect(state.split).toBeUndefined();
    expect(shape(state, [AGENT])).toEqual([`[${AGENT}]`]);
  });

  it("folds when the agent's side has nothing else", () => {
    const split = moveToSide(surface(["a", "b"]), AGENT, 1, [AGENT]);
    const state = closeInSplit(split, AGENT, [AGENT]);
    expect(state.split).toBeUndefined();
    expect(shape(state)).toEqual(["[a] b"]);
  });

  it("opens a fresh shell when a terminal surface loses its last tab", () => {
    expect(stateAfterCloseTab(surface(["a"]), "a", "terminal", []).tabs).toHaveLength(1);
  });
});

describe("a pinned tab whose session is away", () => {
  const split = moveToSide(surface(["a", "b"]), AGENT, 1, [AGENT]);

  it("folds the view until the session is back", () => {
    expect(shape(split, [])).toEqual(["[a] b"]);
    expect(shape(split, [AGENT])).toEqual(["[a] b", `*[${AGENT}]`]);
  });

  it("lets the folded view be split another way", () => {
    expect(shape(moveToSide(split, "b", 1, []))).toEqual(["[a]", "*[b]"]);
  });
});

describe("what is stored", () => {
  beforeEach(() => localStorage.clear());

  it("brings the split back", () => {
    const state = setSplitRatio(moveToSide(surface(["a", "b"]), "b", 1, [], "horizontal"), 0.3);
    localStorage.setItem(storageKeyFor("ws:w1"), JSON.stringify(state));
    expect(loadState("ws:w1", "none")).toEqual(state);
  });

  it("drops a malformed split and keeps the tabs", () => {
    const raw = { ...surface(["a", "b"]), split: { direction: "sideways", second: ["b"] } };
    localStorage.setItem(storageKeyFor("ws:w1"), JSON.stringify(raw));
    const state = loadState("ws:w1", "none");
    expect(state.split).toBeUndefined();
    expect(state.tabs).toHaveLength(2);
  });

  it("keeps either side big enough to grab", () => {
    const base = { direction: "vertical", second: ["b"], otherActiveId: "a" };
    expect(parseSplit({ ...base, ratio: 5 })?.ratio).toBe(0.8);
    expect(parseSplit({ ...base, ratio: -1 })?.ratio).toBe(0.2);
    expect(parseSplit({ ...base, ratio: "wide" })?.ratio).toBe(0.5);
    // A box with no width yet gives a ratio of NaN.
    const split = moveToSide(surface(["a", "b"]), "b", 1, []);
    expect(setSplitRatio(split, Number.NaN)).toBe(split);
  });
});
