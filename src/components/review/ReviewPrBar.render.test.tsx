import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { prDetailKey } from "../../lib/pr/cache";
import type { PrDetail, PrRef } from "../../lib/pr/types";
import { primeCache } from "../../lib/resourceCache";
import type { ReviewWorkspacePr } from "../../lib/reviewWorkspaces/api";
import type { WorkspaceForPr } from "../../lib/workspaces";
import { resetPrApi, stubPrApi } from "../../test/prApi";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetReviewApi, stubReviewApi } from "../../test/reviewWorkspacesApi";
import { resetWorkspacesApi, stubWorkspacesApi } from "../../test/workspacesApi";
import { prColor } from "./prColors";
import ReviewPrBar from "./ReviewPrBar";
import type { StaticTabKind } from "./tabs/types";

const ref: PrRef = { provider: "github", owner: "acme", repo: "widgets", number: 7 };
const pr = { id: "pr1", ref, title: "Teach the parser tabs", status: "ready" } as ReviewWorkspacePr;

const detail = (over: Partial<PrDetail> = {}) =>
  ({
    title: "Teach the parser tabs",
    state: "OPEN",
    draft: false,
    author: "octo",
    checks: [],
    mergeable: "UNKNOWN",
    mergeMethods: [],
    reviewers: [],
    reviewThreads: [],
    fromFork: false,
    ...over,
  }) as PrDetail;

let opened: StaticTabKind[] = [];
let sessions: string[] = [];
let changed = 0;
let unmount = () => {};
beforeEach(() => stubWorkspacesApi({ findWorkspaceForPr: async () => null }));
afterAll(resetWorkspacesApi);
afterEach(() => {
  unmount();
  resetReviewApi();
  resetPrApi();
  opened = [];
  sessions = [];
  changed = 0;
});

async function mount(readOnly = false, over: Partial<PrDetail> = {}, row = pr) {
  primeCache(prDetailKey(ref), detail(over));
  const mounted = await mountForInteraction(
    createElement(ReviewPrBar, {
      workspaceId: "ws",
      pr: row,
      color: prColor(0),
      readOnly,
      openTab: (kind) => opened.push(kind),
      openSession: (workspace) => sessions.push(workspace.id),
      onChanged: () => {
        changed++;
      },
    }),
  );
  unmount = mounted.unmount;
  return mounted.host;
}

const button = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll("button")].find(
    (b) => b.textContent === label || b.getAttribute("aria-label") === label,
  );

