import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement, StrictMode } from "react";
import { finishMergeRun, getMergeRun, resetMergeRun, startMergeRun } from "../../lib/pr/mergeRun";
import type { PrSummary } from "../../lib/pr/types";
import { clearResourceCache } from "../../lib/resourceCache";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import MergeQueueSection from "./MergeQueueSection";

interface SentRequest {
  path: string;
  body: Record<string, unknown> | null;
}

const sent: SentRequest[] = [];
let mergeReply: unknown = null;
/** When set, the server answers the merge or the queue request with this error. */
let mergeFails: string | null = null;
let queueFails: string | null = null;
let holdMerge: Promise<void> | null = null;
let releaseMerge = () => {};
let holdQueue: Promise<void> | null = null;

/** Keeps the next merge request open until `releaseMerge`. */
function holdNextMerge() {
  holdMerge = new Promise<void>((resolve) => {
    releaseMerge = resolve;
  });
}

const HEAD_1 = "1".repeat(40);
const HEAD_2 = "2".repeat(40);

const entry = (number: number, headSha: string, over: Record<string, unknown> = {}) => ({
  number,
  title: `pr ${number}`,
  url: `https://github.com/o/r/pull/${number}`,
  owner: "o",
  repo: "r",
  author: "me",
  draft: false,
  state: "open",
  createdAt: "2026-01-01T00:00:00Z",
  updatedAt: "2026-01-01T00:00:00Z",
  baseRef: "main",
  headSha,
  mergeMethod: "SQUASH",
  ready: true,
  blockers: [],
  ...over,
});

const queue = {
  truncated: false,
  entries: [
    entry(1, HEAD_1),
    entry(2, HEAD_2),
    entry(3, "3".repeat(40), {
      ready: false,
      blockers: [
        {
          kind: "unsigned_commits",
          label: "2 unsigned commits on a branch that requires signed commits",
        },
        { kind: "stacked", label: "Stacked on #1, which hasn't merged" },
      ],
      stackedOn: 1,
    }),
  ],
};

// The transport is stubbed rather than lib/pr/github, so the paths and bodies
// the client builds stay under test.
stubSidecarApi({
  sidecarFetch: async (path: string, init: RequestInit = {}) => {
    sent.push({ path, body: init.body ? JSON.parse(String(init.body)) : null });
    const merge = path === "/api/github/merge-queue/merge";
    if (merge && holdMerge) await holdMerge;
    if (!merge && holdQueue) await holdQueue;
    const error = merge ? mergeFails : queueFails;
    if (error) return new Response(JSON.stringify({ error }), { status: 500 });
    const body = merge ? mergeReply : queue;
    return new Response(JSON.stringify(body), { status: 200 });
  },
});

let unmount = () => {};
const opened: PrSummary[] = [];
let mergedCalls = 0;

beforeEach(() => {
  sent.length = 0;
  opened.length = 0;
  mergedCalls = 0;
  holdMerge = null;
  holdQueue = null;
  mergeFails = null;
  queueFails = null;
  clearResourceCache();
});

afterEach(async () => {
  unmount();
  releaseMerge();
  await waitFor(() => !getMergeRun().merging, "the run to end");
  resetMergeRun();
});
afterAll(() => {
  clearResourceCache();
  resetSidecarApi();
});

async function mount({ strict = false, shows = "pr 1" } = {}) {
  const section = createElement(MergeQueueSection, {
    onReview: (pr: PrSummary) => opened.push(pr),
    onMerged: () => {
      mergedCalls++;
    },
  });
  const mounted = await mountForInteraction(
    strict ? createElement(StrictMode, null, section) : section,
  );
  unmount = mounted.unmount;
  await waitFor(() => (mounted.host.textContent ?? "").includes(shows), "the queue");
  return mounted.host;
}

const button = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === label);

