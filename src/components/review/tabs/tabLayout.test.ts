import { beforeEach, describe, expect, it } from "bun:test";
import {
  activeTab,
  adjacentPath,
  closeTab,
  cycleTab,
  emptyLayout,
  loadLayout,
  moveActiveToOtherGroup,
  moveTab,
  openTab,
  parseLayout,
  pruneTabs,
  rehomeSessions,
  reorderInGroup,
  saveLayout,
  serializeLayout,
  type TabLayout,
} from "./tabLayout";
import { type TabSpec, tabId } from "./types";

const desc = (prId = "a"): TabSpec => ({ kind: "description", prId });
const comments = (prId = "a"): TabSpec => ({ kind: "comments", prId });
const diff = (path: string, prId = "a", revealLine?: number): TabSpec =>
  revealLine === undefined
    ? { kind: "diff", prId, path }
    : { kind: "diff", prId, path, revealLine };

const session = (prId = "a", sessionWorkspaceId = "w1"): TabSpec => ({
  kind: "session",
  prId,
  sessionWorkspaceId,
  workspaceName: "Parser tabs",
});

const ids = (layout: TabLayout, group = 0) => layout.groups[group]!.tabs.map(tabId);
const open = (...specs: TabSpec[]) =>
  specs.reduce((layout, spec) => openTab(layout, spec), emptyLayout());

describe("openTab", () => {
  it("opens a tab once and focuses it when asked again", () => {
    const layout = openTab(open(desc(), diff("x.ts")), desc());
    expect(ids(layout)).toEqual(["description:a", "diff:a:x.ts"]);
    expect(layout.groups[0]!.activeId).toBe("description:a");
  });

  it("an interdiff reopened from a newer review compares from that one", () => {
    const since = (from: string): TabSpec => ({
      kind: "since-file",
      prId: "a",
      path: "x.ts",
      from,
    });
    const layout = open(since("a".repeat(40)), desc(), since("b".repeat(40)));
    expect(ids(layout)).toEqual(["description:a", "since-file:a:x.ts"]);
    expect(layout.groups[0]!.tabs[1]).toEqual(since("b".repeat(40)));
    expect(layout.groups[0]!.activeId).toBe("since-file:a:x.ts");
  });

  it("keeps static tabs to the left in a fixed order, files after in opening order", () => {
    const layout = open(diff("b.ts"), comments(), diff("a.ts"), desc(), desc("b"));
    expect(ids(layout)).toEqual([
      "description:a",
      "description:b",
      "comments:a",
      "diff:a:b.ts",
      "diff:a:a.ts",
    ]);
  });

  it("hands a new line to a file that is already open, with a new nonce each time", () => {
    const once = openTab(open(diff("x.ts"), desc()), diff("x.ts", "a", 42));
    expect(activeTab(once)).toEqual({
      kind: "diff",
      prId: "a",
      path: "x.ts",
      revealLine: 42,
      revealNonce: 1,
    });
    expect(ids(once)).toHaveLength(2);
    // The same line again still has to scroll there again.
    const twice = openTab(once, diff("x.ts", "a", 42));
    expect(activeTab(twice)).toEqual({
      kind: "diff",
      prId: "a",
      path: "x.ts",
      revealLine: 42,
      revealNonce: 2,
    });
    // Opening without a line keeps where the tab was.
    expect(activeTab(openTab(twice, diff("x.ts")))).toEqual(activeTab(twice));
  });

  it("focuses a tab open in the other group instead of opening a second copy", () => {
    const split = moveActiveToOtherGroup(open(desc(), diff("x.ts")));
    const back = openTab({ ...split, focusedGroup: 0 }, diff("x.ts"));
    expect(back.groups).toHaveLength(2);
    expect(back.focusedGroup).toBe(1);
    expect(ids(back, 1)).toEqual(["diff:a:x.ts"]);
  });

  it("treats the same path as different tabs per PR and per kind", () => {
    const layout = open(diff("x.ts", "a"), diff("x.ts", "b"), {
      kind: "file",
      prId: "a",
      path: "x.ts",
    });
    expect(ids(layout)).toHaveLength(3);
  });

  it("moves the Claude tab to a remaining PR when its PR is removed", () => {
    const layout = pruneTabs(
      open(desc("a"), desc("b"), { kind: "claude", prId: "a" }),
      new Set(["b"]),
    );
    expect(ids(layout)).toEqual(["description:b", "claude"]);
    expect(layout.groups[0]!.tabs[1]).toEqual({ kind: "claude", prId: "b" });
    expect(ids(pruneTabs(layout, new Set()))).toEqual([]);
  });

  it("keeps one session tab per Yarvis workspace, owned by the PR it was last opened from", () => {
    const layout = open(session("a"), desc("b"), session("b"));
    expect(ids(layout)).toEqual(["description:b", "session:w1"]);
    expect(activeTab(layout)?.prId).toBe("b");
    expect(ids(openTab(layout, session("b", "w2")))).toEqual([
      "description:b",
      "session:w1",
      "session:w2",
    ]);
  });

  it("holds a removed PR's session tab until its workspace is looked up, unless no PR is left", () => {
    const layout = open(desc("b"), session("a"));
    expect(ids(pruneTabs(layout, new Set(["b"])))).toEqual(["description:b", "session:w1"]);
    expect(ids(pruneTabs(layout, new Set()))).toEqual([]);
  });

  it("moves an orphaned session tab to the first PR on its workspace and leaves the rest", () => {
    const layout = rehomeSessions(
      open(session("a", "w1"), session("a", "w2"), session("b", "w3")),
      [
        { prId: "b", workspaceId: null },
        { prId: "c", workspaceId: "w1" },
        { prId: "d", workspaceId: "w1" },
      ],
    );
    expect(layout.groups[0]!.tabs).toEqual([session("c", "w1"), session("b", "w3")]);
  });

  it("keeps one Claude tab for the workspace, whichever PR opens it", () => {
    const layout = open(desc("a"), { kind: "claude", prId: "a" }, { kind: "claude", prId: "b" });
    expect(ids(layout)).toEqual(["description:a", "claude"]);
    expect(layout.groups[0]!.activeId).toBe("claude");
  });
});

