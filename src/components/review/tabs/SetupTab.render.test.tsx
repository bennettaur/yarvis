import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { ReviewProgressEvent, ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import { mountForInteraction, waitFor } from "../../../test/render";
import { resetReviewApi, stubReviewApi } from "../../../test/reviewWorkspacesApi";
import SetupTab from "./SetupTab";
import type { TabContext } from "./types";

const ref = { provider: "github" as const, owner: "octo", repo: "repo", number: 7 };
const pr = {
  id: "pr1",
  ref,
  setupConsent: "granted",
  setupHeadSha: "abcdef0123456789",
  setupStatus: "succeeded",
  setupLog: "installed 12 packages\n",
} as ReviewWorkspacePr;

let setupOpened = 0;
const ctx = (over: Partial<ReviewWorkspacePr> = {}): TabContext => ({
  workspaceId: "ws",
  pr: { ...pr, ...over },
  prRef: ref,
  diffMode: "split",
  openTab: () => {},
  openSetup: () => {
    setupOpened++;
  },
});

const stream = (events: ReviewProgressEvent[], end: Promise<void> = Promise.resolve()) =>
  stubReviewApi({
    followReviewPrProgress: async function* () {
      yield* events;
      await end;
    },
  });

let unmount = () => {};
afterEach(() => {
  unmount();
  setupOpened = 0;
});
afterAll(resetReviewApi);

async function mount(over: Partial<ReviewWorkspacePr> = {}) {
  const mounted = await mountForInteraction(createElement(SetupTab, { ctx: ctx(over) }));
  unmount = mounted.unmount;
  return mounted;
}
const runAgain = (host: HTMLElement) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === "Run again…");

describe("SetupTab", () => {
  it("shows how a finished run ended, the commit it ran on and the output kept", async () => {
    const { host } = await mount();
    expect(host.textContent).toContain("octo/repo#7");
    expect(host.textContent).toContain("Setup finished at abcdef0");
    expect(host.textContent).toContain("installed 12 packages");
    expect(runAgain(host)).toBeUndefined();
  });

  it("shows a failed run's output and offers to run it again", async () => {
    const { host } = await mount({
      setupStatus: "failed",
      setupLog: "<b>boom</b>\nsetup script exited 3\n",
    });
    expect(host.textContent).toContain("Setup failed");
    expect(host.textContent).toContain("<b>boom</b>");
    expect(host.querySelector("b")).toBeNull();
    runAgain(host)?.click();
    expect(setupOpened).toBe(1);
  });

  it("follows the output while setup runs", async () => {
    let finish = () => {};
    stream(
      [
        { type: "start", phase: "setup" },
        { type: "log", text: "resolving\n" },
        { type: "log", text: "installing\n" },
      ],
      new Promise((resolve) => {
        finish = resolve;
      }),
    );
    const { host } = await mount({ setupStatus: "running", setupLog: null });
    expect(host.textContent).toContain("Setup is running");
    await waitFor(
      () => host.querySelector("pre")?.textContent === "resolving\ninstalling\n",
      "the output so far",
    );
    expect(runAgain(host)).toBeUndefined();
    finish();
  });

  it("says so when a run marked running has nothing to follow", async () => {
    stream([]);
    const { host } = await mount({ setupStatus: "running", setupLog: null });
    await waitFor(() => runAgain(host) !== undefined, "the way to run it again");
    expect(host.textContent).toContain("There is no output to follow");
    expect(host.textContent).not.toContain("Waiting for output");
  });

  it("picks up the output of a run started again after the first was lost", async () => {
    let attempts = 0;
    const end = new Promise<void>(() => {});
    stubReviewApi({
      followReviewPrProgress: async function* () {
        if (++attempts === 1) return;
        if (attempts === 2) throw new Error("connection lost");
        yield { type: "log", text: "second run\n" };
        await end;
      },
    });
    const { host } = await mount({ setupStatus: "running", setupLog: null });
    await waitFor(() => runAgain(host) !== undefined, "the way to run it again");
    await waitFor(
      () => host.querySelector("pre")?.textContent === "second run\n",
      "the new run's output",
      10_000,
    );
    expect(runAgain(host)).toBeUndefined();
    expect(host.querySelector('[role="alert"]')).toBeNull();
  }, 15_000);

  it("doesn't take another run's output for setup's", async () => {
    stream([
      { type: "start", phase: "refresh" },
      { type: "log", text: "fetching\n" },
      { type: "done", phase: "refresh", status: "ready", error: null },
    ]);
    const { host } = await mount({ setupStatus: "running", setupLog: null });
    await waitFor(() => runAgain(host) !== undefined, "the way to run it again");
    expect(host.textContent).not.toContain("fetching");
  });

  it("keeps only the end of a very long output", async () => {
    stream(
      [
        { type: "log", text: `first${"x".repeat(300 * 1024)}` },
        { type: "log", text: "last" },
      ],
      new Promise(() => {}),
    );
    const { host } = await mount({ setupStatus: "running", setupLog: null });
    await waitFor(
      () => host.querySelector("pre")?.textContent?.endsWith("last") === true,
      "the end",
    );
    expect(host.querySelector("pre")?.textContent).toHaveLength(64 * 1024);
  });

  it("keeps to the end of the output until the reader scrolls up", async () => {
    let more = () => {};
    const next = new Promise<void>((resolve) => {
      more = resolve;
    });
    let evenMore = () => {};
    const last = new Promise<void>((resolve) => {
      evenMore = resolve;
    });
    stubReviewApi({
      followReviewPrProgress: async function* () {
        yield { type: "log", text: "one\n" };
        await next;
        yield { type: "log", text: "two\n" };
        await last;
        yield { type: "log", text: "three\n" };
        await new Promise(() => {});
      },
    });
    const { host } = await mount({ setupStatus: "running", setupLog: null });
    const pane = host.querySelector("pre") as HTMLPreElement;
    const shows = (text: string) => waitFor(() => pane.textContent?.endsWith(text) === true, text);
    await shows("one\n");
    Object.defineProperty(pane, "scrollHeight", { value: 500 });
    Object.defineProperty(pane, "clientHeight", { value: 100 });
    more();
    await shows("two\n");
    expect(pane.scrollTop).toBe(500);
    pane.scrollTop = 50;
    pane.dispatchEvent(new Event("scroll", { bubbles: true }));
    evenMore();
    await shows("three\n");
    expect(pane.scrollTop).toBe(50);
  });

  it("names no commit once a rerun was declined", async () => {
    const { host } = await mount({ setupStatus: "failed", setupConsent: "declined" });
    expect(host.textContent).toContain("Setup failed");
    expect(host.textContent).not.toContain("abcdef0");
  });
});