describe("MergeQueueSection", () => {
  it("lists the ready PRs and says what holds up the rest", async () => {
    const host = await mount();
    const text = host.textContent ?? "";
    expect(text).toContain("Ready to merge 2");
    expect(text).toContain("Not ready 1");
    expect(text).toContain("2 unsigned commits on a branch that requires signed commits");
    expect(text).toContain("Stacked on #1, which hasn't merged");
    expect(button(host, "Merge all 2")).toBeDefined();
  });

  it("merges the ready PRs in order, pinned to their heads, once confirmed", async () => {
    mergeReply = {
      merged: [{ owner: "o", repo: "r", number: 1 }],
      stopped: { owner: "o", repo: "r", number: 2, reason: "Checks failing" },
    };
    const host = await mount();

    button(host, "Merge all 2")?.click();
    await waitFor(() => button(host, "Merge")?.disabled === false, "the confirmation");
    expect(sent.some((s) => s.path === "/api/github/merge-queue/merge")).toBe(false);

    button(host, "Merge")?.click();
    await waitFor(() => (host.textContent ?? "").includes("Stopped at #2"), "the result");
    // The queue is read again after the run.
    await waitFor(
      () => sent.filter((s) => s.path === "/api/github/merge-queue").length >= 2,
      "the refresh",
    );

    expect(sent.find((s) => s.path === "/api/github/merge-queue/merge")?.body).toEqual({
      prs: [
        { owner: "o", repo: "r", number: 1, headSha: HEAD_1 },
        { owner: "o", repo: "r", number: 2, headSha: HEAD_2 },
      ],
    });
    expect(host.textContent).toContain("Merged #1. Stopped at #2: Checks failing");
    expect(mergedCalls).toBe(1);
  });

  it("doesn't take a double click on Merge all as the answer to its confirm", async () => {
    mergeReply = { merged: [], stopped: null };
    const host = await mount();
    const merges = () => sent.filter((s) => s.path === "/api/github/merge-queue/merge").length;

    button(host, "Merge all 2")?.click();
    await waitFor(() => button(host, "Merge") !== undefined, "the confirmation");
    button(host, "Merge")?.click();
    expect(merges()).toBe(0);
    expect(button(host, "Merge")).toBeDefined();

    await waitFor(() => button(host, "Merge")?.disabled === false, "the button to arm");
    button(host, "Merge")?.click();
    await waitFor(() => (host.textContent ?? "").includes("Nothing merged."), "the result");
    expect(merges()).toBe(1);
  });

  it("keeps a run going when the section is left, and reports it on return", async () => {
    mergeReply = { merged: [{ owner: "o", repo: "r", number: 1 }], stopped: null };
    holdNextMerge();
    const first = await mount();
    button(first, "Merge all 2")?.click();
    await waitFor(() => button(first, "Merge")?.disabled === false, "the confirmation");
    button(first, "Merge")?.click();
    await waitFor(() => button(first, "Merging…") !== undefined, "the run");
    unmount();

    const second = await mount();
    expect(button(second, "Merging…")?.disabled).toBe(true);
    releaseMerge();
    await waitFor(() => (second.textContent ?? "").includes("Merged #1."), "the result");
    expect(button(second, "Merge all 2")?.disabled).toBe(false);
    unmount();

    // The result has been seen, so it isn't shown again.
    expect((await mount()).textContent).not.toContain("Merged #1.");
  });

  it("reports a run that ended while the section was closed, in StrictMode too", async () => {
    mergeReply = { merged: [{ owner: "o", repo: "r", number: 1 }], stopped: null };
    holdNextMerge();
    const first = await mount();
    button(first, "Merge all 2")?.click();
    await waitFor(() => button(first, "Merge")?.disabled === false, "the confirmation");
    button(first, "Merge")?.click();
    await waitFor(() => button(first, "Merging…") !== undefined, "the run");
    unmount();
    releaseMerge();
    await waitFor(() => !getMergeRun().merging, "the run to end");

    expect((await mount({ strict: true })).textContent).toContain("Merged #1.");
    expect(getMergeRun().message).toBe("Merged #1.");
  });

  it("shows why a run failed and lets another start", async () => {
    mergeFails = "GitHub is down";
    const host = await mount();
    button(host, "Merge all 2")?.click();
    await waitFor(() => button(host, "Merge")?.disabled === false, "the confirmation");
    button(host, "Merge")?.click();
    await waitFor(() => (host.textContent ?? "").includes("GitHub is down"), "the error");
    expect(button(host, "Merge all 2")?.disabled).toBe(false);
  });

  it("shows the result before the queue has been read again", async () => {
    mergeReply = { merged: [{ owner: "o", repo: "r", number: 1 }], stopped: null };
    const host = await mount();
    let releaseQueue = () => {};
    holdQueue = new Promise<void>((resolve) => {
      releaseQueue = resolve;
    });
    button(host, "Merge all 2")?.click();
    await waitFor(() => button(host, "Merge")?.disabled === false, "the confirmation");
    button(host, "Merge")?.click();
    await waitFor(() => (host.textContent ?? "").includes("Merged #1."), "the result");
    expect(button(host, "Merging…")).toBeUndefined();
    releaseQueue();
  });

  it("shows a finished run's result even when the queue can't load", async () => {
    startMergeRun();
    finishMergeRun({ message: "Merged #1." });
    queueFails = "no queue";
    expect((await mount({ shows: "no queue" })).textContent).toContain("Merged #1.");
  });

  it("refuses a second run until the first ends", () => {
    expect(startMergeRun()).toBe(true);
    expect(startMergeRun()).toBe(false);
    finishMergeRun({ message: "Merged #1." });
    expect(startMergeRun()).toBe(true);
    finishMergeRun({ message: "Merged #1." });
  });

  it("opens a PR from its row", async () => {
    const host = await mount();
    const row = [...host.querySelectorAll("button")].find((b) =>
      (b.textContent ?? "").includes("pr 3"),
    );
    row?.click();
    expect(opened.map((p) => p.ref)).toEqual([
      { provider: "github", owner: "o", repo: "r", number: 3 },
    ]);
  });
});
