import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { AttentionNavTarget } from "../../lib/attention";
import type { ReportSuggestion, ReportSuggestions } from "../../lib/verificationReports";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import Suggestions from "./Suggestions";

const suggestion = (id: string, workspaceId: string | null = null): ReportSuggestion => ({
  id,
  title: `Change ${id}`,
  change: "Skip retries a queue already handles.",
  evidence: "Bugs: 6 rejected; on 4 PRs",
  started: workspaceId !== null,
  workspaceId,
});

let sent: [string, unknown][] = [];
let fails = false;
const mounted: (() => void)[] = [];

beforeEach(() => {
  stubSidecarApi({
    sidecarFetch: async (path: string, init: RequestInit = {}) => {
      sent.push([path, init.body ? JSON.parse(init.body as string) : null]);
      return new Response(
        JSON.stringify(fails ? { error: "Add the repo" } : { workspaceId: "w1" }),
        {
          status: fails ? 409 : 200,
        },
      );
    },
  });
});

afterEach(() => {
  for (const unmount of mounted.splice(0)) unmount();
  sent = [];
  fails = false;
});

afterAll(resetSidecarApi);

async function mount(
  items: ReportSuggestion[],
  state: ReportSuggestions["state"] = "done",
  run: Partial<ReportSuggestions> = {},
) {
  let changed = 0;
  const opened: AttentionNavTarget[] = [];
  const { host, unmount } = await mountForInteraction(
    createElement(Suggestions, {
      reportId: "r1",
      suggestions: {
        state,
        error: state === "failed" ? "it timed out" : null,
        leftOut: { named: 0, repeated: 0, unsupported: 0, overLimit: 0 },
        costUsd: null,
        items,
        ...run,
      },
      onChanged: async () => {
        changed += 1;
      },
      onOpen: (target) => opened.push(target),
    }),
    0,
  );
  mounted.push(unmount);
  const button = (text: string) =>
    [...host.querySelectorAll("button")].find((b) => b.textContent?.includes(text));
  return { host, button, opened, changes: () => changed };
}

describe("Suggestions", () => {
  it("sends only the ticked ones to one session", async () => {
    const { host, button, changes } = await mount([
      suggestion("a"),
      suggestion("b"),
      suggestion("c"),
    ]);
    expect(button("Start a session")?.disabled).toBe(true);
    const boxes = host.querySelectorAll<HTMLInputElement>('input[type="checkbox"]');
    boxes[0]?.click();
    boxes[2]?.click();
    await waitFor(() => !!button("Start a session with 2"), "the count");
    button("Start a session with 2")?.click();
    await waitFor(() => changes() === 1, "the report to reload");
    expect(sent).toEqual([["/api/verification-reports/r1/session", { suggestionIds: ["a", "c"] }]]);
  });

  it("keeps the ticks and says why when no session could start", async () => {
    fails = true;
    const { host, button, changes } = await mount([suggestion("a")]);
    host.querySelector<HTMLInputElement>('input[type="checkbox"]')?.click();
    await waitFor(() => !!button("Start a session with 1"), "the count");
    button("Start a session with 1")?.click();
    await waitFor(() => changes() === 1, "the report to reload");
    await waitFor(() => button("Start a session with 1")?.disabled === false, "the button");
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("Add the repo");
  });

  it("links a started one to its workspace and offers no second session", async () => {
    const { host, button, opened } = await mount([suggestion("a", "w1")]);
    expect(host.querySelector<HTMLInputElement>("input")?.disabled).toBe(true);
    expect(button("Start a session")).toBeUndefined();
    expect(button("Dismiss")).toBeUndefined();
    button("Open workspace")?.click();
    expect(opened).toEqual([{ type: "workspace", workspaceId: "w1" }]);
  });

  it("says how many were left out and why, and what the run cost", async () => {
    const leftOut = { named: 6, repeated: 8, unsupported: 0, overLimit: 0 };
    const { host } = await mount([], "done", { leftOut, costUsd: 0.042 });
    expect(host.textContent).toContain(
      "6 left out: they named something from your PRs. 8 left out: they were suggested before. Asking cost $0.04.",
    );
    expect(host.textContent).not.toContain("supports");
    expect((await mount([])).host.textContent).not.toContain("left out");
  });

  it("dismisses one", async () => {
    const { button, changes } = await mount([suggestion("a")]);
    button("Dismiss")?.click();
    await waitFor(() => changes() === 1, "the report to reload");
    expect(sent[0]?.[0]).toBe("/api/improvements/a/dismiss");
  });

  it("offers another try only after a run that failed", async () => {
    const { host, button, changes } = await mount([], "failed");
    expect(host.textContent).toContain("Couldn't get suggestions: it timed out");
    button("Try again")?.click();
    await waitFor(() => changes() === 1, "the report to reload");
    expect(sent[0]?.[0]).toBe("/api/verification-reports/r1/suggestions");
    expect((await mount([], "tooFewAnswers")).button("Try again")).toBeUndefined();
  });
});
