import { afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { createElement } from "react";
import { invalidatePrefix } from "../../../lib/resourceCache";
import type { ReviewWorkspacePr } from "../../../lib/reviewWorkspaces/api";
import { reviewWorkspacePrefix } from "../../../lib/reviewWorkspaces/cache";
import type {
  DecisionCheckResult,
  DecisionChecksState,
} from "../../../lib/reviewWorkspaces/decisionChecks";
import { mountForInteraction, waitFor } from "../../../test/render";
import { resetReviewApi, stubReviewApi } from "../../../test/reviewWorkspacesApi";
import DecisionChecks from "./DecisionChecks";

const HEAD = "h".repeat(40);
const BASE = "b".repeat(40);
const pr = {
  id: "pr-decision",
  status: "ready",
  worktreeStatus: "ready",
  headSha: HEAD,
  mergeBaseSha: BASE,
} as ReviewWorkspacePr;

const result = (over: Partial<DecisionCheckResult> = {}): DecisionCheckResult => ({
  status: "passed",
  files: [],
  passedFiles: 2,
  skippedBinary: 0,
  skippedLockfiles: 0,
  ...over,
});

const state = (
  results: (DecisionCheckResult | null)[],
  over: Partial<DecisionChecksState> = {},
): DecisionChecksState => ({
  modelReady: true,
  checks: results.map((r, i) => ({
    name: `Check ${i + 1}`,
    question: "Any?",
    asksAbout: "changedFiles",
    result: r,
  })),
  resultHeadSha: HEAD,
  resultMergeBaseSha: BASE,
  resultModel: "judge-1",
  run: null,
  ...over,
});

const run = (over: Partial<NonNullable<DecisionChecksState["run"]>> = {}) => ({
  id: "r1",
  status: "succeeded" as const,
  error: null,
  live: false,
  ...over,
});

let current: DecisionChecksState;
let starts = 0;
let reads = 0;
let cancelled: string[] = [];
let unmount = () => {};

beforeEach(() => {
  starts = 0;
  reads = 0;
  cancelled = [];
  invalidatePrefix(reviewWorkspacePrefix(pr.id));
  stubReviewApi({
    getDecisionChecks: async () => {
      reads++;
      return current;
    },
    startDecisionChecks: async () => {
      starts++;
      current = { ...current, run: run({ status: "running", live: true }) };
      return { runId: "r1", existing: false };
    },
    cancelAgentRun: async (id) => {
      cancelled.push(id);
      current = { ...current, run: run({ status: "cancelled" }) };
    },
  });
});

afterEach(() => {
  unmount();
  resetReviewApi();
});

async function mount(next: DecisionChecksState, opened: string[] = []) {
  current = next;
  const view = await mountForInteraction(
    createElement(DecisionChecks, {
      workspaceId: "ws",
      pr,
      claimsResult: "",
      onOpen: {
        open: (path, line) => opened.push(line ? `${path}:${line}` : path),
        canOpen: () => true,
      },
    }),
  );
  unmount = view.unmount;
  await waitFor(() => reads > 0, "the checks read");
  return view.host;
}

const button = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === label);