describe("openTab into groups", () => {
  it("opens into the focused second group", () => {
    const split = moveActiveToOtherGroup(open(desc(), diff("x.ts")));
    const layout = openTab(split, diff("y.ts"));
    expect(ids(layout, 1)).toEqual(["diff:a:x.ts", "diff:a:y.ts"]);
    expect(layout.focusedGroup).toBe(1);
  });

  it("creates the second group when asked for one that doesn't exist", () => {
    const layout = openTab(open(desc()), diff("x.ts"), 1);
    expect(layout.groups).toHaveLength(2);
    expect(ids(layout, 1)).toEqual(["diff:a:x.ts"]);
    expect(layout.groups.map((g) => g.key)).toEqual(["a", "b"]);
  });
});

describe("closeTab", () => {
  it("shows the right-hand neighbour, or the left one at the end", () => {
    const layout = open(diff("1"), diff("2"), diff("3"));
    const middle = closeTab(openTab(layout, diff("2")), "diff:a:2");
    expect(middle.groups[0]!.activeId).toBe("diff:a:3");
    const last = closeTab(layout, "diff:a:3");
    expect(last.groups[0]!.activeId).toBe("diff:a:2");
  });

  it("folds the split when a group's last tab closes", () => {
    const split = moveActiveToOtherGroup(open(desc(), diff("x.ts")));
    const folded = closeTab(split, "diff:a:x.ts");
    expect(folded.groups).toHaveLength(1);
    expect(folded.focusedGroup).toBe(0);
    expect(ids(folded)).toEqual(["description:a"]);
  });

  it("leaves one empty group when everything is closed", () => {
    expect(closeTab(open(desc()), "description:a")).toEqual(emptyLayout());
  });
});