describe("ReviewPrBar", () => {
  it("offers the review actions the PR's state allows", async () => {
    const open = await mount();
    expect(button(open, "Approve")).toBeDefined();
    expect(button(open, "Request changes")).toBeDefined();
    unmount();
    const draft = await mount(false, { draft: true });
    expect(button(draft, "Ready for review")).toBeDefined();
    expect(button(draft, "Approve")).toBeUndefined();
  });

  it("opens the Story and Claude tabs, and leaves verification to the nav", async () => {
    const host = await mount();
    button(host, "Story")?.click();
    button(host, "Ask Claude")?.click();
    expect(opened).toEqual(["story", "claude"]);
    expect(button(host, "Verification")).toBeUndefined();
  });

  it("keeps the guided review in the menu, so Story is the one reading order on the bar", async () => {
    const host = await mount();
    expect(button(host, "Guided review")).toBeUndefined();
    button(host, "More for this PR")?.click();
    await waitFor(() => button(host, "Guided review") !== undefined, "the menu");
    button(host, "Guided review")?.click();
    expect(opened).toEqual(["guide"]);
  });

  it("returns focus to the menu's button when it closes, but not when it opens the dialog", async () => {
    const host = await mount();
    const more = button(host, "More for this PR") as HTMLButtonElement;
    let returned = 0;
    more.addEventListener("focus", () => returned++);
    const openAt = async (label: string) => {
      more.click();
      await waitFor(() => button(host, label) !== undefined, "the menu");
      button(host, label)?.focus();
    };
    await openAt("Guided review");
    document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    await waitFor(() => button(host, "Guided review") === undefined, "the menu to close");
    expect(document.activeElement === more).toBe(true);
    await openAt("Guided review");
    button(host, "Guided review")?.click();
    await waitFor(() => button(host, "Guided review") === undefined, "the menu to close");
    expect(document.activeElement === more).toBe(true);
    expect(returned).toBe(2);
    await openAt("Remove from workspace");
    button(host, "Remove from workspace")?.click();
    await waitFor(() => document.activeElement === button(host, "Cancel"), "the dialog's focus");
    expect(returned).toBe(2);
    button(host, "Cancel")?.click();
    await waitFor(() => document.activeElement === more, "focus back on the menu's button");
  });

  it("offers the session of the workspace the PR is connected to", async () => {
    stubWorkspacesApi({
      findWorkspaceForPr: async () => ({ id: "yws", name: "Parser tabs" }) as WorkspaceForPr,
    });
    const host = await mount();
    await waitFor(() => button(host, "Workspace session") !== undefined, "the session button");
    button(host, "Workspace session")?.click();
    expect(sessions).toEqual(["yws"]);
    expect(opened).toEqual([]);
  });

  it("offers no session for a PR with no connected workspace", async () => {
    const host = await mount();
    await waitFor(() => host.textContent?.includes("Start workspace") ?? false, "the lookup");
    expect(button(host, "Workspace session")).toBeUndefined();
  });

  it("leaves the checkout's controls off an archived workspace", async () => {
    const host = await mount(true);
    button(host, "More for this PR")?.click();
    await waitFor(() => button(host, "Guided review") !== undefined, "the menu");
    for (const label of [
      "Update checkout",
      "Mark reviewed here",
      "Remove from workspace",
      "Mutation testing",
    ]) {
      expect(button(host, label)).toBeUndefined();
    }
  });

  it("asks before removing the PR, then removes it once", async () => {
    const removed: string[] = [];
    stubReviewApi({
      removeReviewPr: async (_ws, prId) => {
        removed.push(prId);
      },
    });
    const host = await mount();
    button(host, "More for this PR")?.click();
    await waitFor(() => button(host, "Remove from workspace") !== undefined, "the menu");
    button(host, "Remove from workspace")?.click();
    await waitFor(() => button(host, "Remove") !== undefined, "the confirmation");
    expect(removed).toEqual([]);
    button(host, "Remove")?.click();
    await waitFor(() => changed > 0, "the workspace to be re-read");
    expect(removed).toEqual(["pr1"]);
    expect(changed).toBe(1);
  });

  it("puts a conflict with the PR's base, and the way to resolve it, on the bar", async () => {
    const host = await mount(false, {
      mergeable: "CONFLICTING",
      hasConflicts: true,
      baseRef: "main",
    });
    expect(host.textContent).toContain("Conflicts with main");
    expect(button(host, "Resolve conflicts")).toBeDefined();
  });

  it("says when new commits were pushed past the checkout", async () => {
    const host = await mount(false, { headSha: "b".repeat(40) });
    expect(host.textContent).not.toContain("New commits pushed");
    unmount();
    const behind = await mountForInteraction(
      createElement(ReviewPrBar, {
        workspaceId: "ws",
        pr: { ...pr, headSha: "a".repeat(40) },
        color: prColor(0),
        readOnly: false,
        openTab: () => {},
        openSession: () => {},
        onChanged: () => {},
      }),
    );
    unmount = behind.unmount;
    expect(behind.host.textContent).toContain("New commits pushed");
    expect(button(behind.host, "Refresh")).toBeDefined();
  });

  it("marks the checkout reviewed from the menu", async () => {
    const marked: string[] = [];
    stubReviewApi({
      markReviewedHere: async (_ws, prId) => {
        marked.push(prId);
        return {
          headSha: "a".repeat(40),
          baseSha: null,
          mergeBaseSha: null,
          source: "manual",
          createdAt: "",
        };
      },
    });
    primeCache(prDetailKey(ref), detail({ headSha: "a".repeat(40) }));
    const mounted = await mountForInteraction(
      createElement(ReviewPrBar, {
        workspaceId: "ws",
        pr: { ...pr, headSha: "a".repeat(40) },
        color: prColor(0),
        readOnly: false,
        openTab: () => {},
        openSession: () => {},
        onChanged: () => {},
      }),
    );
    unmount = mounted.unmount;
    button(mounted.host, "More for this PR")?.click();
    await waitFor(() => button(mounted.host, "Mark reviewed here") !== undefined, "the menu");
    button(mounted.host, "Mark reviewed here")?.click();
    await waitFor(() => mounted.host.textContent?.includes("Marked reviewed at") ?? false, "done");
    expect(marked).toEqual(["pr1"]);
  });

  it("says in the approval form that the PR has commits this checkout doesn't", async () => {
    const row = { ...pr, headSha: "a".repeat(40) };
    const host = await mount(false, { headSha: "b".repeat(40) }, row);
    button(host, "Approve")?.click();
    await waitFor(
      () => host.textContent?.includes("Your approval goes on aaaaaaa only") ?? false,
      "the notice",
    );
  });

  it("refuses a review while the PR is still being cloned", async () => {
    const reviews: string[] = [];
    stubPrApi({
      applyReviewAction: async (_ref, action) => {
        reviews.push(action);
      },
    });
    const host = await mount();
    button(host, "Approve")?.click();
    await waitFor(() => host.querySelector('[role="dialog"]') !== null, "the comment box");
    [...host.querySelectorAll<HTMLButtonElement>('[role="dialog"] button')].pop()?.click();
    await waitFor(() => host.textContent?.includes("still being fetched") ?? false, "the refusal");
    expect(reviews).toEqual([]);
  });

  it("leaves a PR whose mergeability is unknown as it was", async () => {
    const host = await mount();
    expect(host.textContent).not.toContain("Conflicts with");
    expect(button(host, "Resolve conflicts")).toBeUndefined();
  });
});