describe("DecisionChecks", () => {
  it("shows nothing for a repo with no checks", async () => {
    const host = await mount(state([]));
    expect(host.textContent).toBe("");
  });

  it("says when no decision model is set up, and can't run", async () => {
    const host = await mount(state([null], { modelReady: false, resultHeadSha: null }));
    await waitFor(() => button(host, "Run") !== undefined, "the card");
    expect(host.textContent).toContain("No decision model is set up");
    expect(host.textContent).toContain("Experimental");
    expect(host.textContent).toContain("Not run");
    expect(button(host, "Run")?.disabled).toBe(true);
  });

  it("shows each status with its file, probability and reason", async () => {
    const opened: string[] = [];
    const file = { path: "src/a.ts", probability: null, note: null };
    const host = await mount(
      state([
        result({
          status: "failed",
          files: [{ ...file, status: "failed", probability: 0.934, note: "Logs the token." }],
        }),
        result({ status: "unsure", files: [{ ...file, status: "unsure", probability: 0.5 }] }),
        result({
          status: "notJudged",
          files: [{ ...file, status: "notJudged", note: "too big" }],
        }),
        result({ skippedBinary: 1 }),
        result({ status: "notJudged", passedFiles: 0 }),
      ]),
      opened,
    );
    await waitFor(() => host.querySelectorAll("li").length > 0, "the checks");
    const rows = [...host.querySelectorAll("section > ul > li")].map((li) => li.textContent);
    expect(rows[0]).toContain("Failed");
    expect(host.querySelector('[title*="breaks the rule"]')?.textContent).toBe("93%");
    expect(rows[0]).toContain("Logs the token.");
    expect(rows[1]).toContain("Unsure");
    expect(rows[2]).toContain("Not judged");
    expect(rows[2]).toContain("too big");
    expect(rows[3]).toContain("Passed");
    expect(rows[3]).toContain("2 passed, 1 binary skipped");
    expect(rows[4]).toContain("No changed file was judged.");
    button(host, "src/a.ts")?.click();
    expect(opened).toEqual(["src/a.ts"]);
  });

  it("says how many lockfiles were skipped, and why a file wasn't judged", async () => {
    const note = "the decision model stopped answering before its turn";
    const file = { path: "src/a.ts", status: "notJudged" as const, probability: null, note };
    const host = await mount(
      state([
        result({ skippedBinary: 1, skippedLockfiles: 2 }),
        result({ status: "notJudged", passedFiles: 0, skippedLockfiles: 1 }),
        result({ status: "notJudged", passedFiles: 0, files: [file] }),
      ]),
    );
    await waitFor(() => host.querySelectorAll("li").length > 0, "the checks");
    const rows = [...host.querySelectorAll("section > ul > li")].map((li) => li.textContent);
    expect(rows[0]).toContain("Files: 2 passed, 1 binary skipped, 2 lockfiles skipped.");
    expect(rows[1]).toContain("Files: 1 lockfile skipped, so nothing was judged.");
    expect(rows[2]).toContain(note);
    expect(rows[2]).not.toContain("Files:");
  });

  it("shows a claim's words, its cited line and the reason", async () => {
    const opened: string[] = [];
    const claim = { status: "failed" as const, probability: null, note: "It only logs." };
    const nothing = { path: "", status: "notJudged" as const, probability: null };
    const results = [
      result({
        status: "failed",
        passedFiles: 1,
        files: [
          {
            ...claim,
            path: "src/a.ts",
            line: 4,
            claim: "Retries a failed call",
            probability: 0.9,
          },
          { ...claim, path: "src/a.ts", line: 4, claim: "Gives up after three tries" },
        ],
      }),
      result({
        status: "notJudged",
        passedFiles: 0,
        files: [{ ...nothing, note: "run the Claim ledger check first" }],
      }),
    ];
    const next = state(results);
    for (const check of next.checks) check.asksAbout = "claims";
    const host = await mount(next, opened);
    await waitFor(() => host.querySelectorAll("li").length > 0, "the checks");
    const rows = [...host.querySelectorAll("section > ul > li")].map((li) => li.textContent);
    expect(rows[0]).toContain("Claims: 1 passed.");
    expect(rows[0]).toContain("Retries a failed call");
    expect(rows[0]).toContain("Gives up after three tries");
    expect(rows[0]).toContain("It only logs.");
    expect(host.querySelector('[title*="support this claim"]')?.textContent).toBe("90%");
    expect(rows[1]).toContain("Not judged");
    expect(rows[1]).toContain("run the Claim ledger check first");
    expect(rows[1]).not.toContain("No changed file");
    expect(rows[1]).not.toContain("Claims:");
    button(host, "src/a.ts:4")?.click();
    expect(opened).toEqual(["src/a.ts:4"]);
  });

  it("marks answers from an older head", async () => {
    const host = await mount(state([result()], { resultHeadSha: "0123456789" }));
    await waitFor(() => host.textContent !== "", "the card");
    expect(host.textContent).toContain("older head (0123456)");
  });

  it("marks answers from an older base", async () => {
    const host = await mount(state([result()], { resultMergeBaseSha: "0123456789" }));
    await waitFor(() => host.textContent !== "", "the card");
    expect(host.textContent).toContain("older base");
  });

  it("doesn't mark answers for the PR as it is now", async () => {
    const host = await mount(state([result()]));
    await waitFor(() => host.textContent !== "", "the card");
    expect(host.textContent).not.toContain("older");
  });

  it("starts a run, then cancels it", async () => {
    const host = await mount(state([null]));
    await waitFor(() => button(host, "Run") !== undefined, "the Run button");
    button(host, "Run")?.click();
    await waitFor(() => button(host, "Cancel") !== undefined, "the running run");
    expect(starts).toBe(1);
    expect(button(host, "Run")).toBeUndefined();
    button(host, "Cancel")?.click();
    await waitFor(() => button(host, "Re-run") !== undefined, "the cancelled run");
    expect(cancelled).toEqual(["r1"]);
    expect(host.textContent).toContain("The last run was cancelled.");
  });

  it("shows a run's answers once it ends, without a click", async () => {
    const every = globalThis.setInterval;
    const poll = spyOn(globalThis, "setInterval").mockImplementation(((fn: () => void) =>
      every(fn, 5)) as typeof setInterval);
    try {
      const host = await mount(state([null], { run: run({ status: "running", live: true }) }));
      await waitFor(() => button(host, "Cancel") !== undefined, "the running run");
      current = state([result()], { run: run() });
      await waitFor(() => button(host, "Re-run") !== undefined, "the finished run");
      expect(host.textContent).toContain("2 passed");
    } finally {
      poll.mockRestore();
    }
  });

  it("can't cancel a run in another Yarvis instance", async () => {
    const host = await mount(state([null], { run: run({ status: "running", live: false }) }));
    await waitFor(() => host.textContent !== "", "the card");
    expect(host.textContent).toContain("Running in another Yarvis instance");
    expect(host.querySelectorAll("button")).toHaveLength(0);
  });

  it("says why the last run failed or couldn't start", async () => {
    const host = await mount(
      state([null], { run: run({ status: "failed", error: "no checkout" }) }),
    );
    await waitFor(() => button(host, "Re-run") !== undefined, "the failed run");
    expect(host.textContent).toContain("The last run failed: no checkout");
    stubReviewApi({
      startDecisionChecks: async () => {
        throw new Error("the checkout is moving");
      },
    });
    button(host, "Re-run")?.click();
    await waitFor(() => host.querySelector('[role="alert"]') !== null, "the error");
    expect(host.querySelector('[role="alert"]')?.textContent).toBe("the checkout is moving");
  });
});