describe("split view", () => {
  it("moves the showing tab to a second group and focuses it", () => {
    const split = moveActiveToOtherGroup(open(desc(), diff("x.ts")));
    expect(ids(split, 0)).toEqual(["description:a"]);
    expect(ids(split, 1)).toEqual(["diff:a:x.ts"]);
    expect(split.focusedGroup).toBe(1);
  });

  it("won't split off a group's only tab, which would leave nothing beside it", () => {
    const one = open(desc());
    expect(moveActiveToOtherGroup(one).groups).toHaveLength(1);
  });

  it("moves back, folding the emptied group", () => {
    const split = moveActiveToOtherGroup(open(desc(), diff("x.ts")));
    const back = moveActiveToOtherGroup(split);
    expect(back.groups).toHaveLength(1);
    expect(ids(back)).toEqual(["description:a", "diff:a:x.ts"]);
  });

  it("lands in the right group when moving out folds the source group away", () => {
    // b's group is the second; moving its only tab into the first folds it.
    const split = moveActiveToOtherGroup(open(desc(), diff("x.ts")));
    const keyOfSurvivor = split.groups[0]?.key;
    const moved = moveTab(split, "diff:a:x.ts", 0);
    expect(moved.groups).toHaveLength(1);
    expect(ids(moved)).toEqual(["description:a", "diff:a:x.ts"]);
    expect(moved.groups[0]?.key).toBe(keyOfSurvivor);
    // And from the first group into the second: the target's index shifts down.
    const back = moveActiveToOtherGroup(open(diff("1"), diff("2")));
    const folded = moveTab({ ...back, focusedGroup: 0 }, "diff:a:1", 1);
    expect(folded.groups).toHaveLength(1);
    expect(ids(folded)).toEqual(["diff:a:2", "diff:a:1"]);
    expect(folded.focusedGroup).toBe(0);
  });

  it("drops a moved tab before the tab it was dropped on", () => {
    const split = moveActiveToOtherGroup(open(diff("1"), diff("2"), diff("3")));
    const moved = moveTab(split, "diff:a:1", 1, "diff:a:3");
    expect(ids(moved, 1)).toEqual(["diff:a:1", "diff:a:3"]);
  });
});

describe("cycleTab and reorderInGroup", () => {
  it("cycles within the second group when it has focus", () => {
    let layout = moveActiveToOtherGroup(open(desc(), diff("1")));
    layout = openTab(layout, diff("2"));
    expect(cycleTab(layout, 1).groups[1]?.activeId).toBe("diff:a:1");
    expect(cycleTab(layout, 1).groups[0]?.activeId).toBe("description:a");
  });

  it("cycles round the focused group", () => {
    const layout = open(diff("1"), diff("2"));
    expect(cycleTab(layout, 1).groups[0]!.activeId).toBe("diff:a:1");
    expect(cycleTab(layout, -1).groups[0]!.activeId).toBe("diff:a:1");
  });

  it("reorders files but keeps static tabs pinned", () => {
    const layout = open(desc(), diff("1"), diff("2"));
    expect(ids(reorderInGroup(layout, 0, "diff:a:2", "diff:a:1", "before"))).toEqual([
      "description:a",
      "diff:a:2",
      "diff:a:1",
    ]);
    expect(ids(reorderInGroup(layout, 0, "diff:a:2", "description:a", "before"))).toEqual([
      "description:a",
      "diff:a:2",
      "diff:a:1",
    ]);
  });
});

describe("pruneTabs", () => {
  it("folds a split whose group held only the removed PR's tabs", () => {
    const split = moveActiveToOtherGroup(open(desc("a"), desc("b")));
    const pruned = pruneTabs(split, new Set(["a"]));
    expect(pruned.groups).toHaveLength(1);
    expect(ids(pruned)).toEqual(["description:a"]);
    expect(pruned.focusedGroup).toBe(0);
  });

  it("closes the tabs of PRs that left the workspace", () => {
    const layout = open(desc("a"), desc("b"), diff("x", "b"));
    expect(ids(pruneTabs(layout, new Set(["a"])))).toEqual(["description:a"]);
  });
});

