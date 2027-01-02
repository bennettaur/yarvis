import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { act, createElement } from "react";
import type { ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import { resetPtyApi, stubPtyApi } from "../../../test/ptyApi";
import { mountForInteraction, textOf, waitFor } from "../../../test/render";
import TerminalTab from "./TerminalTab";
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
let existsFails: boolean;
let startFails: boolean;
let attachFails: boolean;
/** When set, the next `ptyExists` waits on it, then gives the answer it had when asked. */
let heldCheck: Promise<void> | null;
/** When set, a start waits on it. */
let heldStart: Promise<void> | null;
let checks: number;
let starts: unknown[][];
let attached: unknown[][];
let exit: (() => void) | null;
let mounted: Awaited<ReturnType<typeof mountForInteraction>> | null = null;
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
  existsFails = false;
  startFails = false;
  attachFails = false;
  heldCheck = null;
  heldStart = null;
  checks = 0;
  starts = [];
  attached = [];
  exit = null;
  stubPtyApi({
    ptyExists: async () => {
      checks++;
      const answer = live;
      const held = heldCheck;
      heldCheck = null;
      await held;
      if (existsFails) throw new Error("the core didn't answer");
      return answer;
    },
    startReviewShell: async (...args) => {
      starts.push(args);
      await heldStart;
      if (startFails) throw new Error("too many terminals are open");
      live = true;
    },
    attachPty: async (id, _cols, _rows, cwd) => {
      attached.push([id, cwd]);
      if (attachFails) throw new Error("this pull request's terminal has ended");
      return { scrollback: [], endOffset: 0 };
    },
    resizePty: async () => {},
    writePty: async () => {},
    onPtyOutput: async () => () => {},
    onPtyExit: async (_id, cb) => {
      exit = cb;
      return () => {};
    },
  });
});

afterEach(() => {
  mounted?.unmount();
  mounted = null;
  setPageHidden(false);
});

afterAll(() => {
  if (installedObserver) globalWithObserver.IntersectionObserver = undefined;
  resetPtyApi();
});

const buttonNamed = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === label);

const shown = () => textOf(mounted?.host.innerHTML ?? "");

async function mountTab(p = pr) {
  const m = await mountForInteraction(createElement(TerminalTab, { ctx: ctxFor(p) }));
  mounted = m;
  return m;
}

function setPageHidden(hidden: boolean) {
  Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
}

/** Shows the page, which makes a poll paused by hiding it check at once. */
async function checkNow() {
  const before = checks;
  setPageHidden(false);
  await act(async () => document.dispatchEvent(new Event("visibilitychange")));
  await waitFor(() => checks > before, "the next check");
}

/** A promise and the function that settles it. */
function hold() {
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { held, release };
}

describe("TerminalTab", () => {
  it("offers nothing until it knows whether a shell runs", async () => {
    const { held, release } = hold();
    heldCheck = held;
    await mountTab();
    expect(shown()).toContain("Looking for the terminal");
    expect(shown()).not.toContain("Open terminal");
    await act(async () => release());
    await waitFor(() => shown().includes("Open terminal"), "the warning");
  });

  it("warns before opening a shell, and opens it only on the click", async () => {
    const m = await mountTab();
    await waitFor(() => shown().includes("Open terminal"), "the warning");
    expect(shown()).toContain("not sandboxed");
    expect(shown()).toContain("runs as you, with your files, your credentials");
    expect(shown()).toContain("holds code from this PR");
    expect(starts).toEqual([]);
    expect(attached).toEqual([]);

    buttonNamed(m.host, "Open terminal")?.click();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    // The PR is named, and no folder is sent with it.
    expect(starts).toEqual([["ws", "pr1"]]);
    expect(attached).toEqual([["review-shell:pr1", undefined]]);
  });

  it("shows a shell that is already running without starting one", async () => {
    live = true;
    await mountTab();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    expect(starts).toEqual([]);
  });

  it("warns again once the shell has ended", async () => {
    live = true;
    await mountTab();
    await waitFor(() => exit !== null, "the exit listener");
    live = false;
    await act(async () => exit?.());
    expect(shown()).toContain("not sandboxed");
    expect(shown()).toContain("Open terminal");
    expect(starts).toEqual([]);
  });

  it("ignores a check from before the shell ended that answers after it", async () => {
    live = true;
    setPageHidden(true);
    const m = await mountTab();
    await waitFor(() => exit !== null, "the exit listener");
    const { held, release } = hold();
    heldCheck = held;
    await checkNow();
    live = false;
    await act(async () => exit?.());
    await act(async () => release());
    expect(shown()).toContain("Open terminal");
    expect(attached.length).toBe(1);

    // A new shell gets a terminal of its own.
    buttonNamed(m.host, "Open terminal")?.click();
    await waitFor(() => attached.length === 2, "the terminal to attach");
  });

  it("keeps the terminal when a later check fails", async () => {
    live = true;
    setPageHidden(true);
    await mountTab();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    existsFails = true;
    await checkNow();
    expect(shown()).toContain("Not sandboxed");
    expect(shown()).not.toContain("Retry");
    expect(attached.length).toBe(1);
  });

  it("leaves the keyboard with a comment being written when the shell comes up", async () => {
    setPageHidden(true);
    await mountTab();
    await waitFor(() => shown().includes("Open terminal"), "the warning");
    const comment = document.createElement("textarea");
    document.body.append(comment);
    comment.focus();
    live = true;
    await checkNow();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    expect(document.activeElement).toBe(comment);
    comment.remove();
  });

  it("warns again when the shell ends before the terminal attaches", async () => {
    live = true;
    attachFails = true;
    await mountTab();
    await waitFor(() => shown().includes("has ended"), "the refused attach");
    live = false;
    await waitFor(() => shown().includes("Open terminal"), "the warning", 6_000);
  }, 10_000);

  it("says why the shell couldn't open, and keeps the warning", async () => {
    startFails = true;
    const m = await mountTab();
    await waitFor(() => shown().includes("Open terminal"), "the warning");
    buttonNamed(m.host, "Open terminal")?.click();
    await waitFor(() => shown().includes("too many terminals are open"), "the error");
    expect(shown()).toContain("not sandboxed");
    expect(attached).toEqual([]);

    // Trying again clears the error, and can't be pressed twice.
    startFails = false;
    const { held, release } = hold();
    heldStart = held;
    buttonNamed(m.host, "Open terminal")?.click();
    await waitFor(() => buttonNamed(m.host, "Opening…") !== undefined, "the opening state");
    expect(buttonNamed(m.host, "Opening…")?.disabled).toBe(true);
    expect(shown()).not.toContain("too many terminals are open");
    release();
    await waitFor(() => attached.length > 0, "the terminal to attach");
  });

  const notCheckedOut: Partial<ReviewWorkspacePr>[] = [
    { worktreeStatus: "checking-out" },
    { status: "cloning" },
    { headSha: null },
  ];
  for (const change of notCheckedOut) {
    it(`can't open before the PR is checked out: ${JSON.stringify(change)}`, async () => {
      const m = await mountTab({ ...pr, ...change });
      await waitFor(() => shown().includes("Open terminal"), "the warning");
      expect(buttonNamed(m.host, "Open terminal")?.disabled).toBe(true);
    });
  }

  it("offers a retry when it can't tell whether a shell runs", async () => {
    existsFails = true;
    const m = await mountTab();
    await waitFor(() => shown().includes("Retry"), "the retry");
    existsFails = false;
    buttonNamed(m.host, "Retry")?.click();
    await waitFor(() => shown().includes("Open terminal"), "the warning");
  });
});
