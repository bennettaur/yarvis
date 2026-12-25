import { afterAll, beforeEach, describe, expect, it } from "bun:test";
import { act, createElement } from "react";
import type { MergeBypassOffer, PrDetail, PrSummary } from "../../lib/pr/types";
import { resetPrApi, stubPrApi } from "../../test/prApi";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import PrFloatingHeader from "./PrFloatingHeader";

stubSidecarApi({ sidecarFetch: async () => new Response("null", { status: 200 }) });

const HEAD = "d".repeat(40);

const pr: PrSummary = {
  ref: { provider: "github", owner: "octo", repo: "repo", number: 7 },
  title: "Add a thing",
  url: "https://example/p/7",
  author: "me",
  draft: false,
  state: "open",
  createdAt: "",
  updatedAt: "",
};

const blocked: PrDetail = {
  number: 7,
  title: "Add a thing",
  body: "",
  state: "OPEN",
  draft: false,
  author: "me",
  baseRef: "main",
  headRef: "feat",
  fromFork: false,
  headSha: HEAD,
  additions: 0,
  deletions: 0,
  mergeable: "MERGEABLE",
  hasConflicts: false,
  mergeMethods: ["MERGE", "SQUASH"],
  autoMergeEnabled: false,
  canEnableAutoMerge: false,
  canDisableAutoMerge: false,
  canBypassRules: true,
  checks: [],
  reviewThreads: [],
  reviewers: [],
};

const offer = (overrides: Partial<MergeBypassOffer> = {}): MergeBypassOffer => ({
  headSha: HEAD,
  baseRef: "main",
  mergeMethods: ["MERGE", "SQUASH"],
  rules: ["Missing required review", "Required check failing: test"],
  ...overrides,
});

const sent: unknown[][] = [];
let offers: MergeBypassOffer[] = [];
let refuse: string | null = null;

stubPrApi({
  getMergeBypass: async () => (offers.length > 1 ? offers.shift() : offers[0]) as MergeBypassOffer,
  mergePastRules: async (_ref, method, confirmed) => {
    sent.push([method, confirmed]);
    if (refuse) throw new Error(refuse);
    return { ok: true };
  },
});

beforeEach(() => {
  sent.length = 0;
  offers = [offer()];
  refuse = null;
});
afterAll(() => {
  resetPrApi();
  resetSidecarApi();
});

const mount = (detail: PrDetail = blocked, diffHeadSha: string | null = HEAD) =>
  mountForInteraction(
    createElement(PrFloatingHeader, {
      pr,
      detail,
      diffHeadSha,
      onBack: () => {},
      starred: false,
      onToggleStar: async () => {},
    }),
  );

const button = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent === label);

async function open(host: HTMLElement) {
  await act(async () => button(host, "Merge past branch rules…")?.click());
}

const confirmButton = (host: HTMLElement) => button(host, "Skip these rules and merge");

describe("merging past branch rules", () => {
  it("names the PR and every rule, and merges at the commit on screen once confirmed", async () => {
    const { host, unmount } = await mount();
    expect(button(host, "Merge")).toBeUndefined();
    await open(host);
    await waitFor(() => confirmButton(host)?.disabled === false);
    const dialog = host.querySelector('[role="dialog"]');
    expect(dialog?.textContent).toContain("octo/repo#7 into main");
    expect(dialog?.textContent).toContain("Add a thing");
    expect([...(dialog?.querySelectorAll("li") ?? [])].map((li) => li.textContent)).toEqual(
      offer().rules,
    );
    expect(sent).toEqual([]);

    const picker = host.querySelector<HTMLSelectElement>('[aria-label="Merge method"]');
    await act(async () => {
      if (!picker) return;
      picker.value = "SQUASH";
      picker.dispatchEvent(new Event("change", { bubbles: true }));
    });
    await act(async () => confirmButton(host)?.click());
    await waitFor(() => host.querySelector('[role="dialog"]') === null);
    expect(sent).toEqual([["SQUASH", offer()]]);
    unmount();
  });

  it("reads the rules again when the server refuses", async () => {
    refuse = "What this merge skips has changed.";
    offers = [offer(), offer({ rules: ["Changes requested by a reviewer"] })];
    const { host, unmount } = await mount();
    await open(host);
    await waitFor(() => confirmButton(host)?.disabled === false);
    await act(async () => confirmButton(host)?.click());
    await waitFor(() => (host.textContent ?? "").includes("Changes requested by a reviewer"));
    expect(host.textContent).toContain("What this merge skips has changed.");
    expect(host.textContent).not.toContain("Missing required review");

    refuse = null;
    await act(async () => confirmButton(host)?.click());
    await waitFor(() => host.querySelector('[role="dialog"]') === null);
    expect(sent[1]).toEqual(["MERGE", offer({ rules: ["Changes requested by a reviewer"] })]);
    unmount();
  });

  it("won't merge when the PR moved past the commit on screen, or none is known", async () => {
    offers = [offer({ headSha: "e".repeat(40) })];
    const moved = await mount();
    await open(moved.host);
    await waitFor(() => (moved.host.textContent ?? "").includes("was pushed to since"));
    expect(confirmButton(moved.host)?.disabled).toBe(true);
    moved.unmount();

    const unknown = await mount(blocked, null);
    await open(unknown.host);
    await waitFor(() => (unknown.host.textContent ?? "").includes("no reviewed commit"));
    expect(confirmButton(unknown.host)?.disabled).toBe(true);
    unknown.unmount();
  });

  it("isn't offered unless GitHub says the viewer may", async () => {
    const { host, unmount } = await mount({ ...blocked, canBypassRules: false });
    expect(button(host, "Merge past branch rules…")).toBeUndefined();
    expect(button(host, "Merge")).toBeDefined();
    unmount();
  });
});