describe("persistence", () => {
  beforeEach(() => localStorage.clear());

  it("round-trips groups, the active tabs, focus and ratio, without line jumps", () => {
    const split = moveActiveToOtherGroup(open(desc(), diff("x.ts", "a", 12)));
    const layout = { ...split, ratio: 0.3 };
    saveLayout("ws1", layout);
    const loaded = loadLayout("ws1");
    expect(loaded.groups.map((g) => g.activeId)).toEqual(["description:a", "diff:a:x.ts"]);
    expect(loaded.focusedGroup).toBe(1);
    expect(loaded.ratio).toBe(0.3);
    expect(activeTab(loaded)).toEqual(diff("x.ts"));
    expect(loadLayout("other")).toEqual(emptyLayout());
  });

  it("keeps what is well-formed from a damaged value", () => {
    const raw = JSON.stringify({
      groups: [
        {
          activeId: "nope",
          tabs: [
            desc(),
            { kind: "bogus", prId: "a" },
            diff("x"),
            desc(),
            { kind: "diff", prId: "a" },
          ],
        },
        { tabs: [] },
      ],
      focusedGroup: 5,
      ratio: 7,
    });
    const layout = parseLayout(raw);
    expect(ids(layout)).toEqual(["description:a", "diff:a:x"]);
    expect(layout.groups).toHaveLength(1);
    expect(layout.groups[0]!.activeId).toBe("description:a");
    expect(layout.focusedGroup).toBe(0);
    expect(layout.ratio).toBe(0.5);
  });

  it("keeps a tab stored in both groups only in the first, and puts static tabs in order", () => {
    const raw = JSON.stringify({
      groups: [
        { activeId: "comments:a", tabs: [diff("x"), comments(), desc()] },
        { activeId: "diff:a:x", tabs: [diff("x"), diff("y")] },
      ],
    });
    const layout = parseLayout(raw);
    expect(ids(layout, 0)).toEqual(["description:a", "comments:a", "diff:a:x"]);
    expect(ids(layout, 1)).toEqual(["diff:a:y"]);
    expect(layout.groups[1]?.activeId).toBe("diff:a:y");
    expect(layout.groups.map((g) => g.key)).toEqual(["a", "b"]);
  });

  it("brings a PR's terminal tab back, after its other static tabs", () => {
    const terminal: TabSpec = { kind: "terminal", prId: "a" };
    const layout = open(terminal, diff("x"), { kind: "claude", prId: "a" }, desc());
    const loaded = parseLayout(serializeLayout(layout));
    expect(ids(loaded)).toEqual(["description:a", "claude", "terminal:a", "diff:a:x"]);
  });

  it("brings a session tab back, and drops one that names no workspace", () => {
    const loaded = parseLayout(serializeLayout(open(desc(), session())));
    expect(loaded.groups[0]!.tabs).toEqual([desc(), session()]);
    const damaged = parseLayout(
      JSON.stringify({
        groups: [
          {
            tabs: [
              { kind: "session", prId: "a" },
              { kind: "session", prId: "a", sessionWorkspaceId: "w1" },
              desc(),
            ],
          },
        ],
      }),
    );
    expect(ids(damaged)).toEqual(["description:a"]);
  });

  it("keeps interdiff and commit tabs, with the commit they name, and drops malformed ones", () => {
    const from = "a".repeat(40);
    const sha = "b".repeat(40);
    const since: TabSpec = { kind: "since-file", prId: "a", path: "x.ts", from };
    const commit: TabSpec = { kind: "commit", prId: "a", sha, subject: "Fix it" };
    const layout = open(desc(), since, commit, { kind: "since-review", prId: "a" });
    const loaded = parseLayout(serializeLayout(layout));
    expect(ids(loaded)).toEqual([
      "description:a",
      "since-review:a",
      `since-file:a:x.ts`,
      `commit:a:${sha}`,
    ]);
    expect(loaded.groups[0]!.tabs[2]).toEqual(since);
    expect(loaded.groups[0]!.tabs[3]).toEqual(commit);

    const damaged = parseLayout(
      JSON.stringify({
        groups: [
          {
            tabs: [
              { kind: "since-file", prId: "a", path: "x.ts", from: "main" },
              { kind: "commit", prId: "a", sha: "HEAD" },
              { kind: "commit", prId: "a", sha },
            ],
          },
        ],
      }),
    );
    expect(ids(damaged)).toEqual([`commit:a:${sha}`]);
  });

  it("starts empty on anything unreadable", () => {
    expect(parseLayout("{not json")).toEqual(emptyLayout());
    expect(parseLayout("[]")).toEqual(emptyLayout());
    expect(parseLayout(null)).toEqual(emptyLayout());
    expect(parseLayout(serializeLayout(emptyLayout()))).toEqual(emptyLayout());
  });
});

describe("adjacentPath", () => {
  const paths = ["a", "b", "c"];
  it("steps and wraps", () => {
    expect(adjacentPath(paths, "a", 1)).toBe("b");
    expect(adjacentPath(paths, "c", 1)).toBe("a");
    expect(adjacentPath(paths, "a", -1)).toBe("c");
  });
  it("starts at an end when nothing in the list is open", () => {
    expect(adjacentPath(paths, null, 1)).toBe("a");
    expect(adjacentPath(paths, "zzz", -1)).toBe("c");
    expect(adjacentPath([], null, 1)).toBeNull();
  });
});
