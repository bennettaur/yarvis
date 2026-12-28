import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act, createElement, useState } from "react";
import type { ReviewWorkspace, ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import { resetPtyApi, stubPtyApi } from "../../../test/ptyApi";
import { mountForInteraction, textOf, waitFor } from "../../../test/render";
import { resetReviewApi, stubReviewApi } from "../../../test/reviewWorkspacesApi";
import ClaudeTab from "./ClaudeTab";
import type { TabContext } from "./types";

const pr = {
  id: "pr1",
  ref: { provider: "github", owner: "octo", repo: "repo", number: 7 },
  status: "ready",
  worktreeStatus: "ready",
  worktreePath: "/review/pr1",
  headSha: "a".repeat(40),
} as ReviewWorkspacePr;

const ctxFor = (p: ReviewWorkspacePr): TabContext => ({
  workspaceId: "ws",
  pr: p,
  prRef: p.ref,
  diffMode: "split",
  openTab: () => {},
  openSetup: () => {},
});

let live: boolean;
/** How many of the next `ptyExists` calls fail. */
let existsFailures: number;
let starts: string[];
/** The repo-config choice each start sent, and the one saved for the workspace. */
let startOptions: { loadRepoConfig?: boolean }[];
let savedRepoConfig: boolean;
let startFails: boolean;
let attached: string[];
let kills: string[];
let killFails: boolean;
/** When set, the first start waits on it and then fails. */
let firstStartGate: Promise<void> | null;
let firstStart: Promise<unknown> | null;
let mounted: { unmount: () => void } | null = null;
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

beforeEach(() => {
  if (!globalWithObserver.IntersectionObserver) {
    globalWithObserver.IntersectionObserver = NoopIntersectionObserver;
    installedObserver = true;
  }
  live = false;
  existsFailures = 0;
  starts = [];
  startOptions = [];
  savedRepoConfig = false;
  startFails = false;
  attached = [];
  kills = [];
  killFails = false;
  firstStartGate = null;
  firstStart = null;
  stubReviewApi({
    getReviewWorkspace: async () => ({ askClaudeRepoConfig: savedRepoConfig }) as ReviewWorkspace,
    startReviewClaudeSession: async (ws, options = {}) => {
      starts.push(ws);
      startOptions.push(options);
      if (firstStartGate && starts.length === 1) {
        const gate = firstStartGate;
        firstStart = gate.then(() => {});
        await gate;
        throw new Error("a stale start failed");
      }
      if (startFails) throw new Error("the configured agent is not Claude Code");
      savedRepoConfig = options.loadRepoConfig ?? savedRepoConfig;
      live = true;
      return { loadRepoConfig: savedRepoConfig };
    },
  });
  stubPtyApi({
    ptyExists: async () => {
      if (existsFailures > 0) {
        existsFailures--;
        throw new Error("the core didn't answer");
      }
      return live;
    },
    attachPty: async (id: string) => {
      attached.push(id);
      return { scrollback: [], endOffset: 0 };
    },
    resizePty: async () => {},
    writePty: async () => {},
    killPty: async (id: string) => {
      kills.push(id);
      if (killFails) throw new Error("could not end the session");
      live = false;
    },
    onPtyOutput: async () => () => {},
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
  resetReviewApi();
  resetPtyApi();
});

function PrHost({
  initial,
  onSetter,
}: {
  initial: ReviewWorkspacePr;
  onSetter: (set: (p: ReviewWorkspacePr) => void) => void;
}) {
  const [current, setCurrent] = useState(initial);
  onSetter(setCurrent);
  return createElement(ClaudeTab, { ctx: ctxFor(current) });
}

/** Mounts the tab on `initial`, returning a way to swap the PR it was opened from. */
async function mountSwappable(initial: ReviewWorkspacePr) {
  let swap: (p: ReviewWorkspacePr) => void = () => {};
  const m = await mountForInteraction(
    createElement(PrHost, {
      initial,
      onSetter: (set) => {
        swap = set;
      },
    }),
  );
  return { ...m, swap: (p: ReviewWorkspacePr) => swap(p) };
}

const buttonNamed = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === label);

describe("ClaudeTab", () => {
  it("starts a session when none is running, then attaches to it", async () => {
    const m = await mountForInteraction(createElement(ClaudeTab, { ctx: ctxFor(pr) }));
    mounted = m;
    await waitFor(() => attached.length > 0, "the terminal to attach");
    expect(starts).toEqual(["ws"]);
    expect(attached).toEqual(["review-claude:ws"]);
    expect(textOf(m.host.innerHTML)).toContain("Read-only");
  });

  it("attaches to a running session without starting another", async () => {
    live = true;
    mounted = await mountForInteraction(createElement(ClaudeTab, { ctx: ctxFor(pr) }));
    await waitFor(() => attached.length > 0, "the terminal to attach");
    expect(starts).toEqual([]);
  });

  it("shows why a start failed, and never attaches a plain shell", async () => {
    startFails = true;
    const m = await mountForInteraction(createElement(ClaudeTab, { ctx: ctxFor(pr) }));
    mounted = m;
    await waitFor(() => textOf(m.host.innerHTML).includes("not Claude Code"), "the error");
    expect(textOf(m.host.innerHTML)).toContain("Retry");
    expect(attached).toEqual([]);
  });

  it("retries a failed start", async () => {
    startFails = true;
    const m = await mountForInteraction(createElement(ClaudeTab, { ctx: ctxFor(pr) }));
    mounted = m;
    await waitFor(() => textOf(m.host.innerHTML).includes("Retry"), "the Retry button");
    startFails = false;
    buttonNamed(m.host, "Retry")?.click();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    expect(starts).toEqual(["ws", "ws"]);
  });

  it("restart ends the session and starts a new one", async () => {
    live = true;
    const m = await mountForInteraction(createElement(ClaudeTab, { ctx: ctxFor(pr) }));
    mounted = m;
    await waitFor(() => attached.length === 1, "the first attach");
    buttonNamed(m.host, "Restart")?.click();
    await waitFor(() => attached.length === 2, "the terminal to reattach");
    expect(kills).toEqual(["review-claude:ws"]);
    expect(starts).toEqual(["ws"]);
    expect(attached).toEqual(["review-claude:ws", "review-claude:ws"]);
  });

  it("restarts the session with the repos' config when the box is ticked", async () => {
    live = true;
    const m = await mountForInteraction(createElement(ClaudeTab, { ctx: ctxFor(pr) }));
    mounted = m;
    const box = () => m.host.querySelector<HTMLInputElement>("input[type=checkbox]");
    // A running session shows the workspace's saved choice.
    await waitFor(() => box() !== null, "the checkbox");
    expect(box()?.checked).toBe(false);
    await act(async () => box()?.click());
    await waitFor(() => attached.length === 2, "the terminal to reattach");
    expect(kills).toEqual(["review-claude:ws"]);
    expect(startOptions).toEqual([{ loadRepoConfig: true }]);
    await waitFor(() => box()?.checked === true, "the box to show the new choice");
  });

  it("shows why a restart failed, without starting another session", async () => {
    live = true;
    const m = await mountForInteraction(createElement(ClaudeTab, { ctx: ctxFor(pr) }));
    mounted = m;
    await waitFor(() => attached.length === 1, "the first attach");
    killFails = true;
    buttonNamed(m.host, "Restart")?.click();
    await waitFor(() => textOf(m.host.innerHTML).includes("could not end"), "the error");
    expect(starts).toEqual([]);
    expect(attached).toHaveLength(1);
  });

  it("starts once the PR's checkout is ready", async () => {
    const pending = { ...pr, worktreeStatus: "checking-out" } as ReviewWorkspacePr;
    const m = await mountSwappable(pending);
    mounted = m;
    expect(starts).toEqual([]);
    m.swap(pr);
    await waitFor(() => attached.length > 0, "the terminal to attach");
    expect(starts).toEqual(["ws"]);
  });

  it("ignores a start that finishes after a newer one", async () => {
    const release = Promise.withResolvers<void>();
    firstStartGate = release.promise;
    const pending = { ...pr, worktreeStatus: "checking-out" } as ReviewWorkspacePr;
    const m = await mountSwappable(pr);
    mounted = m;
    await waitFor(() => starts.length === 1, "the first start");
    // Leaving and coming back starts again; the first is still out.
    m.swap(pending);
    await waitFor(() => textOf(m.host.innerHTML).includes("starts once"), "the waiting note");
    m.swap(pr);
    await waitFor(() => attached.length > 0, "the second start to attach");
    // `act` returns once the late failure and anything it set have rendered.
    await act(async () => {
      release.resolve();
      await firstStart;
    });
    expect(starts).toHaveLength(2);
    expect(textOf(m.host.innerHTML)).not.toContain("stale start");
    expect(textOf(m.host.innerHTML)).toContain("Read-only");
  });

  it("keeps the terminal while the PR's checkout is refreshed", async () => {
    const m = await mountSwappable(pr);
    mounted = m;
    await waitFor(() => attached.length === 1, "the terminal to attach");
    await act(async () => m.swap({ ...pr, worktreeStatus: "checking-out" } as ReviewWorkspacePr));
    expect(textOf(m.host.innerHTML)).toContain("Read-only");
    await act(async () => m.swap(pr));
    expect(textOf(m.host.innerHTML)).toContain("Read-only");
    // Still the first terminal: it was never unmounted and attached again.
    expect(attached).toHaveLength(1);
    expect(starts).toEqual(["ws"]);
  });

  it("keeps a running session on screen when checking it again fails", async () => {
    const m = await mountSwappable(pr);
    mounted = m;
    await waitFor(() => attached.length === 1, "the terminal to attach");
    await act(async () => m.swap({ ...pr, worktreeStatus: "checking-out" } as ReviewWorkspacePr));
    existsFailures = 1;
    await act(async () => m.swap(pr));
    await waitFor(() => existsFailures === 0, "the re-check");
    expect(textOf(m.host.innerHTML)).toContain("Read-only");
    expect(textOf(m.host.innerHTML)).not.toContain("didn't answer");
    expect(attached).toHaveLength(1);
  });

  it("shows the error when a re-check fails and the session is gone", async () => {
    const m = await mountSwappable(pr);
    mounted = m;
    await waitFor(() => attached.length === 1, "the terminal to attach");
    await act(async () => m.swap({ ...pr, worktreeStatus: "checking-out" } as ReviewWorkspacePr));
    live = false;
    startFails = true;
    await act(async () => m.swap(pr));
    await waitFor(() => textOf(m.host.innerHTML).includes("not Claude Code"), "the error");
  });

  it("waits for the checkout before starting anything", async () => {
    const pending = { ...pr, worktreeStatus: "checking-out" } as ReviewWorkspacePr;
    const m = await mountForInteraction(createElement(ClaudeTab, { ctx: ctxFor(pending) }));
    mounted = m;
    expect(textOf(m.host.innerHTML)).toContain("starts once the PR is checked out");
    expect(starts).toEqual([]);
    expect(attached).toEqual([]);
  });
});
