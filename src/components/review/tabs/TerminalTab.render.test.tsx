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
  starts = [];
  attached = [];
  exit = null;
  stubPtyApi({
    ptyExists: async () => {
      if (existsFails) throw new Error("the core didn't answer");
      return live;
    },
    startReviewShell: async (...args) => {
      starts.push(args);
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

describe("TerminalTab", () => {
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
  });

  it("can't open before the PR is checked out", async () => {
    const m = await mountTab({ ...pr, worktreeStatus: "checking-out" } as ReviewWorkspacePr);
    await waitFor(() => shown().includes("Open terminal"), "the warning");
    expect(buttonNamed(m.host, "Open terminal")?.disabled).toBe(true);
  });

  it("offers a retry when it can't tell whether a shell runs", async () => {
    existsFails = true;
    const m = await mountTab();
    await waitFor(() => shown().includes("Retry"), "the retry");
    existsFails = false;
    buttonNamed(m.host, "Retry")?.click();
    await waitFor(() => shown().includes("Open terminal"), "the warning");
  });
});
