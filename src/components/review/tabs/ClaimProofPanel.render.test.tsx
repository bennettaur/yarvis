import { afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { VerificationClaim } from "../../../lib/reviewWorkspaces/verification";
import { mountForInteraction, waitFor } from "../../../test/render";
import { resetReviewApi, stubReviewApi } from "../../../test/reviewWorkspacesApi";
import ClaimProofPanel from "./ClaimProofPanel";

let unmount = () => {};
afterEach(() => {
  unmount();
  resetReviewApi();
});

const claim: VerificationClaim = {
  claim: "Retries three times",
  source: "title",
  status: "verified",
  support: "tested",
  evidence: "e",
  test: { path: "src/send.test.ts", line: 4 },
  proofTest: {
    name: "retries",
    reason: "Fails unless it retries",
    slow: true,
    keepsBehaviour: false,
  },
};

async function mount(over: Partial<Parameters<typeof ClaimProofPanel>[0]> = {}) {
  const bodies: unknown[] = [];
  stubReviewApi({
    startClaimProof: async (_ws, _pr, body) => {
      bodies.push(body);
      return { runId: "p1", existing: false };
    },
  });
  const mounted = await mountForInteraction(
    createElement(ClaimProofPanel, {
      workspaceId: "ws",
      prId: "pr1",
      headSha: "h",
      claimsRunId: "c1",
      claims: [claim, { ...claim, claim: "Has no test", proofTest: undefined }],
      run: undefined,
      gate: { blocked: null },
      onOpenSetup: () => {},
      ...over,
    }),
  );
  unmount = mounted.unmount;
  const button = (label: string) =>
    [...mounted.host.querySelectorAll("button")].find((b) => b.textContent === label);
  return { host: mounted.host, button, bodies };
}

describe("ClaimProofPanel", () => {
  it("lists each test with its reason and cost, and runs them on one click", async () => {
    const { host, button, bodies } = await mount();
    expect(host.querySelector("summary")?.textContent).toBe(
      "1 claim has a test that could prove it",
    );
    expect(host.textContent).toContain("retries: Fails unless it retries (slow)");
    expect(host.textContent).not.toContain("Has no test");
    button("Run these tests")?.click();
    await waitFor(() => bodies.length === 1, "the start");
    expect(bodies).toEqual([{ headSha: "h", claimsRunId: "c1", confirmRunTests: false }]);
    await waitFor(() => !!button("Run these tests"), "the button to come back");
  });

  it("says what it knows about each test, and how many are left after a stopped run", async () => {
    const test = { name: "retries", reason: "r", keepsBehaviour: true };
    const proof = (outcome: "proved" | "not-run") => ({ outcome, reason: "", current: true });
    const { host } = await mount({
      claims: [
        { ...claim, proof: proof("proved") },
        { ...claim, claim: "Changes nothing", proofTest: test, proof: proof("not-run") },
      ],
      run: { id: "p1", status: "cancelled", error: null, current: true },
    });
    expect(host.querySelector("summary")?.textContent).toBe("1 of 2 claims' tests haven't run yet");
    const item = [...host.querySelectorAll("li")].pop()?.textContent;
    expect(item).toContain("Should pass with and without the change.");
    expect(item).not.toMatch(/quick|slow/);
  });

  it("asks for the yes a repo with no setup script needs", async () => {
    const { host, button, bodies } = await mount({
      gate: { blocked: { reason: "r", needsTestConfirmation: true } },
    });
    expect(host.textContent).toContain("Starting is your agreement to run this PR's tests.");
    button("Run these tests")?.click();
    await waitFor(() => bodies.length === 1, "the start");
    expect(bodies).toEqual([{ headSha: "h", claimsRunId: "c1", confirmRunTests: true }]);
    await waitFor(() => !!button("Run these tests"), "the button to come back");
  });

  it("can't run them before setup, and says why nothing ran", async () => {
    const { host, button } = await mount({
      gate: { blocked: { reason: "setup hasn't run" } },
      run: { id: "p1", status: "failed", error: "the test sandbox is unavailable", current: true },
    });
    expect(host.textContent).toContain("setup hasn't run");
    expect(button("Run these tests")).toBeUndefined();
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("sandbox is unavailable");
  });

  it("stops a run, and lets the user try again when it couldn't", async () => {
    let refuse = true;
    let stops = 0;
    const { host, button } = await mount({
      run: { id: "p1", status: "running", error: null, current: true },
    });
    stubReviewApi({
      cancelClaimProof: async () => {
        stops++;
        if (refuse) throw new Error("running in another Yarvis instance");
      },
    });
    button("Stop")?.click();
    await waitFor(() => !!host.querySelector('[role="alert"]'), "the error");
    expect(host.querySelector('[role="alert"]')?.textContent).toContain("another Yarvis instance");
    refuse = false;
    button("Stop")?.click();
    await waitFor(() => stops === 2 && !!button("Stopping…")?.disabled, "the stop");
    expect(host.querySelector('[role="alert"]')).toBeNull();
  });

  it("shows nothing when no claim has a test to run", async () => {
    const { host } = await mount({ claims: [{ ...claim, proofTest: undefined }] });
    expect(host.textContent).toBe("");
  });
});
