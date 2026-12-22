import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act, createElement, useState } from "react";
import { onOpenWorkspace } from "../../../lib/nav";
import type { ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import type { WorkspaceDetail, WorkspaceStatus } from "../../../lib/workspaces";
import { resetPtyApi, stubPtyApi } from "../../../test/ptyApi";
import { mountForInteraction, textOf, waitFor } from "../../../test/render";
import { resetWorkspacesApi, stubWorkspacesApi } from "../../../test/workspacesApi";
import ReviewTabGroups from "../ReviewTabGroups";
import { closeTab, emptyLayout, focusTab, openTab, type TabLayout } from "./tabLayout";
import type { TabContext, TabSpec } from "./types";

const ref = { provider: "github" as const, owner: "octo", repo: "repo", number: 7 };
const ctx: TabContext = {
  workspaceId: "review",
  pr: { id: "pr1", ref } as ReviewWorkspacePr,
  prRef: ref,
  diffMode: "split",
  openTab: () => {},
  openSetup: () => {},
};
const session: TabSpec = {
  kind: "session",
  prId: "pr1",
  sessionWorkspaceId: "yws",
  workspaceName: "Parser tabs",
};
// Shows a line of text without a request, so it can stand beside the session.
const claude: TabSpec = { kind: "claude", prId: "pr1" };

let live: boolean;
let status: WorkspaceStatus;
let existsFails: boolean;
let startFails: boolean;
let starts: unknown[][];
let attached: string[];
/** Terminals listening to the session now. */
let listening: number;
let kills: string[];
let mounted: { host: HTMLElement; unmount: () => void } | null = null;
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

beforeEach(() => {
  if (!globalWithObserver.IntersectionObserver) {
    globalWithObserver.IntersectionObserver = NoopIntersectionObserver;
    installedObserver = true;
  }
  live = true;
  status = "active";
  existsFails = false;
  startFails = false;
  starts = [];
  attached = [];
  listening = 0;
  kills = [];
  stubWorkspacesApi({
    getWorkspace: async (id) =>
      ({ id, name: "Parser tabs", rootPath: "/ws/parser-tabs", status }) as WorkspaceDetail,
  });
  stubPtyApi({
    ptyExists: async () => {
      if (existsFails) throw new Error("the core didn't answer");
      return live;
    },
    startClaudeSession: async (...args) => {
      starts.push(args);
      if (startFails) throw new Error("too many sessions");
      live = true;
    },
    attachPty: async (id) => {
      attached.push(id);
      return { scrollback: [], endOffset: 0 };
    },
    resizePty: async () => {},
    writePty: async () => {},
    killPty: async (id) => {
      kills.push(id);
    },
    onPtyOutput: async () => {
      listening++;
      return () => {
        listening--;
      };
    },
    onPtyExit: async () => () => {},
  });
});

afterEach(() => {
  mounted?.unmount();
  mounted = null;
});

afterAll(() => {
  // Another file asserts on its absence, which is `useExpandOnApproach`'s feature-detect.
  if (installedObserver) globalWithObserver.IntersectionObserver = undefined;
  resetPtyApi();
  resetWorkspacesApi();
});

let change: (fn: (l: TabLayout) => TabLayout) => void = () => {};

/** Mounts the tab strip with the session tab showing beside another tab. */
async function mountTabs() {
  function Harness() {
    const [layout, setLayout] = useState(() => openTab(openTab(emptyLayout(), claude), session));
    change = setLayout;
    return createElement(ReviewTabGroups, {
      layout,
      onChange: setLayout,
      contextFor: () => ctx,
      ownerOf: () => null,
      showOwner: false,
      empty: null,
    });
  }
  mounted = await mountForInteraction(createElement(Harness));
  return mounted.host;
}

const buttonNamed = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll("button")].find(
    (b) => b.textContent === label || b.getAttribute("aria-label") === label,
  );
const text = (host: HTMLElement) => textOf(host.innerHTML);

describe("SessionTab", () => {
  it("attaches to the workspace's own agent session, and says it isn't read-only", async () => {
    const host = await mountTabs();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    expect(attached).toEqual(["ws-claude:yws"]);
    expect(starts).toEqual([]);
    expect(text(host)).toContain("it can edit that workspace's files");
    expect(text(host)).toContain("Session: Parser tabs");
  });

  it("leaves the session running when the tab closes", async () => {
    const host = await mountTabs();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    await act(async () => buttonNamed(host, "Close Session: Parser tabs")?.click());
    await waitFor(() => listening === 0, "the terminal to let go");
    expect(kills).toEqual([]);
    // Opening it again attaches to the same session.
    await act(async () => change((l) => openTab(l, session)));
    await waitFor(() => attached.length === 2, "the terminal to attach again");
    expect(starts).toEqual([]);
  });

  it("lets go of the session while another tab is showing", async () => {
    await mountTabs();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    await act(async () => change((l) => focusTab(l, "claude")));
    await waitFor(() => listening === 0, "the terminal to let go");
    await act(async () => change((l) => focusTab(l, "session:yws")));
    await waitFor(() => attached.length === 2, "the terminal to attach again");
    expect(kills).toEqual([]);
  });

  it("offers to start a session that isn't running, and starts it only when asked", async () => {
    live = false;
    const host = await mountTabs();
    await waitFor(() => buttonNamed(host, "Start session") !== undefined, "the offer");
    expect(starts).toEqual([]);
    expect(attached).toEqual([]);
    await act(async () => buttonNamed(host, "Start session")?.click());
    await waitFor(() => attached.length > 0, "the terminal to attach");
    expect(starts).toEqual([["yws", "/ws/parser-tabs", "Parser tabs", false]]);
  });

  it("says why a start failed and stays on the offer", async () => {
    live = false;
    startFails = true;
    const host = await mountTabs();
    await waitFor(() => buttonNamed(host, "Start session") !== undefined, "the offer");
    await act(async () => buttonNamed(host, "Start session")?.click());
    await waitFor(() => text(host).includes("too many sessions"), "the error");
    expect(buttonNamed(host, "Start session")).toBeDefined();
    expect(attached).toEqual([]);
  });

  it("doesn't offer a session in an archived workspace, but links to it", async () => {
    live = false;
    status = "archived";
    const opened: string[] = [];
    const off = onOpenWorkspace((r) => opened.push(r.id));
    const host = await mountTabs();
    await waitFor(() => text(host).includes("archived"), "the status");
    expect(buttonNamed(host, "Start session")).toBeUndefined();
    buttonNamed(host, "Open workspace")?.click();
    off();
    expect(opened).toEqual(["yws"]);
  });

  it("never attaches when it can't tell whether the session runs, and can retry", async () => {
    existsFails = true;
    const host = await mountTabs();
    await waitFor(() => buttonNamed(host, "Retry") !== undefined, "the error");
    expect(attached).toEqual([]);
    existsFails = false;
    await act(async () => buttonNamed(host, "Retry")?.click());
    await waitFor(() => attached.length > 0, "the terminal to attach");
    // Two tabs share the strip; neither ended anything.
    await act(async () => change((l) => closeTab(l, "claude")));
    expect(kills).toEqual([]);
  });
});
