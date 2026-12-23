import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act, createElement, useState } from "react";
import { onOpenWorkspace } from "../../../lib/nav";
import type { ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import type { WorkspaceDetail, WorkspaceStatus } from "../../../lib/workspaces";
import { resetPtyApi, stubPtyApi } from "../../../test/ptyApi";
import { mountForInteraction, textOf, waitFor } from "../../../test/render";
import { resetWorkspacesApi, stubWorkspacesApi } from "../../../test/workspacesApi";
import ReviewTabGroups from "../ReviewTabGroups";
import { emptyLayout, focusTab, openTab, rehomeSessions, type TabLayout } from "./tabLayout";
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
// Makes no request while its PR has no checkout, so it can stand beside the session.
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
let exitListeners: Set<() => void>;
/** When set, the next `ptyExists` waits on it, then answers that nothing runs. */
let staleAnswer: Promise<void> | null;
let checks: number;
let mounted: { host: HTMLElement; unmount: () => void } | null = null;
let stopListening = () => {};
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
  exitListeners = new Set();
  staleAnswer = null;
  checks = 0;
  stubWorkspacesApi({
    getWorkspace: async (id) =>
      ({ id, name: "Parser tabs", rootPath: "/ws/parser-tabs", status }) as WorkspaceDetail,
  });
  stubPtyApi({
    ptyExists: async () => {
      checks++;
      if (staleAnswer) {
        const wait = staleAnswer;
        staleAnswer = null;
        await wait;
        return false;
      }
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
    onPtyExit: async (_id, cb) => {
      exitListeners.add(cb);
      return () => exitListeners.delete(cb);
    },
  });
});

afterEach(() => {
  mounted?.unmount();
  mounted = null;
  setPageHidden(false);
  stopListening();
  stopListening = () => {};
});

afterAll(() => {
  // Another file asserts on its absence, which is `useExpandOnApproach`'s feature-detect.
  if (installedObserver) globalWithObserver.IntersectionObserver = undefined;
  resetPtyApi();
  resetWorkspacesApi();
});

function setPageHidden(hidden: boolean) {
  Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
}

/** Mounts the tabs with the poll paused after its first check, so a test can ask for the next. */
async function mountPaused() {
  setPageHidden(true);
  const host = await mountTabs();
  await waitFor(() => attached.length > 0, "the terminal to attach");
  return host;
}

/** Shows the page, which makes a paused poll check at once. */
async function checkNow() {
  const before = checks;
  setPageHidden(false);
  await act(async () => document.dispatchEvent(new Event("visibilitychange")));
  await waitFor(() => checks > before, "the next check");
}

let change: (fn: (l: TabLayout) => TabLayout) => void = () => {};

/** Mounts the tab strip with the session tab showing beside another tab. */
async function mountTabs() {
  function Harness() {
    const [layout, setLayout] = useState(() => openTab(openTab(emptyLayout(), claude), session));
    change = setLayout;
    return createElement(ReviewTabGroups, {
      layout,
      onChange: setLayout,
      contextFor: (prId) => (prId === "removed" ? null : ctx),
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

  /** The session tab's PR leaves the review workspace, and another PR takes the tab over. */
  async function moveToAnotherPr() {
    await act(async () => change((l) => openTab(l, { ...session, prId: "removed" })));
    await act(async () => change((l) => rehomeSessions(l, [{ prId: "pr2", workspaceId: "yws" }])));
  }

  it("goes back to the same running session when the tab moves to another PR", async () => {
    await mountTabs();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    await moveToAnotherPr();
    await waitFor(() => attached.length === 2 && listening === 1, "the terminal to attach again");
    expect(new Set(attached)).toEqual(new Set(["ws-claude:yws"]));
    expect(kills).toEqual([]);
    expect(starts).toEqual([]);
  });

  it("doesn't start a stopped session when the tab moves to another PR", async () => {
    live = false;
    const host = await mountTabs();
    await waitFor(() => buttonNamed(host, "Start session") !== undefined, "the offer");
    const before = checks;
    await moveToAnotherPr();
    await waitFor(() => checks > before, "the moved tab's check");
    await waitFor(() => buttonNamed(host, "Start session") !== undefined, "the offer again");
    expect(starts).toEqual([]);
    expect(attached).toEqual([]);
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

  it("offers a start once a session on screen has ended", async () => {
    const host = await mountPaused();
    live = false;
    await checkNow();
    await waitFor(() => buttonNamed(host, "Start session") !== undefined, "the offer");
    expect(listening).toBe(0);
    expect(starts).toEqual([]);
  });

  it("attaches again to a session that ended and was started elsewhere", async () => {
    await mountPaused();
    await waitFor(() => exitListeners.size > 0, "the exit listener");
    await act(async () => {
      for (const cb of [...exitListeners]) cb();
    });
    await waitFor(() => attached.length === 2, "the terminal to attach again");
    expect(starts).toEqual([]);
  });

  it("leaves the keyboard with a comment being written when the session comes up", async () => {
    live = false;
    setPageHidden(true);
    const host = await mountTabs();
    await waitFor(() => buttonNamed(host, "Start session") !== undefined, "the offer");
    const comment = document.createElement("textarea");
    document.body.append(comment);
    comment.focus();
    live = true;
    await checkNow();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    expect(document.activeElement).toBe(comment);
    comment.remove();
  });

  it("says a session has ended even when its workspace can't be read", async () => {
    const host = await mountPaused();
    live = false;
    stubWorkspacesApi({
      getWorkspace: async () => {
        throw new Error("the server is starting");
      },
    });
    await checkNow();
    await waitFor(() => buttonNamed(host, "Retry") !== undefined, "the error");
    expect(listening).toBe(0);
  });

  it("keeps the terminal when a later check fails", async () => {
    const host = await mountPaused();
    existsFails = true;
    await checkNow();
    expect(buttonNamed(host, "Retry")).toBeUndefined();
    expect(listening).toBe(1);
    expect(attached.length).toBe(1);
  });

  it("ignores a check from before the start that answers after it", async () => {
    live = false;
    setPageHidden(true);
    const host = await mountTabs();
    await waitFor(() => buttonNamed(host, "Start session") !== undefined, "the offer");
    let release = () => {};
    staleAnswer = new Promise((resolve) => {
      release = resolve;
    });
    await checkNow();
    await act(async () => buttonNamed(host, "Start session")?.click());
    await waitFor(() => attached.length > 0, "the terminal to attach");
    await act(async () => release());
    expect(buttonNamed(host, "Start session")).toBeUndefined();
    expect(listening).toBe(1);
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
    stopListening = onOpenWorkspace((r) => opened.push(r.id));
    const host = await mountTabs();
    await waitFor(() => text(host).includes("archived"), "the status");
    expect(buttonNamed(host, "Start session")).toBeUndefined();
    buttonNamed(host, "Open workspace")?.click();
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
  });
});
