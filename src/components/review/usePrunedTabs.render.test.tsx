import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act, createElement, useCallback, useState } from "react";
import type { ReviewWorkspacePr } from "../../lib/reviewWorkspaces/api";
import type { WorkspaceForPr } from "../../lib/workspaces";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetWorkspacesApi, stubWorkspacesApi } from "../../test/workspacesApi";
import { activeTab, closeTab, emptyLayout, openTab, type TabLayout } from "./tabs/tabLayout";
import { type TabSpec, tabId } from "./tabs/types";
import { usePrunedTabs } from "./usePrunedTabs";

const pr = (id: string, position: number): ReviewWorkspacePr =>
  ({
    id,
    position,
    ref: { provider: "github", owner: "o", repo: "r", number: position },
  }) as ReviewWorkspacePr;
const [a, b, c] = [pr("a", 1), pr("b", 2), pr("c", 3)];
const session: TabSpec = {
  kind: "session",
  prId: "a",
  sessionWorkspaceId: "w1",
  workspaceName: "Parser tabs",
};

/** The Yarvis workspace each PR number is connected to. */
let connected: Record<number, string>;
let lookups: number;
/** When set, every lookup waits on it. */
let hold: Promise<void> | null;
let fails: boolean;

let layout: TabLayout;
let setPrs: (prs: ReviewWorkspacePr[]) => void;
let change: (fn: (l: TabLayout) => TabLayout) => void;
let unmount = () => {};

function Harness({ initial, loaded }: { initial: TabLayout; loaded: boolean }) {
  const [prs, set] = useState(loaded ? [a, b, c] : null);
  const [held, setHeld] = useState(initial);
  const update = useCallback((fn: (l: TabLayout) => TabLayout) => setHeld(fn), []);
  usePrunedTabs(prs, held, update);
  layout = held;
  setPrs = set;
  change = update;
  return null;
}

async function mountWith(...specs: TabSpec[]) {
  await mount(specs, true);
}

async function mount(specs: TabSpec[], loaded: boolean) {
  const initial = specs.reduce((l, spec) => openTab(l, spec), emptyLayout());
  ({ unmount } = await mountForInteraction(createElement(Harness, { initial, loaded })));
}

const ids = () => layout.groups.flatMap((g) => g.tabs.map(tabId));
const owner = () => layout.groups.flatMap((g) => g.tabs).find((t) => t.kind === "session")?.prId;

beforeEach(() => {
  connected = { 1: "w1", 2: "w2", 3: "w1" };
  lookups = 0;
  hold = null;
  fails = false;
  stubWorkspacesApi({
    findWorkspaceForPr: async (ref) => {
      lookups++;
      await hold;
      if (fails) throw new Error("the server is restarting");
      const id = ref.provider === "github" ? connected[ref.number] : undefined;
      return id ? ({ id, name: id } as WorkspaceForPr) : null;
    },
  });
});
afterEach(() => unmount());
afterAll(resetWorkspacesApi);

describe("usePrunedTabs", () => {
  it("moves a session tab to the remaining PR on the same workspace, still in front", async () => {
    await mountWith({ kind: "description", prId: "b" }, session);
    expect(lookups).toBe(0);
    await act(async () => setPrs([b, c]));
    await waitFor(() => owner() === "c", "the tab to move");
    expect(ids()).toEqual(["description:b", "session:w1"]);
    expect(activeTab(layout)?.kind).toBe("session");
  });

  it("closes a session tab no remaining PR shares, and shows the first PR instead", async () => {
    await mountWith(session);
    await act(async () => setPrs([b]));
    await waitFor(() => owner() === undefined, "the tab to close");
    expect(ids()).toEqual(["description:b"]);
  });

  it("closes the session tab when the lookup fails", async () => {
    fails = true;
    await mountWith({ kind: "description", prId: "b" }, session);
    await act(async () => setPrs([b, c]));
    await waitFor(() => owner() === undefined, "the tab to close");
    expect(ids()).toEqual(["description:b"]);
  });

  it("doesn't bring back a tab closed while the lookup runs", async () => {
    let release = () => {};
    hold = new Promise((resolve) => {
      release = resolve;
    });
    await mountWith({ kind: "description", prId: "b" }, session);
    await act(async () => setPrs([b, c]));
    await act(async () => change((l) => closeTab(l, "session:w1")));
    await act(async () => release());
    expect(ids()).toEqual(["description:b"]);
  });

  it("uses the PRs left when another is removed while the lookup runs", async () => {
    let release = () => {};
    hold = new Promise((resolve) => {
      release = resolve;
    });
    await mountWith({ kind: "description", prId: "b" }, session);
    await act(async () => setPrs([b, c]));
    await act(async () => setPrs([b]));
    await act(async () => release());
    await waitFor(() => owner() === undefined, "the tab to close");
    expect(ids()).toEqual(["description:b"]);
  });

  it("keeps saved tabs while loading, then moves one whose PR was removed meanwhile", async () => {
    await mount([{ kind: "description", prId: "b" }, session], false);
    expect(ids()).toEqual(["description:b", "session:w1"]);
    expect(lookups).toBe(0);
    await act(async () => setPrs([b, c]));
    await waitFor(() => owner() === "c", "the tab to move");
  });

  it("ignores an answer about PRs that have since changed", async () => {
    let release = () => {};
    hold = new Promise((resolve) => {
      release = resolve;
    });
    await mountWith({ kind: "description", prId: "b" }, session);
    await act(async () => setPrs([b]));
    await act(async () => setPrs([b, c]));
    await act(async () => release());
    await waitFor(() => owner() === "c", "the tab to move");
  });

  it("doesn't look up again when a refresh brings the same PRs", async () => {
    let release = () => {};
    hold = new Promise((resolve) => {
      release = resolve;
    });
    await mountWith({ kind: "description", prId: "b" }, session);
    await act(async () => setPrs([b, c]));
    await act(async () => setPrs([{ ...b }, { ...c }]));
    expect(lookups).toBe(2);
    await act(async () => release());
    await waitFor(() => owner() === "c", "the tab to move");
  });
});
